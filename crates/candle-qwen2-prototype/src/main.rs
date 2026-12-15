use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use aivtuber_candle_qwen2::generate_chat;
use anyhow::bail;
use clap::Parser;

#[derive(Debug, Parser)]
#[command(about = "Run one local Qwen2/Qwen2.5 or Gemma3 GGUF completion with Candle on CPU")]
struct Args {
    /// Local Qwen2/Qwen2.5 or Gemma3 GGUF file. No model is downloaded.
    #[arg(long)]
    model: PathBuf,

    /// Matching local tokenizer.json for Qwen2. Leave unset for Gemma3, which uses GGUF tokenizer metadata.
    #[arg(long)]
    tokenizer: Option<PathBuf>,

    #[arg(long, default_value = "You are a concise Japanese-speaking AI VTuber.")]
    system: String,

    #[arg(long)]
    prompt: String,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if !args.model.is_file() {
        bail!("GGUF model file does not exist: {}", args.model.display());
    }
    if let Some(tokenizer) = &args.tokenizer {
        if !tokenizer.is_file() {
            bail!("tokenizer.json does not exist: {}", tokenizer.display());
        }
    }
    let history = vec![("user".to_owned(), args.prompt)];
    let cancel = AtomicBool::new(false);
    println!(
        "{}",
        generate_chat(
            &args.model,
            args.tokenizer.as_deref().unwrap_or_else(|| std::path::Path::new("")),
            &args.system,
            &history,
            &cancel,
        )?
    );
    Ok(())
}
