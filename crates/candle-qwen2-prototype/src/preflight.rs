use super::{MAX_CONTEXT_TOKENS, MAX_NEW_TOKENS, Tokenizer, format_chatml, required_history_start};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

const MAX_JSON: u64 = 32 * 1024 * 1024;
const MAX_METADATA: u64 = 8 * 1024 * 1024;
const MARKERS: [&str; 3] = ["<|im_start|>", "<|im_end|>", "<|endoftext|>"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFinding {
    Unspecified,
    Missing,
    Inaccessible,
    NotAFile,
    Empty,
    WrongType,
    HeaderOnly,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architecture {
    Qwen2,
    Gemma3,
    Unsupported,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pair {
    PartialMatch,
    ConfirmedMismatch,
    Embedded,
    Unverified,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    Unknown,
    Fits {
        input: usize,
        remaining: usize,
    },
    OmitsOlder {
        input: usize,
        user_turns: usize,
        remaining: usize,
    },
    TooLong {
        input: usize,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub model: FileFinding,
    pub tokenizer: FileFinding,
    pub architecture: Architecture,
    pub pair: Pair,
    pub budget: Budget,
}
pub const fn limits() -> (usize, usize) {
    (MAX_CONTEXT_TOKENS, MAX_NEW_TOKENS)
}

fn u32le(r: &mut impl Read) -> std::io::Result<u32> {
    let mut buf = [0; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}
fn u64le(r: &mut impl Read) -> std::io::Result<u64> {
    let mut buf = [0; 8];
    r.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}
fn skip(r: &mut impl Read, n: u64) -> std::io::Result<()> {
    if std::io::copy(&mut r.take(n), &mut std::io::sink())? == n {
        Ok(())
    } else {
        Err(std::io::ErrorKind::UnexpectedEof.into())
    }
}
fn string(r: &mut impl Read, max: usize) -> std::io::Result<Option<String>> {
    let n = u64le(r)?;
    if n > max as u64 {
        skip(r, n)?;
        return Ok(None);
    }
    let mut bytes = vec![0; n as usize];
    r.read_exact(&mut bytes)?;
    Ok(String::from_utf8(bytes).ok())
}
fn fixed(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

#[derive(Default)]
struct Metadata {
    architecture: Option<Architecture>,
    markers: [Option<u32>; 3],
}

/// Bounded, GGUF v2/v3 little-endian prefix only. Never reads tensors or follows
/// file-provided offsets. Unsupported/unfinished scans leave unobserved fields unknown.
fn scan(mut r: impl Read) -> Metadata {
    let mut out = Metadata::default();
    let _ = (|| -> std::io::Result<()> {
        if !matches!(u32le(&mut r)?, 2 | 3) {
            return Ok(());
        }
        let _tensors = u64le(&mut r)?;
        for _ in 0..u64le(&mut r)?.min(4096) {
            let key = string(&mut r, 256)?;
            let kind = u32le(&mut r)?;
            match kind {
                8 => {
                    if key.as_deref() == Some("general.architecture") {
                        out.architecture = Some(match string(&mut r, 32)?.as_deref() {
                            Some("qwen2") => Architecture::Qwen2,
                            Some("gemma3") => Architecture::Gemma3,
                            Some(_) => Architecture::Unsupported,
                            None => Architecture::Unknown,
                        });
                        if out.architecture != Some(Architecture::Qwen2) {
                            break;
                        }
                    } else {
                        let n = u64le(&mut r)?;
                        skip(&mut r, n)?;
                    }
                }
                9 => {
                    let inner = u32le(&mut r)?;
                    let count = u64le(&mut r)?;
                    if let Some(bytes) = fixed(inner) {
                        skip(&mut r, bytes.saturating_mul(count))?;
                    } else if inner == 8 && count <= 500_000 {
                        if key.as_deref() == Some("tokenizer.ggml.tokens") {
                            let mut found = [None; 3];
                            for index in 0..count as u32 {
                                if let Some(value) = string(&mut r, 16)?
                                    && let Some(slot) =
                                        MARKERS.iter().position(|marker| *marker == value)
                                {
                                    if found[slot].is_some() {
                                        return Ok(());
                                    }
                                    found[slot] = Some(index);
                                }
                            }
                            out.markers = found;
                            if out.architecture == Some(Architecture::Qwen2) {
                                break;
                            }
                        } else {
                            for _ in 0..count {
                                let n = u64le(&mut r)?;
                                skip(&mut r, n)?;
                            }
                        }
                    } else {
                        break;
                    }
                }
                scalar => {
                    if let Some(bytes) = fixed(scalar) {
                        skip(&mut r, bytes)?;
                    } else {
                        break;
                    }
                }
            }
        }
        Ok(())
    })();
    out
}

fn regular(path: &Path) -> Result<(File, u64), FileFinding> {
    if path.as_os_str().is_empty() {
        return Err(FileFinding::Unspecified);
    }
    let map = |err: std::io::Error| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FileFinding::Missing
        } else {
            FileFinding::Inaccessible
        }
    };
    let stat = std::fs::metadata(path).map_err(map)?;
    if !stat.is_file() {
        return Err(FileFinding::NotAFile);
    }
    if stat.len() == 0 {
        return Err(FileFinding::Empty);
    }
    Ok((File::open(path).map_err(map)?, stat.len()))
}
fn model_file(path: &Path) -> (FileFinding, Metadata) {
    let mut file = match regular(path) {
        Ok((f, _)) => f,
        Err(e) => return (e, Metadata::default()),
    };
    let mut magic = [0; 4];
    match file.read_exact(&mut magic) {
        Ok(()) if magic == *b"GGUF" => (
            FileFinding::HeaderOnly,
            scan(BufReader::new(file.take(MAX_METADATA))),
        ),
        Err(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
            (FileFinding::Inaccessible, Metadata::default())
        }
        _ => (FileFinding::WrongType, Metadata::default()),
    }
}
fn tokenizer_file(path: &Path) -> (FileFinding, Option<Tokenizer>) {
    let (file, size) = match regular(path) {
        Ok(f) => f,
        Err(e) => return (e, None),
    };
    let mut reader = BufReader::new(file);
    match reader.fill_buf() {
        Err(_) => return (FileFinding::Inaccessible, None),
        Ok(buf)
            if buf
                .iter()
                .find(|byte| !byte.is_ascii_whitespace())
                .is_some_and(|byte| *byte != b'{') =>
        {
            return (FileFinding::WrongType, None);
        }
        Ok(_) => {}
    }
    if size > MAX_JSON {
        return (FileFinding::HeaderOnly, None);
    }
    let mut json = Vec::new();
    if reader.take(MAX_JSON + 1).read_to_end(&mut json).is_err() {
        return (FileFinding::Inaccessible, None);
    }
    if json.len() as u64 > MAX_JSON {
        return (FileFinding::HeaderOnly, None);
    }
    match Tokenizer::from_bytes(json) {
        Ok(tok) => (FileFinding::HeaderOnly, Some(tok)),
        Err(_) => (FileFinding::WrongType, None),
    }
}
pub(super) fn mismatch(tokenizer: &Tokenizer, markers: [Option<u32>; 3]) -> bool {
    MARKERS
        .into_iter()
        .zip(markers)
        .any(|(marker, id)| id.is_some_and(|id| tokenizer.token_to_id(marker) != Some(id)))
}
pub(super) fn loaded_markers(
    content: &candle_core::quantized::gguf_file::Content,
) -> [Option<u32>; 3] {
    use candle_core::quantized::gguf_file::Value;
    let Some(Value::Array(tokens)) = content.metadata.get("tokenizer.ggml.tokens") else {
        return [None; 3];
    };
    let mut markers = [None; 3];
    for (id, token) in tokens.iter().enumerate() {
        if let Ok(token) = token.to_string()
            && let Some(slot) = MARKERS.iter().position(|marker| *marker == token)
        {
            if markers[slot].is_some() {
                return [None; 3];
            }
            markers[slot] = u32::try_from(id).ok();
        }
    }
    markers
}

fn estimate(
    history: &[(String, String)],
    mut count: impl FnMut(&[(String, String)]) -> Option<usize>,
) -> Budget {
    let Some(last) = required_history_start(history, false) else {
        return Budget::Unknown;
    };
    for (user_turns, (index, _)) in history
        .iter()
        .enumerate()
        .take(last + 1)
        .filter(|(_, (role, _))| role == "user")
        .enumerate()
    {
        let Some(input) = count(&history[index..]).filter(|n| *n > 0) else {
            return Budget::Unknown;
        };
        if let Some(remaining) =
            MAX_CONTEXT_TOKENS.checked_sub(input.saturating_add(MAX_NEW_TOKENS))
        {
            return if user_turns == 0 {
                Budget::Fits { input, remaining }
            } else {
                Budget::OmitsOlder {
                    input,
                    user_turns,
                    remaining,
                }
            };
        }
        if index == last {
            return Budget::TooLong { input };
        }
    }
    Budget::Unknown
}

pub fn inspect(
    model: &Path,
    tokenizer: &Path,
    system: &str,
    history: &[(String, String)],
) -> Report {
    let (model, metadata) = model_file(model);
    let architecture = metadata.architecture.unwrap_or(Architecture::Unknown);
    if architecture == Architecture::Gemma3 {
        return Report {
            model,
            tokenizer: FileFinding::Unspecified,
            architecture,
            pair: Pair::Embedded,
            budget: Budget::Unknown,
        };
    }
    let (tokenizer, parsed) = tokenizer_file(tokenizer);
    let mut report = Report {
        model,
        tokenizer,
        architecture,
        pair: Pair::Unverified,
        budget: Budget::Unknown,
    };
    if architecture == Architecture::Qwen2
        && let Some(parsed) = parsed
    {
        if mismatch(&parsed, metadata.markers) {
            report.pair = Pair::ConfirmedMismatch;
        } else {
            if metadata.markers.iter().all(Option::is_some) {
                report.pair = Pair::PartialMatch;
            }
            report.budget = estimate(history, |turns| {
                parsed
                    .encode(format_chatml(system, turns), true)
                    .ok()
                    .map(|encoding| encoding.len())
            });
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candle_preflight_context_budget_boundaries_and_trim() {
        let history = [
            ("user".into(), "old".into()),
            ("assistant".into(), "old answer".into()),
            ("user".into(), "latest".into()),
        ];
        let limit = MAX_CONTEXT_TOKENS - MAX_NEW_TOKENS;
        assert_eq!(
            estimate(&history, |_| Some(limit)),
            Budget::Fits {
                input: limit,
                remaining: 0
            }
        );
        assert_eq!(
            estimate(&history, |tail| Some(if tail.len() > 1 {
                limit + 1
            } else {
                limit - 3
            })),
            Budget::OmitsOlder {
                input: limit - 3,
                user_turns: 1,
                remaining: 3
            }
        );
        assert_eq!(
            estimate(&history, |_| Some(limit + 1)),
            Budget::TooLong { input: limit + 1 }
        );
        assert_eq!(estimate(&history, |_| None), Budget::Unknown);
    }
}
