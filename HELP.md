# vomora Help

[日本語](#日本語) · [English](#english) · [視聴者入力の権限境界 / Viewer-input permissions](docs/VIEWER-INPUT-SAFETY.md)

## 日本語

### 最初に用意するもの

公開版はソースのみです。ビルドには **Rust と Cargo**、アバターを表示するには **利用許諾のある VRM 1.0 ファイル**を用意してください。Linuxのビルドに必要なOSライブラリは [README](README.md#ローカルで試す) にあります。最初にVRMを表示するだけなら、AIモデル、LoRA、APIキー、OBS、マイク、Webカメラは不要です。

### 最小構成の早見表

[日英共通の機能別早見表](docs/FEATURE-REQUIREMENTS.md)で、表示・会話・読み上げ・マイク・OBSの必須品と検収範囲を分けています。

アプリ利用料やAPIキーなしで始めるなら、**表示だけ → ローカルの文字会話 → Macなら標準の声**の順です。空き容量や既に持っている機材・素材を先に確認してください。

### おすすめの始め方

1. **まずVRMを表示。** [READMEの手順](README.md#ローカルで試す)で起動し、利用許諾のあるVRM 1.0を1体読み込みます。この段階ではLLM、音声エンジン、OBSは不要です。
2. **次にテキスト会話。** [Ollama](https://ollama.com/)を起動し、端末で `ollama pull gemma3:1b` を実行します。vomoraの「ローカルAI」で **Ollama** を選び、接続先を `http://127.0.0.1:11434`、モデルIDを `gemma3:1b` にして、短く「こんにちは」と送ります。[Gemma 3 1B](https://ollama.com/library/gemma3:1b) は接続確認用の軽量な例で、必須でも同梱でもありません。初回取得にはネット接続が必要ですが、この設定での会話はローカルです。すでにLM Studioなどを使っているなら、[接続例](README.md#ローカルllmを選ぶ)に沿って手持ちのモデルで構いません。
3. **Macで声を確認。** 音声設定で **macOS（say）** を選び、「音声テストへ」から短く試します。聞こえなければ、macOSの「サウンド → 出力」とvomoraのミュートを確認します。音だけ先に試すなら、手書きの会話台本に `1: こんにちは。` と入れて再生すれば、LLMは不要です。
   - **発話の出力 → 自動（固定しない）** は、新しい発話のたびに利用可能なmacOSの既定出力を使います。既定先が使えないとき（Bluetoothの切断・残量0%など）は、内蔵を優先して利用可能な別のスピーカーを選びます。機器名を選んだ場合は固定になり、その機器が使えなくても別の出力には切り替えません。Bluetoothの残量不明は0%とは別です。**自動選択から内蔵スピーカーを除外**を有効にすると、自動モードでは内蔵出力がシステム既定でも使いません。ほかに出力がなければ発話しません。
   - 発話開始後に出力先が使えなくなったら、その発話を失敗として扱い、別の機器に切り替えたり自動で読み直したりしません。再判定は次の新しい発話だけです。macOS全体の出力設定、BGM、マイクは変更しません。「直近の発話に選んだ出力先」の名前はローカル表示だけで、聴こえたことの確認ではありません。BluetoothでRealtimeを使う場合は、受信完了後にその発話に選んだ機器で再生します。
4. **動いたら共演へ。** [共演ステージ](docs/STAGE.md#日本語)で2体目を足し、`1:` と `2:` の短い台詞を別々の声で再生します。そのあと、必要に応じて音声エンジンやOBSを追加してください。LoRAは最初から用意しなくて大丈夫です。

### ライブ会話のモデル選び

- **テンポ重視なら軽量モデルから。** `gemma3:1b` は接続確認用の例です。軽量モデルのほうが最初の声が早く出ることがありますが、返答の自然さや正確さも確認してください。
- **31B・35Bも選択肢。** [Gemma 4 31B](https://ollama.com/library/gemma4:31b) や [Qwen3.5 35B-A3B](https://ollama.com/library/qwen3.5:35b-a3b-q4_K_M) は別途取得する例です。対応するローカルサーバーで動かし、vomoraでそのモデルIDを選びます。演技や長めの返答でメリットがあり、待ち時間が許容範囲なら、大型を選んでも構いません。このプレビューでの実機速度は未検証です。
- **比べ方。** 普段のVRM・読み上げ・OBSを使い、同じ短い質問20個で、マイク入力を終えてから（テキストなら送信から）最初の声が聞こえるまでを計測します。ライブの目安の一例は **20回中18回以上が2秒以内**。保証値ではありません。声が出なかった回は未達とし、返答の質も見て選んでください。

### モデルIDと遅延を確認する

同じ名前でも `actor:Q4_K_M` と `actor:Q8_0` は別のIDです（架空例）。一覧が取得できる接続先ではサーバーが返す完全なIDを選び、大文字・小文字も合わせます。一覧の一致はモデル名の確認であり、その量子化を意図していたことや生成成功を保証しません。未取得や古い一覧では一致を判定しません。

機材（CPU/GPU、メモリ、OS、音声出力、OBS有無）とモデルID・量子化、質問、LLMのウォーム状態を揃え、区間ごとにミリ秒で記録します。送信→最初の有意味テキスト、音声合成要求→アプリの最初の再生コールバック、送信（または発話終了）→実際に聞こえた最初の音は別の計測です。最後は人や独立受信機器で観測し、コールバックから推定しません。軽量・大型の実測値を掲載するときはこの機材と区間も明記します。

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

### Minimum setup at a glance

The [shared bilingual requirements table](docs/FEATURE-REQUIREMENTS.md) separates display, chat, speech, microphone and OBS requirements and evidence.

For a path with no app fee or API key, **display an avatar → try local text chat → test the built-in voice on a Mac**. Check your free disk space and start with hardware and licensed assets you already have.

### Recommended first run: avatar, chat, then voice

1. **Display one avatar.** [Build and launch vomora](README.en.md#try-it-locally), then load a VRM 1.0 avatar you have permission to use. You do not need an LLM, a speech engine, or OBS for this step.
2. **Try a text reply.** Start [Ollama](https://ollama.com/) and run `ollama pull gemma3:1b` in your terminal. In vomora, select **Ollama** under **Local AI**, set the endpoint to `http://127.0.0.1:11434` and the model ID to `gemma3:1b`, then send a short greeting. [Gemma 3 1B](https://ollama.com/library/gemma3:1b) is a lightweight connection-test example. It is neither required nor bundled. The initial download needs internet access; chat uses the local server with these settings. If you already use LM Studio or another supported server, use your existing model and the [connection examples](README.md#ローカルllmを選ぶ).
3. **Test speech on a Mac.** Select **macOS (say)** under Audio and open **Voice test** for a short test. If you hear nothing, check macOS Sound output and vomora's mute setting. To test speech before setting up an LLM, play a handwritten dialogue line such as `1: Hello.`.
   - **Speech output → Automatic (no fixed device)** uses the available macOS default for each new utterance. If that output is unusable (such as disconnected Bluetooth or Bluetooth reported at 0%), it looks for another available speaker, preferring the built-in output. Choosing a named device fixes speech to that device with no fallback. Unknown battery level is not treated as 0%. Turn on **Exclude built-in speakers in automatic mode** to skip the built-in output even when it is the system default. Speech will not start if no eligible output remains.
   - If the chosen output becomes unavailable after an utterance starts, the app fails that utterance without switching outputs or replaying it. Only the next new utterance can choose a new route. This does not change macOS output settings, BGM, or microphone input. The last chosen device shown locally is not proof you heard it. On Bluetooth, Realtime speech is played after the audio has been received in full.
4. **Add a second actor.** In the [cast stage](docs/STAGE.md#english), try short `1:` and `2:` lines with different voices. Add other speech engines or OBS only when needed. You can start without LoRA.

### Local model server not running

You can still use **Choose VRM** with a local VRM 1.0 file. To enable chat:

1. Start the local model server separately and make sure it has a model available. Do not switch to a cloud service just to make the error disappear.
2. Under **Local AI**, choose the provider. Check your actual endpoint and server-side model ID. See the [connection examples](README.md#ローカルllmを選ぶ) if your port differs.
3. For compatible endpoints, **List models (no generation)** requests the model list from the configured server. It uses the network to reach that server but does not send a chat message. If your server does not expose a model list, enter the exact ID manually. Retry a short message only after confirming the endpoint and model.

### Choosing a model for live conversation

- **Start small for quick replies.** `gemma3:1b` is a connection-test example. A smaller model may get the first spoken reply out sooner, but also listen for natural, accurate answers.
- **31B and 35B models are options too.** [Gemma 4 31B](https://ollama.com/library/gemma4:31b) and [Qwen3.5 35B-A3B](https://ollama.com/library/qwen3.5:35b-a3b-q4_K_M) are examples you can download separately. Run the model on a compatible local server and select its model ID in vomora. Use a larger model if you prefer its roleplay or longer answers and the delay works for you. Live latency with these models has not been verified for this preview.
- **Compare on your own setup.** Use your usual avatar, TTS, and OBS setup. Try the same 20 short prompts and time from the end of mic input (or text submission) to the first audible speech. One example live target is **within two seconds on at least 18 of 20 trials**, not a guarantee. Count trials with no audible reply as misses, and consider the quality of the answers too.

### Check the exact model ID and measure latency

`actor:Q4_K_M` and `actor:Q8_0` are different IDs in this synthetic example. For endpoints with a model list, select the complete, case-sensitive server ID. An exact match is not proof of generation or of the quantization you intended. A missing or stale list gives no verdict.

Compare the same prompts, model warm-up state, OS, CPU/GPU, memory, sound output and OBS setup. Record the complete model ID and quantization. Measure in milliseconds and distinguish submit to first meaningful text, TTS request to first app callback, and submit (or end of speech) to first audible sound. The last one needs an independent observation, not an app callback. Report the machine and interval with any small-versus-large-model results.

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

## 壊れた設定を復旧 / Recover unreadable settings

設定を読めない起動では音声をミュートし、元ファイルを自動で置き換えません。
既知の正常なローカルの設定バックアップがある場合だけ、**先に対象のvomoraを終了**し、対象と同じ版の実行ファイルを指定して次を実行します。
バックアップを共有・送信する必要はありません。

```sh
/path/to/aivtuber --show-settings-target
/path/to/aivtuber --preview-settings-recovery "/exact/settings.json" "/path/to/local-settings-backup.json"
/path/to/aivtuber --recover-settings-from "/path/to/local-settings-backup.json" --confirm-target "/exact/settings.json"
```

まず1行目が表示したパスを確認し、該当する `/exact/settings.json` に置き換えてください。3行目だけが対象の `settings.json` を選んだバックアップで置き換えます。復旧専用で、空のJSONや手書きの初期化用ファイルは使わないでください。現行の保存形式にある接続方式とモデルIDを含む、同じ版で保存した既知の正常なバックアップを使います。GUIと同じ設定フォルダーを使います。正常に読める設定、存在しない設定、対応しないバックアップ、4 MiBを超えるファイルは置き換えません。プレビューでは対応外のバージョンと壊れたJSONを区別します。同じ正常な内容がすでに保存されていれば変更も退避も行いません。
復旧に成功した場合は元の壊れたファイルを同じ設定フォルダーの `settings.damaged-*.json` に残し、その場所を表示します。
コマンドはアプリを起動しません。通常起動後、発話する前に音声方式と出力機器を手動で確認してください。
同名候補は `--describe-settings-backups` に選んだファイルだけを順に渡すと、入力順と更新時刻（Unix秒）で区別できます。作成元は検証できないので「不明」と表示します。プレビューには変更カテゴリごとの件数だけを追加し、設定値は表示しません。
復元コマンドに `--offer-undo` を付けると、ローカルの対話端末で同じ実行中に1回だけ `UNDO` を選べます。元は読めない設定なので、戻すと次回起動時も読めなくなります。復元後に対象または退避コピーが変わった場合は取り消せません。プレビュー・同一内容の再選択では、設定の再読み込みは必要ありません。

If launch reports unreadable settings, the original is not overwritten automatically. Close the affected app first, then explicitly supply a known local backup using the same build and command above. Use the first command to verify the exact target, then pass that same path as the confirmation. Only the last command replaces the target with the backup. An empty JSON object is not a backup. The original bytes are preserved locally. The command does not start the app; check voice and output settings after opening it normally. Do not share the backup.

## 権限と持ち運び / Permissions and portable layouts

| 操作 / Goal | 必要な許可 / Permission |
| --- | --- |
| ローカルVRMの表示だけ / Local avatar display | VRMファイルを選ぶだけ。カメラ・マイク・画面収録は不要。 / Pick the local file; no camera, mic, or screen recording permission. |
| マイク字幕 / Mic captions | マイクを使うときだけ録音許可。 / Microphone permission only for mic input. |
| 内蔵の顔トラッカー / Built-in face tracking | 使うときだけカメラ許可。拒否しても表示だけなら不要。 / Camera permission only for tracking; it is not needed for display alone. |
| OBSで画面やウィンドウをキャプチャ / OBS window or display capture | OSと選んだ取り込み方式に応じてOBS側で許可。 / Grant capture permission to OBS only as required by the chosen OS and capture method. |

`ローカルの共演設定 → レイアウトひな型 → 別の端末でVRMを選び直す`
`Local cast setup → layout template → choose local VRMs again on the other device`

ひな型が運ぶのはカメラ・レイアウトと枠番号だけ。VRMファイルやパス・名前・声・接続先・APIキーは運びません。端末固有の設定バックアップとは別物です。
The template carries the camera, layout, and slot numbers only. It does not carry VRMs, paths, names, voices, endpoints, or API keys. It is not a device settings backup.

## 初回の検収 / First-run acceptance

最初のVRM、ローカル会話、音声、OBSの非公開プレビューとキーボード操作は
[初回・配信操作の検収](docs/OPERATOR-FIRST-RUN.md)に分けて記録します。
For a first-run checklist covering local chat, audio, private OBS preview, and keyboard controls, see [Operator first-run acceptance](docs/OPERATOR-FIRST-RUN.md).


## 緊急音声停止 / Stop audio

- 緊急音声停止: アプリが前面の間は `Control + Option + Shift + M`。キーが届かないときは画面のボタンを使います。
- Stop audio: While the app is focused, use `Control + Option + Shift + M`. If the shortcut is intercepted, use the on-screen button.
- macOSのバックグラウンド登録は任意・今回限りです。衝突した場合はアプリ内で停止できます。
- The optional macOS background shortcut is session-only. A conflict leaves the in-app stop available.


## キーの表示と物理位置 / Display labels and physical keys

- 表情のF1〜F5は物理ファンクションキーです。Macの機種とシステム設定によってはFnまたは地球儀キーを併用します。配信セットの数字は上段の数字キーで、テンキーではありません。
- Expression F1–F5 assignments use the physical function keys. Some Mac keyboards require Fn or Globe. Show preset numbers use the top row, not the numeric keypad.
- 刻印や入力方式が違っても、表示言語や配列に合わせて保存済みの割当を変換しません。表情キーは適用・保存するまで旧割当のままです。
- Printed legends can vary by layout. Changing the display language or layout does not rewrite saved assignments. Old expression bindings remain active until you apply and save.


- 入力欄で「2」と入力しても配信セットは変わりません。入力欄の外で、割当済みの上段キーを例として `Control + Option + 2` で押すと選んだセットの適用を要求します。処理中の押下は予約しません。
- Typing “2” in a text field does not change the show preset. Outside text input, for an assigned top-row key, press e.g. `Control + Option + 2` to request application. A press refused while busy is not queued.

## 表示設定と単体セットの持ち運び / Portable display and show settings

- 表示設定だけの匿名ファイル: `--export-presentation-settings SOURCE.json NEW.json`。言語、単色背景、補助光だけを保存し、接続先・機器・人物設定・ファイル参照は含みません。読み込みは `--import-presentation-settings NEW.json --confirm-target "/exact/settings.json"`。指定した表示設定だけが次回起動から変わります。
- 単体セット: `--export-single-show SOURCE.json SHOW_ID NEW.json --share-title "共有タイトル"`。入力した公開用タイトルと一部の舞台表示だけを保存します。既存ファイルは上書きしません。読み込みは `--import-show-as-candidate NEW.json --confirm-target "/exact/settings.json"`。追加されるのは未適用の候補1件です。同名セットは上書きせず、読み込みだけでは再生や接続を開始しません。
- Close the affected app before importing. Use `--show-settings-target` to verify the destination. The anonymous presentation exchange includes only language, built-in background and fill; single-show exchange includes the explicitly supplied title and a bounded stage subset. Imports do not change the current show or carry private assets, endpoints or credentials.

- 同名を取り込む場合は、単体取込の末尾で `--skip-duplicate`（変更なし）または `--share-title "新しい名前"`（別セットとして追加）を選びます。既存セットは上書きしません。 / Choose skip or a new title; imports never overwrite an existing preset.
- `--preview-shared-show NEW.json --transparent-output unavailable ja` は読み取り専用です。対象環境に合わせて `supported` / `unavailable` を指定し、プレビュー言語は `ja` / `en` から選びます。環境の実測ではありません。 / Preview uses declared target capabilities only and does not change any settings.
- 単体取込で表示された ID と自分で選んだ素材を指定: `--bind-shared-show-vrm SHOW_ID "/local/model.vrm" --confirm-target "/exact/settings.json"`。取り込んだ候補だけの参照を保存します。VRMの描画・読込確認は別です。 / Relink one imported candidate to a selected local VRM without loading or applying it.
- `--import-shared-show-batch BATCH.json --confirm-target "/exact/settings.json"` は共有セット JSON の配列（最大32件、ファイル上限16 KiB）を読み込み、追加・不正・重複・上限を入力順で報告します。 / Batch imports report one result per row, do not import assets, and do not activate a show.
- 選んだセットだけを元の一覧順で書出し: `--export-selected-shows SOURCE.json NEW.json --select SHOW_A "公開名A" SHOW_C "公開名C"`。形式v2は必要素材の種類だけを記録し、VRM・BGMのファイルやパスは同梱しません。形式v1も取込可能です。 / Export only selected sets, in local list order. V2 records asset kinds, not files or paths; V1 remains readable.
- 未知項目入りのファイルは適用せず、事前確認では未知項目の数と不足した既知項目を表示します。`--check-shared-show-assets SOURCE.json SHOW_ID` で必要素材を再点検。BGMが必要な候補の再指定は `--bind-shared-show-bgm SHOW_ID "/local/song.wav" --confirm-target "/exact/settings.json"`。 / Unknown fields are refused without modifying the file. Rechecking reports only remaining missing references, not successful rendering or playback.
- 配信セット画面の「最新の共有候補」から該当行へ移動できます。移動だけではセットを適用しません。 / The latest shared-candidate shortcut scrolls to its row without applying the set.
- 作業前に `--portable-show-limits` で取込上限を確認できます。書出しに成功した場合だけ保存先を表示し、失敗時や取り消しでは移動先を作りません。 / Check import limits before opening a file. A destination is shown only after a successful save.
- 会話は読み返し中に新着が来てもその位置を保ち、「最下部へ」で最新に移動できます。複数行下書きでは Enter で改行し、送信はボタンまたは画面に表示されたショートカットを使います。 / Jump to latest only when you want to; in multiline drafts, Enter adds a newline.
- 確定済みの会話は本文の一部を選んでコピーできます。「本文をコピー」は一発言の全文です。履歴消去は対象の会話だけで、プロフィールと配信セットは変更しません。
- 下書きの例文は入力欄が空のときのヒントだけです。長文の貼り付けは自動送信しません。文字数カウンターは送信上限と同じコードポイント単位で、結合記号なども別々に数えます。
- BGMの「WAVのループ境界をなじませる」は既定OFFです。対応する16-bit PCM WAV（16 MiB以下）の先頭と末尾だけを短く補正します。元ファイルと曲のフレーム数は変えません。ループ再生には繰り返しごとに別プロセスを起動せず同じプレーヤーを使います。 / The optional PCM16 WAV loop-seam setting changes an in-memory copy only and retains the original frame period.
- 音声忠実度の検証では「内容が違う／追加された／末尾が抜けた／聞き取れない」を分け、生音・本文は記録しません。固定文の末尾照合は検証用で、実スピーカーの確認とは別です。
