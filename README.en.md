# vomora

**Create your own virtual cast.**

Bring your own AI, avatars and voices together on a stage of your own.

![Source 0.2.2](https://img.shields.io/badge/source-0.2.2-4658a4) ![Rust](https://img.shields.io/badge/built_with-Rust-orange) ![Bevy](https://img.shields.io/badge/engine-Bevy-256b75) ![MIT or Apache-2.0](https://img.shields.io/badge/license-MIT_or_Apache--2.0-blue)

[日本語](README.md) · [Quick start](#try-it-locally) · [Help](HELP.md#english) · [Cast stage guide](docs/STAGE.md#english)

## Turn conversations into a virtual show

vomora is a local-first VRM desktop app built with Rust and Bevy. Start with one avatar or assemble a cast for multi-character roleplay. Combine voices, expressions and camera framing to make a conversation feel like your own show or story.

![Actual three-avatar display test](https://raw.githubusercontent.com/devweekends0424/vomora/43ef39694fd3d11d511f6806024854ba3542f415/stage-preview.png)

*An actual muted Mac display test of an earlier 0.2.2 source candidate, using sample VRM models. This is a rendering example, not a demonstration of conversation or live streaming. [Model credits and terms](https://github.com/devweekends0424/vomora/blob/43ef39694fd3d11d511f6806024854ba3542f415/README.md).*

## Fork it. Remix it. Make it yours.

**No need to ask for permission or contact us first.**

- Build your own AI character, VTuber tool, or creative application.
- Reuse individual components, redesign the interface, or add your own conversation features.
- Use, change and redistribute the application code for personal or commercial projects.

Choose either the [MIT License](LICENSE-MIT) or [Apache License 2.0](LICENSE-APACHE) for the application code and follow its terms, including the required copyright and license notices. Third-party code, VRM assets, model weights and speech services have their own terms. [Third-party notices](THIRD_PARTY_NOTICES.md).

## What you can make with 0.2.2

| Feature | What it offers |
| --- | --- |
| Multi-avatar cast | Give each VRM a name and voice; adjust pitch with compatible engines. Scripted dialogue and AI roleplay |
| Automatic camera | Wide shot, fixed actor framing, or speaker tracking |
| Local AI | Ollama, LM Studio, llama.cpp, MLX-LM, oMLX, or a compatible OpenAI API server |
| Expression and voice | Automatic expressions, lip sync, automatic or manually selected audio output |
| Video and streaming | OBS window capture, optional macOS Syphon, captions, silent avatar-only recording |

Script playback requires neither an LLM nor a LoRA adapter. External services are optional; local routes do not automatically fall back to the cloud. Availability varies by OS and speech/video backend.

## Try it locally

1. Install Rust and Cargo, clone and launch the source.
2. Load a VRM 1.0 model you have permission to use.
3. Connect your preferred local LLM and compatible speech engine.

```sh
git clone https://github.com/devweekends0424/vomora.git
cd vomora
cargo run --locked
```

[Linux system requirements](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md) · [What to bring for each feature](docs/FEATURE-REQUIREMENTS.md) · [VRM models](docs/VRM.md)

[First run: avatar, chat, then voice](HELP.md#recommended-first-run-avatar-chat-then-voice) · [Local model server not running?](HELP.md#local-model-server-not-running) · [Connection examples](docs/SETUP.md#ローカルllmを選ぶ)

## Preview status

**0.2.2 source preview.** No prebuilt .app, installer, VRM, model weights, speech engine, or credentials are bundled. The default build does not require Apple SDKs, Xcode, Swift, or Syphon. A Mac build and an earlier three-avatar display check passed; full physical audio, GUI roleplay, streaming, and Linux/Windows GUI acceptance remain separate.

[Detailed setup](docs/SETUP.en.md) · [Compatibility evidence](docs/COMPATIBILITY-EVIDENCE.md) · [Release notes](docs/RELEASE-NOTES.md) · [Public release checklist](PUBLIC_RELEASE_CHECKLIST.md)

Copyright (c) 2026 Mora Cabin. The name combines voice and mora, a unit of timing in Japanese speech.
