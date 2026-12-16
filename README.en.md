# vomora 0.2.0 — Source Preview

[日本語](README.md) · [What to bring for each feature](HELP.md#english)

**Give your VRM avatar a voice with local AI.**

vomora is a desktop app for pairing your own VRM avatar with a local AI model and a voice of your choice. Connect a server you already use, such as Ollama or LM Studio. The app includes controls for silent, avatar-only recording and offline WAV voice effects that don't use a microphone. It is built with Rust and Bevy.

The name comes from *voice* and *mora*, a unit of timing in Japanese speech.

## Free to use. Forks welcome.

The application source is available under either the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at your option. You can fork, modify, and redistribute it under the terms of the license you choose. Third-party code, assets, and external services have separate terms; external services may cost money. See the [third-party notices](THIRD_PARTY_NOTICES.md).

Copyright (c) 2026 Mora Cabin.

## Display language

Use the 日本語 / English menu at the top of the control panel to switch the main controls. The choice is saved for the next launch. Some advanced controls, technical diagnostics, and errors are still in Japanese. This does not change the language of AI replies or speech.

## Try it locally

You need Rust and Cargo. On Linux, see [Bevy's Linux build requirements](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md).

```sh
cargo build --locked
cargo run --locked
```

Bring a VRM 1.0 avatar you have permission to use. Models and speech engines are not bundled. Start your local model server separately, then choose it in the app and confirm its URL and model ID. See the [Japanese setup guide](README.md#ローカルllmを選ぶ) for connection examples.

## Preview status

The current source passed an all-targets check on Debian 13 (x86-64). On earlier 0.2.0 preview builds, avatar rendering was checked on macOS, and a native build and offline WAV conversion were checked on Linux. Live replies from the new connection controls, Linux and Windows GUI, recording, OBS integration, and live audio have not been verified on this release candidate. The default build does not require Apple SDKs, Xcode, Swift, or Syphon.


### OBS captions and Syphon (update candidate)

- In Stream Output / OBS, enable captions for the current session only. Set an OBS text source to read the displayed UTF-8 file. Captions start off. AI captions show after playback; microphone captions show after manually requested transcription, even before sending a chat message. Check them in a private preview first. This feature does not continuously record.
- Syphon-enabled macOS builds can optionally start sending video on launch. This is off by default and never starts streaming or recording in OBS. The standard build requires neither Syphon nor Apple SDKs.
- Native macOS speech now sanitizes angle markup so known expression tags do not cause silent output. The private development build passed a test utterance and automatic OBS video reconnection on Mac. Physical microphone captions and the Linux/Windows GUI remain unverified for this public candidate.
