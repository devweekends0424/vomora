# 機能ごとの必要品 / Requirements by feature

この表は日英共通です。状態は同じ行で更新します。
This is the shared Japanese and English feature table. Update the status in one cell for both languages.

| 目的 / Goal | その目的に必須 / Required for that goal | なくてもよい / Not needed for that goal | 検収状況 / Evidence |
| --- | --- | --- | --- |
| VRM表示のみ / Avatar display only | 許諾のあるVRM 1.0。ソースからビルドする場合はRust/CargoとOS依存。 / A licensed VRM 1.0; Rust/Cargo and OS dependencies when building from source. | AIモデル、キー、OBS、マイク、カメラ / AI model, key, OBS, mic, webcam | 先行Mac版で表示。Linuxビルドの記録あり。現候補のGUIは未検収。 / Earlier Mac display and Linux build evidence; current candidate GUI unverified. |
| ローカル文字会話 / Local text chat | 起動したローカルサーバー、モデル、URL、正確なモデルID / Running local server, model, URL, exact model ID | 音声エンジン、マイク、認証不要時のAPIキー / Speech engine, mic, API key for unauthenticated servers | サーバー・OSの組み合わせで要確認。 / Verify the exact server and OS combination. |
| 読み上げ / Live speech | この候補でのライブ再生はMacと出力先。内蔵の声とは別の音声を選ぶ場合は対応エンジンと素材。 / Mac and an output device for live playback in this candidate; a compatible engine and voice assets for non-built-in voices. | LLM（手書き台本の場合）、LoRA、Mac標準音声用のAPIキー / LLM for handwritten dialogue, LoRA, API key for the built-in Mac voice | ライブ出力とオフラインWAV変換は別。 / Live output and offline WAV conversion are separate. |
| マイク字幕 / Microphone captions | マイク、OS録音許可、whisper-cliと対応モデル / Mic, OS recording permission, whisper-cli and its compatible model | アバター表示だけならすべて不要。WAV入力にはマイク不要。 / None for display only; no microphone for WAV transcription. | 実機入力は機器・OS別に検収。 / Hardware acceptance is input- and OS-specific. |
| OBS取り込み・配信 / OBS capture or streaming | OBSを別途用意。SyphonはMacで選ぶ場合だけ、対応ビルドとフレームワーク。 / Install OBS separately. Syphon needs a compatible Mac build and framework only when selected. | 通常のウィンドウ取り込みにはSyphon不要。 / No Syphon for ordinary window capture. | 配信前の非公開プレビューで確認。 / Verify in a private preview before streaming. |

初回表示の手順: [日本語README](../README.md#通信なしで最初の表示へ) / [English README](../README.en.md#try-it-locally).
