# vomora 0.2.0 — Public Preview Candidate

[English](README.en.md) · [使う機能ごとに自分で用意するもの](HELP.md#日本語)

**ローカルAIの返事を、VRMアバターにしゃべらせる。**

vomora（ヴォモーラ）は、手持ちのVRMアバターに、好みのAIと声を組み合わせるデスクトップアプリです。OllamaやLM Studioなど、使い慣れたローカルAIサーバーを選べます。アバターだけの無音録画や、マイクを使わないWAVの声色変換にも対応する設計です。

名前の由来は **voice** と、日本語の音の拍を表す **mora**。RustとBevyで開発しています。

**無料で使えて、フォークも歓迎。** アプリ本体のソースはMITまたはApache-2.0のどちらかを選んで利用・改変・再配布できます。同梱する第三者コードや、別途用意する素材・サービスにはそれぞれの利用条件があり、外部サービスには料金がかかる場合があります。

0.2.0は配布用アプリではなく、ソースのプレビュー版です。標準ビルドにApple SDK、Xcode、Swift、Syphonは不要です。

公開名は **vomora** です。既存の実行ファイル名 `aivtuber` とパッケージ識別子は互換性のため変更していません。

## 表示言語

操作パネル上部の「日本語 / English」で主な操作ラベルを切り替えます。選んだ言語は次回起動にも保存されます。詳細設定の一部、技術診断やエラーには日本語が残ります。AIの返信・読み上げ言語は変わりません。

## ローカルで試す

RustとCargoが必要です。Linuxで必要な音声・ウィンドウ関連のネイティブパッケージは、[BevyのLinuxビルド要件](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md)を参照してください。VRM、AIモデル、音声エンジン、APIキーは同梱しません。

```sh
cargo build --locked
cargo run --locked
```

起動後に利用許諾のあるVRM 1.0を選びます。非macOSでは音声出力の初期状態はミュートです。この候補のリアルタイム読み上げ・BGM再生はmacOS向けの経路のみで、LinuxではローカルWAV変換を確認済みです。会話生成には、たとえば別途起動したローカルOllamaと利用できるモデルを明示的に選びます。クラウド経路は別設定で、データ送信や課金が生じ得ます。

この候補は専用の設定ディレクトリとアプリ識別子を使用します。既存インストールの設定やキーチェーンを引き継がず、既存アプリを置き換えません。独自のキャッシュ設定は不要です。Irodoriは原則として別途起動し、接続先を指定してください。管理起動を使う場合だけ `AIVTUBER_IRODORI_SERVER_DIR` と `AIVTUBER_IRODORI_HF_HOME` に既存の絶対パスを指定します。

### ローカルLLMを選ぶ

設定の「ローカルAI」で使っているアプリを選びます。選択だけでは通信しません。下の「接続方式（詳細）」では、既存方式やモデルID・URLを自由に指定できます。

| バックエンド | LLM経路 | URLの例 |
| --- | --- | --- |
| Ollama | ローカルAI → Ollama（専用経路） | `http://127.0.0.1:11434` |
| llama.cpp の `llama-server` | ローカルAI → llama.cpp | `http://127.0.0.1:8080/v1` |
| LM Studio | ローカルAI → LM Studio | `http://127.0.0.1:1234/v1` |
| Ollama の互換API | OpenAI互換API → Ollama互換 | `http://127.0.0.1:11434/v1` |
| MLX-LM | MLX-LM / oMLX（localhost） | `http://127.0.0.1:8080/v1` |
| oMLX | ローカルAI → oMLX | `http://127.0.0.1:8000/v1`（[oMLX公式](https://github.com/jundot/omlx)） |

OpenAI互換の `/v1/chat/completions` に対応する他のローカルサーバーも、ベースURLとモデルIDを手入力できます。URLは例です。llama.cppとMLX-LMを同時に起動するなら別々のポートを指定してください。ボタンはURLを入力するだけで、サーバー起動・モデル取得・通信はしません。認証を自分で設定した場合は接続先専用のキーを利用します。クラウドへの自動切替はありません。対応範囲はテキスト会話で、各サーバーの固有機能や実モデルの動作は別途検証が必要です。

MLX-LM / oMLXのキーはポートを含む接続先ごとに保存します。旧共通キーは自動移行しません。必要なら新しい設定画面から接続先を確認して再登録してください。環境変数では `AIVTUBER_PUBLIC_MLX_LM_API_KEY` と `AIVTUBER_PUBLIC_MLX_LM_API_KEY_URL` を対で設定し、接続先が一致する場合だけ使います。localhostの会話はシステムのHTTPプロキシを使いません。

同じPC上の互換サーバーは「モデル一覧を取得（生成なし）」で `GET /models` を明示的に呼べます。未対応ならモデルIDを手入力してください。

仕様: [LM Studio](https://lmstudio.ai/docs/developer/openai-compat) / [llama.cpp サーバー](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) / [Ollama OpenAI互換API](https://docs.ollama.com/api/openai-compatibility)。

### macOSだけの任意機能

- 内蔵カメラでの顔追跡は、Macで `cargo build --locked --features macos-camera` を選んだ場合だけSwiftヘルパーをビルドします。標準ビルドでは外部のVMCトラッカーを使えます。
- Syphon送信はmacOS向けの任意機能です。既定では無効。通常のOBSウィンドウ取り込みや純Rust録画にSyphonは不要です。
- WAVのオフライン変換はAppleの音声機能を使いません。Windowsでファイルのアクセス権は保存先フォルダーの方針に従います。
- Debian 13 (x86_64)、Rust 1.100.1で現行ソースの全ターゲット型チェックが通過しました。先行の0.2.0候補ではLinuxのネイティブビルドとWAV変換、MacでVRMの画面表示を確認しました。新しい接続設定の実応答、LinuxとWindowsの描画・実機音声は未検収です。

## 0.2.0の変更
- 配信プリセットと自動表情を追加。
- OBS取り込みとは独立した、アバターだけの無音MJPEG/AVI録画を追加（720p、最長30秒）。Syphon送信は対応ビルドのみ。
- 音声設定にローカルWAVのボイスチェンジを追加。マイクや自動再生はなく、新しいWAVへ保存します。ライブ変換とAV1は未実装です。
- 公開候補は開発版と別のKeychainを使い、明示的に設定した `AIVTUBER_PUBLIC_*_API_KEY` だけを環境変数から読みます。

## ライセンス

Copyright (c) 2026 Mora Cabin

アプリ本体は [MIT](LICENSE-MIT) または [Apache-2.0](LICENSE-APACHE) のいずれかを選んで利用できます。同梱する第三者コードにはそれぞれのライセンスが適用されます。

- [VRMモデルの用意](docs/VRM.md)
- [サードパーティーの出典・ライセンス](THIRD_PARTY_NOTICES.md)
- [公開前チェックリスト](PUBLIC_RELEASE_CHECKLIST.md)

このスナップショットのフルビルド、署名、実機録音・再生、OBS連携は未検収です。


### OBS字幕とSyphon（更新候補）

- 「配信出力・OBS」で字幕をこの起動中だけオンにし、画面に表示されたUTF-8ファイルをOBSのテキストソースで「ファイルから読み取り」に指定します。既定はオフ。AIは再生完了後、マイクは手動録音の認識完了後に表示されます。未送信のマイク認識も表示されるので、まず非公開プレビューで確認してください。常時録音はしません。
- Syphon対応macOSビルドでは起動時の送信を個別に選べます。既定はオフで、OBSの配信や録画を開始する設定ではありません。標準ビルドにはSyphonもAppleのSDKも不要です。
- macOS標準の読み上げに残った山括弧を安全な形式で渡し、既知の表情タグで無音になる問題に対処しました。開発版Mac実機でテスト音声とOBS映像の自動再接続を確認しました。この公開候補での実マイク字幕、Linux／Windows GUIは未確認です。
