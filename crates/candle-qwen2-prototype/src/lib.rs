pub mod file_stamp;
pub mod preflight;

use file_stamp::FileStamp;

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, bail};
use candle_core::{Device, Tensor, quantized::gguf_file};
use candle_transformers::{
    generation::{LogitsProcessor, Sampling},
    models::{quantized_gemma3, quantized_qwen2},
};
use tokenizers::{
    AddedToken, Tokenizer,
    decoders::DecoderWrapper,
    models::unigram::Unigram,
    normalizers::{NormalizerWrapper, Precompiled},
    pre_tokenizers::metaspace::{Metaspace, PrependScheme},
};

const MAX_CONTEXT_TOKENS: usize = 4096;
const MAX_NEW_TOKENS: usize = 96;

struct LoadedModel {
    model_path: PathBuf,
    tokenizer_path: PathBuf,
    model_stamp: FileStamp,
    tokenizer_stamp: Option<FileStamp>,
    model: QuantizedModel,
    tokenizer: Tokenizer,
    end_tokens: Vec<u32>,
}

enum QuantizedModel {
    Qwen2(quantized_qwen2::ModelWeights),
    Gemma3(quantized_gemma3::ModelWeights),
}

impl QuantizedModel {
    fn forward(&mut self, input: &Tensor, position: usize) -> candle_core::Result<Tensor> {
        match self {
            Self::Qwen2(model) => model.forward(input, position),
            Self::Gemma3(model) => model.forward(input, position),
        }
    }

    fn clear_kv_cache(&mut self) {
        if let Self::Qwen2(model) = self {
            model.clear_kv_cache();
        }
    }

    fn must_drop_after_generation(&self) -> bool {
        matches!(self, Self::Gemma3(_))
    }
}

static MODEL_SESSION: OnceLock<Mutex<Option<LoadedModel>>> = OnceLock::new();

/// Release the cached model weights when the user leaves the Candle provider.
pub fn clear_cached_model() {
    if let Some(session_mutex) = MODEL_SESSION.get() {
        if let Ok(mut cached) = session_mutex.lock() {
            *cached = None;
        }
    }
}

/// Generate a bounded reply with a local Qwen2/Qwen2.5 or Gemma3 GGUF.
/// Candle's current Gemma3 implementation does not expose KV-cache reset, so
/// Gemma3 is dropped after each reply to avoid cross-request cache corruption.
pub fn generate_chat(
    model_path: &Path,
    tokenizer_path: &Path,
    system_prompt: &str,
    history: &[(String, String)],
    cancel: &AtomicBool,
) -> anyhow::Result<String> {
    generate_chat_with_repair_context(model_path, tokenizer_path, system_prompt, history, cancel, false)
}

/// Correction turns must retain both the request and the correction when trimming.
pub fn generate_chat_with_repair_context(
    model_path: &Path,
    tokenizer_path: &Path,
    system_prompt: &str,
    history: &[(String, String)],
    cancel: &AtomicBool,
    correcting: bool,
) -> anyhow::Result<String> {
    generate_chat_with_repair_context_observed(
        model_path, tokenizer_path, system_prompt, history, cancel, correcting, |_| {},
    )
}

/// Report only the interval spent in synchronous cold loading, not cache lookup or inference.
pub fn generate_chat_with_repair_context_observed(
    model_path: &Path,
    tokenizer_path: &Path,
    system_prompt: &str,
    history: &[(String, String)],
    cancel: &AtomicBool,
    correcting: bool,
    loading: impl Fn(bool),
) -> anyhow::Result<String> {
    let required_start = required_history_start(history, correcting)
        .context("conversation has no original user message")?;
    ensure_not_cancelled(cancel, "before model setup")?;
    if !model_path.is_file() {
        bail!("GGUF model file does not exist: {}", model_path.display());
    }
    let session_mutex = MODEL_SESSION.get_or_init(|| Mutex::new(None));
    let mut cached = session_mutex
        .lock()
        .map_err(|_| anyhow::anyhow!("Candle model cache lock is poisoned"))?;
    let must_reload = cached.as_ref().is_none_or(|session| {
        !session.reusable_as(model_path, tokenizer_path)
    });
    if must_reload {
        // A different model path invalidates the old cache. Drop it before doing
        // potentially expensive synchronous loading so cancellation or failure
        // cannot leave the previous model resident alongside the replacement.
        *cached = None;
        loading(true);
        let loaded = load_model(model_path, tokenizer_path, cancel, false);
        loading(false);
        let loaded = loaded?;
        ensure_not_cancelled(cancel, "after model setup")?;
        *cached = Some(loaded);
    }
    if cancel.load(Ordering::Relaxed) {
        // If the user cancelled during a cold load, do not retain the newly
        // loaded weights merely because the flag changed just after setup.
        if must_reload {
            *cached = None;
        }
        bail!("generation cancelled before prompt encoding");
    }
    let session = cached
        .as_mut()
        .context("Candle model cache did not initialize")?;

    let prompt_tokens = encode_recent_history(session, system_prompt, history, required_start)?;
    if !session.files_current() {
        *cached = None;
        bail!("Candleのファイルが変更されました。設定を確認してから再送してください。");
    }

    let drop_after_generation = session.model.must_drop_after_generation();
    let generation = generate_tokens(session, &prompt_tokens, cancel);
    session.model.clear_kv_cache();
    if drop_after_generation {
        *cached = None;
    }
    generation
}

impl LoadedModel {
    fn files_current(&self) -> bool {
        self.model_stamp.is_current(&self.model_path)
            && self.tokenizer_stamp.as_ref().is_none_or(|stamp| stamp.is_current(&self.tokenizer_path))
    }

    fn reusable_as(&self, model: &Path, tokenizer: &Path) -> bool {
        self.model_path == model && self.tokenizer_path == tokenizer
            && file_stamp::reusable_file_pair(&self.model_stamp, model, self.tokenizer_stamp.as_ref(), tokenizer)
    }
}

/// Explicit Qwen2 weight loading only. No tokens are generated and Gemma3 is
/// deliberately excluded because its KV cache cannot be reused here.
pub fn preload_qwen2(model: &Path, tokenizer: &Path, cancel: &AtomicBool) -> anyhow::Result<()> {
    ensure_not_cancelled(cancel, "before preload")?;
    let mut cached = MODEL_SESSION.get_or_init(|| Mutex::new(None)).lock()
        .map_err(|_| anyhow::anyhow!("Candle model cache lock is poisoned"))?;
    ensure_not_cancelled(cancel, "before preload setup")?;
    if cached.as_ref().is_some_and(|entry| matches!(&entry.model, QuantizedModel::Qwen2(_)) && entry.reusable_as(model, tokenizer)) {
        return Ok(());
    }
    *cached = None;
    let candidate = load_model(model, tokenizer, cancel, true)?;
    ensure_not_cancelled(cancel, "after preload")?;
    *cached = Some(candidate);
    Ok(())
}

/// The oldest message that must survive truncation, indexed in the original history.
pub fn required_history_start(history: &[(String, String)], correcting: bool) -> Option<usize> {
    history.iter().enumerate().rev().filter(|(_, (role, _))| role == "user")
        .nth(usize::from(correcting)).map(|(index, _)| index)
}

fn encode_recent_history(
    session: &LoadedModel,
    system_prompt: &str,
    history: &[(String, String)],
    required_start: usize,
) -> anyhow::Result<Vec<u32>> {
    let mut history_start = history
        .iter()
        .position(|(role, _)| role == "user")
        .context("conversation has no user message")?;

    loop {
        let recent_history = &history[history_start..];
        let prompt = match session.model {
            QuantizedModel::Qwen2(_) => format_chatml(system_prompt, recent_history),
            QuantizedModel::Gemma3(_) => format_gemma3(system_prompt, recent_history),
        };
        let encoded = session
            .tokenizer
            .encode(prompt, true)
            .map_err(anyhow::Error::msg)
            .context("failed to tokenize the local model prompt")?;
        let prompt_tokens = encoded.get_ids();
        if prompt_tokens.is_empty() {
            bail!("tokenizer returned an empty prompt");
        }
        if prompt_tokens.len() + MAX_NEW_TOKENS <= MAX_CONTEXT_TOKENS {
            return Ok(prompt_tokens.to_vec());
        }

        let next_user = history
            .iter()
            .enumerate()
            .skip(history_start + 1)
            .take_while(|(index, _)| *index <= required_start)
            .find_map(|(index, (role, _))| (role == "user").then_some(index));
        match next_user {
            Some(index) => history_start = index,
            None => {
                bail!(
                    "Candle's required conversation context is too long ({} prompt tokens; at most {} input+output tokens are allowed)",
                    prompt_tokens.len(),
                    MAX_CONTEXT_TOKENS
                );
            }
        }
    }
}

fn format_chatml(system_prompt: &str, history: &[(String, String)]) -> String {
    let mut prompt = format!("<|im_start|>system\n{system_prompt}<|im_end|>\n");
    for (role, content) in history {
        prompt.push_str("<|im_start|>");
        prompt.push_str(role);
        prompt.push('\n');
        prompt.push_str(content);
        prompt.push_str("<|im_end|>\n");
    }
    prompt.push_str("<|im_start|>assistant\n");
    prompt
}

fn format_gemma3(system_prompt: &str, history: &[(String, String)]) -> String {
    let mut prompt = String::from("<bos>");
    for (index, (role, content)) in history.iter().enumerate() {
        match role.as_str() {
            "user" => {
                prompt.push_str("<start_of_turn>user\n");
                if index == 0 && !system_prompt.trim().is_empty() {
                    prompt.push_str(system_prompt.trim());
                    prompt.push_str("\n\n");
                }
                prompt.push_str(content.trim());
                prompt.push_str("<end_of_turn>\n");
            }
            "assistant" => {
                prompt.push_str("<start_of_turn>model\n");
                prompt.push_str(content.trim());
                prompt.push_str("<end_of_turn>\n");
            }
            _ => {}
        }
    }
    prompt.push_str("<start_of_turn>model\n");
    prompt
}

fn load_model(
    model_path: &Path,
    tokenizer_path: &Path,
    cancel: &AtomicBool,
    qwen_only: bool,
) -> anyhow::Result<LoadedModel> {
    ensure_not_cancelled(cancel, "before GGUF open")?;
    let mut model_file = File::open(model_path)
        .with_context(|| format!("failed to open GGUF model {}", model_path.display()))?;
    let model_stamp = FileStamp::for_handle(&model_file).context("GGUFのファイル情報を確認できません。")?;
    let content = gguf_file::Content::read(&mut model_file)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("failed to parse GGUF model {}", model_path.display()))?;
    ensure_not_cancelled(cancel, "after GGUF metadata read")?;
    let architecture = content
        .metadata
        .get("general.architecture")
        .and_then(|value| value.to_string().ok())
        .map(String::as_str);
    if qwen_only && architecture != Some("qwen2") {
        bail!("先読みはQwen2系だけに対応します。");
    }
    let device = Device::Cpu;
    let (model, tokenizer, end_markers, tokenizer_stamp): (QuantizedModel, Tokenizer, &[&str], Option<FileStamp>) = match architecture {
        Some("qwen2") => {
            if tokenizer_path.as_os_str().is_empty() {
                bail!("Qwen2 GGUF requires a matching tokenizer.json path");
            }
            if !tokenizer_path.is_file() {
                bail!(
                    "tokenizer.json does not exist: {}",
                    tokenizer_path.display()
                );
            }
            let tokenizer_file = File::open(tokenizer_path).context("Candleのtokenizer.jsonを開けません。")?;
            let tokenizer_stamp = FileStamp::for_handle(&tokenizer_file).context("tokenizer.jsonのファイル情報を確認できません。")?;
            const TOKENIZER_LIMIT: u64 = 64 * 1024 * 1024;
            let mut bytes = Vec::new();
            tokenizer_file.take(TOKENIZER_LIMIT + 1).read_to_end(&mut bytes)
                .context("Candleのtokenizer.jsonを読み取れません。")?;
            if bytes.len() as u64 > TOKENIZER_LIMIT { bail!("Candleのtokenizer.jsonが読み取り上限を超えています。"); }
            let tokenizer = Tokenizer::from_bytes(bytes).map_err(anyhow::Error::msg)
                .context("Candleのtokenizer.json形式を読み取れません。")?;
            ensure_not_cancelled(cancel, "after tokenizer load")?;
            if preflight::mismatch(&tokenizer, preflight::loaded_markers(&content)) {
                bail!("Candle: GGUFとtokenizer.jsonの特殊トークンIDが一致しません。対応する組み合わせを選んでください。");
            }
            let model = quantized_qwen2::ModelWeights::from_gguf(content, &mut model_file, &device)
                .context("failed to load Qwen2 GGUF weights on CPU")?;
            ensure_not_cancelled(cancel, "after Qwen2 weight load")?;
            (
                QuantizedModel::Qwen2(model),
                tokenizer,
                &["<|im_end|>", "<|endoftext|>"],
                Some(tokenizer_stamp),
            )
        }
        Some("gemma3") => {
            let tokenizer = tokenizer_from_gemma3_gguf(&content)?;
            ensure_not_cancelled(cancel, "after Gemma3 tokenizer construction")?;
            let model =
                quantized_gemma3::ModelWeights::from_gguf(content, &mut model_file, &device)
                    .context("failed to load Gemma3 GGUF weights on CPU")?;
            ensure_not_cancelled(cancel, "after Gemma3 weight load")?;
            (
                QuantizedModel::Gemma3(model),
                tokenizer,
                &["<end_of_turn>", "<eos>"],
                None,
            )
        }
        other => bail!(
            "unsupported GGUF architecture {other:?}; supported architectures are qwen2 and gemma3"
        ),
    };
    let end_tokens = end_markers
        .iter()
        .filter_map(|token| tokenizer.token_to_id(token))
        .collect();
    let loaded = LoadedModel {
        model_path: model_path.to_path_buf(),
        tokenizer_path: tokenizer_path.to_path_buf(),
        model_stamp, tokenizer_stamp, model, tokenizer, end_tokens,
    };
    if !loaded.files_current() {
        bail!("読み込み中にCandleのファイルが変更されました。モデルを選び直してください。");
    }
    Ok(loaded)
}

fn ensure_not_cancelled(cancel: &AtomicBool, stage: &str) -> anyhow::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("generation cancelled {stage}");
    }
    Ok(())
}

fn tokenizer_from_gemma3_gguf(content: &gguf_file::Content) -> anyhow::Result<Tokenizer> {
    use candle_core::quantized::gguf_file::Value;

    let metadata = &content.metadata;
    let tokenizer_kind = metadata
        .get("tokenizer.ggml.model")
        .context("Gemma3 GGUF has no tokenizer.ggml.model")?
        .to_string()?;
    if tokenizer_kind != "llama" {
        bail!(
            "unsupported Gemma3 GGUF tokenizer model {tokenizer_kind:?}; expected llama SentencePiece metadata"
        );
    }
    let values = metadata
        .get("tokenizer.ggml.tokens")
        .context("Gemma3 GGUF has no tokenizer.ggml.tokens")?
        .to_vec()
        .context("Gemma3 tokenizer tokens are not an array")?;
    let tokens = values
        .iter()
        .map(|value| {
            value
                .to_string()
                .map(|token| token.clone())
                .map_err(anyhow::Error::msg)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let score_values = metadata
        .get("tokenizer.ggml.scores")
        .context("Gemma3 GGUF has no tokenizer.ggml.scores")?
        .to_vec()
        .context("Gemma3 tokenizer scores are not an array")?;
    let scores = score_values
        .iter()
        .map(|value| value.to_f32().map(f64::from).map_err(anyhow::Error::msg))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if tokens.len() != scores.len() {
        bail!("Gemma3 GGUF tokenizer token and score counts differ");
    }
    let unknown_id = metadata
        .get("tokenizer.ggml.unknown_token_id")
        .context("Gemma3 GGUF has no unknown token id")?
        .to_u32()? as usize;
    let byte_fallback = metadata
        .get("tokenizer.ggml.byte_fallback")
        .and_then(|value| value.to_bool().ok())
        .or_else(|| {
            metadata
                .get("tokenizer.ggml.token_type")
                .and_then(|value| value.to_vec().ok())
                .is_some_and(|types| {
                    types
                        .iter()
                        .any(|value| value.to_u32().is_ok_and(|kind| kind == 6))
                })
                .then_some(true)
        })
        .unwrap_or(false);
    let unigram = Unigram::from(
        tokens.iter().cloned().zip(scores).collect(),
        Some(unknown_id),
        byte_fallback,
    )
    .map_err(anyhow::Error::msg)?;
    let mut tokenizer = Tokenizer::new(unigram);

    if let Some(Value::Array(charsmap_values)) = metadata.get("tokenizer.ggml.precompiled_charsmap")
    {
        let charsmap = charsmap_values
            .iter()
            .map(|value| value.to_u8().map_err(anyhow::Error::msg))
            .collect::<anyhow::Result<Vec<_>>>()?;
        tokenizer
            .with_normalizer(Some(NormalizerWrapper::Precompiled(
                Precompiled::from(&charsmap).map_err(anyhow::Error::msg)?,
            )))
            .map_err(anyhow::Error::msg)?;
    }
    let add_space_prefix = metadata
        .get("tokenizer.ggml.add_space_prefix")
        .and_then(|value| value.to_bool().ok())
        .unwrap_or(false);
    let prepend = if add_space_prefix {
        PrependScheme::Always
    } else {
        PrependScheme::Never
    };
    let metaspace = Metaspace::new('▁', prepend, true);
    tokenizer.with_pre_tokenizer(Some(metaspace.clone()));
    tokenizer.with_decoder(Some(DecoderWrapper::Metaspace(metaspace)));

    let special_tokens = tokens
        .iter()
        .filter(|token| token.starts_with('<') && token.ends_with('>'))
        .map(|token| AddedToken::from(token.clone(), true))
        .collect::<Vec<_>>();
    tokenizer
        .add_special_tokens(special_tokens)
        .map_err(anyhow::Error::msg)?;
    Ok(tokenizer)
}

fn generate_tokens(
    session: &mut LoadedModel,
    prompt_tokens: &[u32],
    cancel: &AtomicBool,
) -> anyhow::Result<String> {
    let generation = (|| {
        let device = Device::Cpu;
        let input = Tensor::new(prompt_tokens, &device)?.unsqueeze(0)?;
        let logits = last_logits(session.model.forward(&input, 0)?)?;
        let mut sampler = LogitsProcessor::from_sampling(0, Sampling::ArgMax);
        let mut next_token = sampler.sample(&logits)?;
        let mut generated = Vec::with_capacity(MAX_NEW_TOKENS);

        for step in 0..MAX_NEW_TOKENS {
            if cancel.load(Ordering::Relaxed) {
                bail!("generation cancelled");
            }
            if session.end_tokens.contains(&next_token) {
                break;
            }
            generated.push(next_token);
            if step + 1 == MAX_NEW_TOKENS {
                break;
            }
            let position = prompt_tokens.len() + step;
            let input = Tensor::new(&[next_token], &device)?.unsqueeze(0)?;
            let logits = last_logits(session.model.forward(&input, position)?)?;
            next_token = sampler.sample(&logits)?;
        }

        session
            .tokenizer
            .decode(&generated, true)
            .map_err(anyhow::Error::msg)
            .context("failed to decode generated tokens")
    })();
    session.model.clear_kv_cache();
    generation
}

fn last_logits(logits: Tensor) -> anyhow::Result<Tensor> {
    match logits.dims() {
        [1, _vocab] => Ok(logits.get(0)?),
        [1, sequence, _vocab] if *sequence > 0 => Ok(logits.get(0)?.get(*sequence - 1)?),
        shape => bail!("Candle model returned an unsupported logits shape {shape:?}"),
    }
}
