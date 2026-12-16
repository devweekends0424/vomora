# vomora Help

[日本語](#日本語) · [English](#english)

## 日本語

### 最初に用意するもの

公開版はソースのみです。ビルドには **Rust と Cargo**、アバターを表示するには **利用許諾のある VRM 1.0 ファイル**を用意してください。Linuxのビルドに必要なOSライブラリは [README](README.md#ローカルで試す) にあります。最初にVRMを表示するだけなら、AIモデル、LoRA、APIキー、OBS、マイク、Webカメラは不要です。

### 機能を使うときだけ用意するもの

| やりたいこと | 自分で用意するもの |
| --- | --- |
| ローカルAIと会話 | 対応するローカルLLMサーバーとモデル。サーバーを起動し、vomoraで接続先URLとモデルIDを選びます。[接続例](README.md#ローカルllmを選ぶ) |
| LoRAで口調やキャラを調整 | **任意**。ベースモデルに合う、利用許諾のあるLoRAを用意します。対応するモデルサーバー側で読み込み、公開されたモデルIDをvomoraで選びます。vomora自身はLoRAを同梱・取得・学習・ロードしません。 |
| AIの返事を読み上げ | この公開プレビューではリアルタイム再生はmacOS向けです。macOS標準の声なら別の音声エンジンやAPIキーは不要。VOICEVOX・Irodori-TTS・MLX-Audioなどを選ぶ場合は、対応するローカルエンジン・モデル・声を別途用意します。 |
| マイク音声を文字にする | OSが認識するマイクと録音許可、`whisper-cli`（whisper.cpp）と対応するモデルファイル。WAVから文字にするだけならマイクは不要です。 |
| 顔の動きをアバターに反映 | macOS内蔵トラッカーならWebカメラ（内蔵でも可）、カメラ許可、`macos-camera` を有効にしたビルド。外部VMCトラッカーを使うなら、そのトラッカーと必要な機器を用意します。ステージの視点操作だけならWebカメラは不要です。 |
| OBSで取り込み・配信・字幕表示 | OBSは別途インストール。通常のウィンドウ取り込みにSyphonは不要。MacでSyphonを使う場合だけ対応ビルドと必要なフレームワーク等を用意します。字幕はオプトインで、まずOBSのプレビューで確認してください。[OBSの設定](README.md#obs字幕とsyphon更新候補) |
| クラウドAI・音声を使う | 選んだサービスのアカウントと接続先専用のAPIキー。外部送信や料金が発生する場合があります。ローカルの接続先が認証不要ならキーは不要です。 |
| WAVの声色を変える | 入力用のWAVファイル。マイク、LoRA、外部APIは不要です。 |

**注意:** VRMや音声・モデル・LoRAは、それぞれの利用条件を確認してください。配信・商用利用・再配布の可否は別々です。APIキーは対応するローカルの資格情報保存先または指定の環境変数で設定し、README・Git・共有ログには書かないでください。

## English

### What you need to get started

This is a source-only preview. Bring **Rust and Cargo** to build it and a **VRM 1.0 avatar you have permission to use** to display an avatar. See the [README](README.en.md#try-it-locally) for Linux system dependencies. You do not need an AI model, a LoRA adapter, an API key, OBS, a microphone, or a webcam just to preview an avatar.

### What to bring for each optional feature

| To use… | Bring… |
| --- | --- |
| Local AI chat | A supported local LLM server and model. Start the server, then select the endpoint URL and model ID in vomora. [Connection examples](README.md#ローカルllmを選ぶ) |
| Character dialogue style with LoRA | **Optional.** A compatible, properly licensed LoRA adapter for your base LLM. Load the adapter on a server that supports it and select the model ID it exposes. vomora does not bundle, fetch, train, or load adapters itself. |
| Text-to-speech | This source preview's live playback is macOS-only. The built-in macOS voice needs no separate speech engine or API key. For VOICEVOX, Irodori-TTS, or MLX-Audio, bring the compatible local engine, its models, and voice assets. |
| Microphone transcription | A microphone recognized by your OS, recording permission, `whisper-cli` from whisper.cpp, and a compatible model file. Transcribing an existing WAV does not need a microphone. |
| Face tracking | For the macOS tracker, a webcam (built-in is fine), camera permission, and a build with `macos-camera`. An external VMC setup needs its own tracker and hardware. Stage camera views do not need a webcam. |
| OBS capture, streaming, or captions | Install OBS separately. Ordinary window capture does not need Syphon. Syphon is optional on macOS and requires a compatible build and its framework. Captions are opt-in; check the OBS preview before streaming. |
| Cloud AI or speech | An account and an API key for the chosen endpoint. This may send data outside your computer and incur charges. A local endpoint without authentication does not need a key. |
| Offline WAV voice effects | An input WAV file. No microphone, LoRA, or cloud API is needed. |

**Licenses and keys:** Check each avatar, voice, model, and adapter's terms separately for streaming, commercial use, and redistribution. Keep keys in the supported local credential store or designated environment variable. Never put them in the README, Git, or shared logs.
