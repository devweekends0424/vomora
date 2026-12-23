# vomora

**Create your own virtual cast.**

Bring your own AI, avatars and voices together on a stage of your own.

![Source 0.2.2](https://img.shields.io/badge/source-0.2.2-4658a4) ![Rust](https://img.shields.io/badge/built_with-Rust-orange) ![Bevy](https://img.shields.io/badge/engine-Bevy-256b75) ![MIT or Apache-2.0](https://img.shields.io/badge/license-MIT_or_Apache--2.0-blue)

[日本語](README.md) · [Quick start](#try-it-locally) · [Help](HELP.md#english) · [Cast stage guide](docs/STAGE.md#english)

[Three-line scene](#make-a-three-line-scene) · [Rust practice challenges](#rust-practice-challenges) · [Fork and remix](#fork-it-remix-it-make-it-yours)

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

## New here? Bring your own AI characters to life.

A companion you can talk to. Two characters exchanging jokes. Three speakers hosting a little radio show. A conventional chat is great for reading replies, but the same words feel different when the speaker's voice, expression, and camera framing change. Vomora is a place to experiment with that difference. Bring a VRM model you are entitled to use, choose a voice, and connect an AI model of your choice.

This is not only for streamers. Use it privately, let characters read your writing aloud, or investigate the behavior of different AI models. You do not need an audience, a paid AI subscription, or an elaborate setup to start. The current release is source-only, so you do need a working build environment.

Start by showing one avatar. Try a short line of speech. Add a second actor. Each step teaches you something and helps you isolate whether a problem belongs to rendering, voice playback, or model connectivity. You do not need to train a new AI model or create a 3D character from scratch.

### What would you build?

| Your idea | Start with | Then try |
| --- | --- | --- |
| A personal conversation partner | One VRM and local AI | Persona, voice, and reply length |
| A small audio drama | Names and voices for each actor | Scripts, pitch offsets, and speaker framing |
| Novel or screenplay writing | A few lines of your own dialogue | Per-role pronunciation and listening as a revision technique |
| AI model comparison | The same prompt and persona | Different servers, reply quality, and response timing |
| Streaming experiments | A private OBS preview | Captions, framing, and audio capture one at a time |
| Learning Rust | A small function and a unit test | Audio, concurrency, settings, and rendering |

None of these requires buying more hardware simply for the sake of buying it. Choose the components that support your actual goal. A handwritten script does not need inference. Showing an avatar does not need a model server or speech engine. Comparing language models is often easier with a simple stage and a fixed voice.

## Make a three-line scene

Your first scene does not need a long prompt or an elaborate plot. After adding three actors, use the displayed actor numbers as the line prefixes. Here is a tiny original script to try:

```text
1: Is this our new stage?
2: It is. What story shall we tell today?
3: First, let's say hello to everyone watching.
```

A run supports up to 16 lines. Numbers identify the actors; the same actor can speak more than once. Optional display names are useful to people, while blank names still work with the numbered script. Because you wrote the lines yourself, the app does not need to wait for AI generation. Try a fixed script before generating roleplay so that playback order can be evaluated independently.

Choose a voice for each actor. Use different compatible engines, or try different voices and pitch settings in one engine. Voice height alone may not make actors distinguishable; pacing, tone, dialogue, and pauses also matter. Change one setting at a time.

Now try the virtual stage camera. A wide shot establishes the cast, a fixed shot focuses on one actor, and speaker tracking follows the voice during playback. This is a virtual camera, not a webcam. Face tracking is a separate feature. Switching framing can change how a tiny scene feels without rewriting a single line.

When ready to use local AI for roleplay, try text generation first. Check whether the actor numbers and dialogue match your intention. Then, on a compatible Mac speech path, try generating and speaking. You can test generation and playback independently.

See the [cast stage guide](docs/STAGE.md#english) for exact controls, voice settings, per-role pronunciation, temporary actor mute, and how to save a scene.

### Make reusable casts

Selecting the same VRMs, names, and voices over and over becomes tedious. Cast presets let you save combinations of VRM references, actor names, voices, pitch offsets, and stage framing. Make one for a casual chat, one for a two-person discussion, and another for a three-person drama.

Presets do not duplicate the VRM files. If a model moves, select it again. Scripts, conversation history, API keys, and shared engine settings have different storage boundaries. Learn which elements belong to a reusable stage configuration and which are separate resources. It will make your own work easier to organize and reproduce.

## Choose the AI that suits your own machine

Vomora does not assume that everyone uses one provider. Start your compatible model server yourself, and choose the connection type, URL, and model ID in the app.

| Your preference | A possible starting point |
| --- | --- |
| A small model for a quick local chat | Ollama |
| A graphical model manager | LM Studio |
| A configurable inference server | llama.cpp's llama-server |
| Running models on Apple Silicon | MLX-LM or oMLX |
| An existing compatible service | An OpenAI-compatible local API endpoint |

A shared port number does not prove API compatibility. Check the actual protocol, model ID, and authentication method. Example URLs are starting points, not guarantees. Server setup and model downloads are separate. Choosing a local route does not automatically switch to a paid cloud provider; explicitly selected external services may involve network transfer or fees.

Bigger models are not always better for live conversation. First meaningful content, sentence length, and speech synthesis time all matter to a conversational flow. Smaller models can be more responsive on a given machine; larger models may better preserve nuanced characterization or context. Test with your own workload rather than judging only by parameter count.

Hold the avatar, voice, prompt, and other settings constant when comparing models. Record when the text starts arriving, when speech begins, and when playback finishes. These are different observations. Change one variable at a time to see whether the improvement came from inference speed, a shorter reply, or the speech pipeline.

See [connection examples](docs/SETUP.md#ローカルllmを選ぶ), [HELP](HELP.md#english), and the [reply-latency guide](docs/REPLY-LATENCY.md). Not every OS, backend, and model combination has passed live acceptance.

## Make a scene even if you never go live

Rendering a stage, speaking a line, capturing a window, and starting an OBS stream are separate operations. Set up the scene inside the app first; then inspect the private OBS preview. Ordinary window capture does not require Syphon. Syphon on Mac is optional and requires the appropriate build and resources. A running video sender is not proof that OBS received the right frame, or that a live stream showed it.

Captions are another distinct feature. AI speech captions and transcription from your microphone need different inputs and appropriate speech resources. A microphone path needs OS recording permission and a compatible transcription environment. Check where recognized text will appear. The app does not assume continuous microphone recording.

Silent avatar-only recording lets you examine video independently of audio. It is not a replacement for full audio/video production. See [recording compatibility](docs/RECORDING-COMPATIBILITY.md). Before any real stream, inspect the intended output in a private preview, listen to a short line, and verify that you can stop it. Long real broadcasts and every hardware combination have not been fully accepted for this source preview.

## Rust developers: sharpen your skills by building something real

**Want to sharpen your Rust skills? Fork it. Take it apart. Build something better.**

Use the code as your playground. Rust syntax is only the beginning. A working desktop app combines graphics, audio, networking, concurrency, persistent settings, state transitions, and tests. Reading and reshaping these components gives you a place to connect what you learn with something you can see and hear.

This is a practical codebase, not a perfectly polished textbook. You may encounter code you want to split, simplify, rename, test more precisely, or replace entirely. That is part of the fun. Work in your own fork; there is no obligation to submit your changes upstream.

Experienced Rust developers can go beyond adding a feature. What happens when a response arrives after speech has been stopped? What if an output device disconnects, a recording fails halfway through, or a setting cannot be saved? Making those conditions explicit and testable is as valuable as making the happy path work.

### A map of the source

| What you want to practice | Places to start | What to follow |
| --- | --- | --- |
| Enums and state transitions | [dialogue.rs](src/dialogue.rs) | Actor identifiers, script order, voices, playback state |
| Stage layout and camera | [cast_stage.rs](src/cast_stage.rs), [stage_framing.rs](src/stage_framing.rs) | Actor placement, selected actor, wide shots and tracking |
| AI conversation | [roleplay.rs](src/roleplay.rs) | Character assignments, turn order, generation results |
| I/O and errors | [audio_output.rs](src/audio_output.rs) | Device selection, audio input data, output routing |
| Cancellation and resource handling | [emergency_stop.rs](src/emergency_stop.rs) | What stops and how late results are handled |
| Data formats | [settings_storage.rs](src/settings_storage.rs), [vrm_metadata.rs](src/vrm_metadata.rs) | Recovery, metadata, malformed or incomplete input |
| Asynchronous captions | [obs_captions.rs](src/obs_captions.rs) | Playback identifiers, timing, temporary disabling |
| Video and edge cases | [avatar_recording.rs](src/avatar_recording.rs), [rust_mjpeg_avi.rs](src/rust_mjpeg_avi.rs) | Frames, queues, recording stop conditions |
| Observability | [reply_latency.rs](src/reply_latency.rs) | Distinct timing events, missing measurements, failures |
| Platform boundaries | [Cargo.toml](Cargo.toml), [build.rs](build.rs) | Optional features and OS-dependent build requirements |

Treat this as an entry map, not a guarantee that each feature lives in one file. Follow the types and callers. Read the associated tests to understand what a unit promises and what still requires a real device.

### Rust practice challenges

| Level | Try this in your fork | Success criterion |
| --- | --- | --- |
| Beginner | Read the script parser; add tests for blank and invalid lines | Normal ordering still works and invalid input is reproducible |
| Beginner | Improve Japanese and English UI labels or help | Meaning is consistent and links stay valid |
| Intermediate | Add your own dialogue or camera preset | Restoring and switching settings behaves as intended |
| Intermediate | Experiment with dialogue preprocessing | Original text, captions, and synthesis input remain distinct |
| Intermediate | Refactor one speech route | Other paths stay unchanged; success and error cases are reproducible |
| Advanced | Review transitions when the output device changes | Routing, sequence, stop, and recovery rules are explicit |
| Advanced | Reduce latency between model replies and speech | Compare before and after under identical measurement conditions |
| Advanced | Review recording queues and termination | Failed frames, partial results, and successful completion are distinct |
| Advanced | Move an OS-specific path behind an optional feature | The default build does not require that feature |
| Beyond | Make an independent application for your own purpose | Explain the retained components, licenses, and reproducible steps |

These are suggested remix exercises, not claims that new features have already been implemented. Make changes small enough to understand. Improving clarity, failure behavior, and testability counts as practicing Rust just as much as implementing a new visual feature.

### Your first code experiment

Fork or clone the repository and make a branch for one small idea:

```sh
git switch -c practice/dialogue-order
cargo check --locked
cargo test --locked --bin aivtuber manual_script_preserves_written_order_and_intentional_repeats
git diff
```

The example selects an existing test of manual script order. Confirm that the test actually ran, change one behavior, and run it again. A misspelled test filter can result in zero matching tests, so read the names and count. Build dependencies and available tests depend on your operating system and chosen optional features.

Reading code does not require an external model, sound playback, or OBS. For a network or audio change, start with synthetic inputs and fixtures when possible. When you do test a real device, keep the settings, commit, and result together. You can then tell whether a later app with the same version label really came from the code you tested.

### Practice engineering beyond the source code

Build time, disk usage, memory, CPU, GPU utilization, and latency matter to a desktop app. Rust build artifacts can become large. Consider using a sufficiently spacious drive for Cargo output, and distinguish regenerable artifacts from models, source, and saved projects. Compare one and three VRM avatars under the same conditions. Compare behavior using the same script and different speech routes. A number means more when the test conditions are known, and an unmeasured interval does not mean zero.

Your objective need not be the shortest code or the fastest benchmark. Make the application more understandable, measurable, and reliable for your particular use.

## Imagine your own fork

Build a script-reading application that does not need an LLM. Build a laboratory for comparing characters and local models with a minimal renderer. Redesign the interface, or take one component into a different application. If you know streaming tools, reduce the friction of repeated operations. If you know audio, investigate sound qualities and pacing. If you know 3D, explore framing, gaze, movement, and expressions.

There is no requirement that your project resemble the original application. You are also not required to open a pull request. If you want to share a reproducible issue or an improvement, GitHub Issues and Pull Requests are available, without a promise of acceptance, response, or ongoing support.

If you distribute your own work:

- Explain what it does and what a user needs to supply.
- Follow the selected application license and retain the required notices.
- Follow the separate terms for third-party code, VRMs, model weights, and voices.
- Avoid committing keys, private conversations, or machine-specific paths.
- Verify distribution requirements separately if you choose to ship binaries or installers.
- State what you tested and what remains unverified.

## Frequently asked questions

**Can I start without any AI?** Yes. Display a permitted VRM 1.0 model first. A build environment and the VRM are needed; AI and voices can be added later.

**Do I need a paid API or LoRA training?** No. Choose a compatible local service for AI conversation. Handwritten scripts do not require an LLM. Optional external services and models have their own terms, and adapter training/loading belongs to the compatible model environment.

**What about Linux or Windows?** The default build avoids mandatory Apple-specific dependencies, and earlier candidates have Linux build evidence. Live audio, camera, rendering, and streaming paths vary by platform. Full Linux/Windows GUI acceptance is not claimed.

**How many avatars can I use?** Performance depends on model geometry, textures, machine, and settings. Increase the cast gradually and measure your own use case. No universal actor count or frame rate is promised.

**May I base my own app on this?** Absolutely. Choose MIT or Apache-2.0 for the application and comply with its terms. No need to contact us first. Your own name, design, and goals are welcome. Third-party models and assets remain subject to their separate terms.

**Do I have to publish my changes or submit a pull request?** Follow the selected application license. There is no requirement to submit changes to this project. Your own private experiments are welcome.

**Why Rust and Bevy?** The combination lets us explore rendering, voice, communication, and file handling in the same application. It connects types and error handling with something a user controls directly, while Bevy gives us a place to create a 3D stage. Both using the application and learning from its code should be enjoyable.


## Preview status

**0.2.2 source preview.** No prebuilt .app, installer, VRM, model weights, speech engine, or credentials are bundled. The default build does not require Apple SDKs, Xcode, Swift, or Syphon. A Mac build and an earlier three-avatar display check passed; full physical audio, GUI roleplay, streaming, and Linux/Windows GUI acceptance remain separate.

[Detailed setup](docs/SETUP.en.md) · [Compatibility evidence](docs/COMPATIBILITY-EVIDENCE.md) · [Release notes](docs/RELEASE-NOTES.md) · [Public release checklist](PUBLIC_RELEASE_CHECKLIST.md)

Copyright (c) 2026 Mora Cabin. The name combines voice and mora, a unit of timing in Japanese speech.
