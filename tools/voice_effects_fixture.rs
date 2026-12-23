// Run the application's exact local WAV handler without graphics or peripherals.
#![allow(dead_code)]
#[path = "../src/tts_failure.rs"]
mod tts_failure;
#[path = "../src/voice_changer.rs"]
mod voice_changer;
#[path = "../src/voice_effects_wav.rs"]
mod voice_effects_wav;
#[path = "../src/wav_audio.rs"]
mod wav_audio;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let started = std::time::Instant::now();
    if let Err((code, error)) = voice_effects_wav::run(&args) {
        eprintln!("fixture conversion failed: {error}");
        std::process::exit(code);
    }
    println!("elapsed_us={}", started.elapsed().as_micros());
}
