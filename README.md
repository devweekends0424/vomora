# vomora

**Create your own virtual cast.**

好みのAI、アバター、声を組み合わせて、あなただけの共演ステージを。

![Source 0.2.2](https://img.shields.io/badge/source-0.2.2-4658a4) ![Rust](https://img.shields.io/badge/built_with-Rust-orange) ![Bevy](https://img.shields.io/badge/engine-Bevy-256b75) ![MIT or Apache-2.0](https://img.shields.io/badge/license-MIT_or_Apache--2.0-blue)

[English](README.en.md) · [はじめ方](#ローカルで試す) · [詳しいヘルプ](HELP.md#日本語) · [共演ステージ](docs/STAGE.md#日本語)

## AIとアバターで、会話を演出する

vomoraはRustとBevyで作った、ローカルAI志向のVRMデスクトップアプリです。
アバター1人でも、複数のキャラクターによるロールプレイでも。
声・表情・カメラを組み合わせ、会話を小さな番組や物語にできます。

![実機でのVRM3体の表示検収](https://raw.githubusercontent.com/devweekends0424/vomora/43ef39694fd3d11d511f6806024854ba3542f415/stage-preview.png)

*0.2.2の先行候補をMacで無音検収した実機画面。サンプルモデルの表示例で、会話や配信の動作を示したものではありません。[モデルの出典・利用条件](https://github.com/devweekends0424/vomora/blob/43ef39694fd3d11d511f6806024854ba3542f415/README.md)*

## 自由に使って、自由に作り替えてください

**フォーク歓迎。事前連絡や許可は不要です。**

- 自分用のAIキャラクター、配信ツール、創作支援アプリを作る。
- 好きな機能だけ取り出したり、独自のUIや会話機能を追加する。
- 商用・非商用を問わず、アプリ本体のコードを利用・改変・再配布する。

アプリ本体は [MIT](LICENSE-MIT) または [Apache-2.0](LICENSE-APACHE) の選択制です。選んだライセンスの条件と著作権・ライセンス表示を守ってください。第三者コード、VRM、モデル、音声サービスは各自の条件が適用されます。[第三者ライセンス](THIRD_PARTY_NOTICES.md)

## 0.2.2の変更

| できること | 特徴 |
| --- | --- |
| 複数人の共演 | VRMごとに名前、声、対応エンジンでピッチを設定。台本やAIロールプレイに対応 |
| 自動カメラ | 全員表示、出演者固定、話者追尾 |
| ローカルAI | Ollama、LM Studio、llama.cpp、MLX-LM、oMLX、OpenAI互換サーバーを選択 |
| 表情・音声 | 自動表情、口パク、音声出力先の自動選択・手動指定を備える |
| 配信・映像 | OBSウィンドウ取り込み、任意のmacOS Syphon、字幕、アバターのみの無音録画 |

台本の読み上げにはLLMやLoRAは不要です。外部サービスは任意。ローカル経路からクラウドへ自動切替しません。OS・音声・映像経路ごとに対応範囲が異なります。

## ローカルで試す

1. RustとCargoを用意し、ソースを取得して起動。
2. 利用許諾のあるVRM 1.0を読み込む。
3. 好みのローカルLLMや対応音声エンジンを接続。

```sh
git clone https://github.com/devweekends0424/vomora.git
cd vomora
cargo run --locked
```

[Linuxのビルド依存](https://github.com/bevyengine/bevy/blob/main/docs/linux_dependencies.md) · [機能ごとに必要なもの](docs/FEATURE-REQUIREMENTS.md) · [VRMの用意](docs/VRM.md)

### ローカルLLMを選ぶ

[接続先URL・モデルの設定例](docs/SETUP.md#ローカルllmを選ぶ) · [表示 → 会話 → 声の順で試す](HELP.md#おすすめの始め方)

### 通信なしで最初の表示へ

[オフラインでの初回表示手順](docs/SETUP.md#通信なしで最初の表示へ)。VRM表示だけならLLM、APIキー、OBS、マイクは不要です。

### OBS字幕とSyphon（更新候補）

[OBS字幕とSyphonの詳細](docs/SETUP.md#obs字幕とsyphon更新候補)。通常のOBSウィンドウ取り込みにSyphonは不要です。

## 現在の公開範囲

**0.2.2のソースプレビュー**。インストーラー、事前ビルド済みアプリ、VRM、モデル重み、認証情報は同梱していません。標準ビルドにApple SDK、Xcode、Swift、Syphonは必須ではありません。Macではビルドと先行候補の3体表示を確認。実機音声・GUIロールプレイ・配信の全経路、Linux／WindowsのGUIは別途検収が必要です。

[詳しいセットアップ](docs/SETUP.md) · [検収範囲](docs/COMPATIBILITY-EVIDENCE.md) · [変更履歴](docs/RELEASE-NOTES.md) · [公開前チェックリスト](PUBLIC_RELEASE_CHECKLIST.md)

Copyright (c) 2026 Mora Cabin. 名前の由来は voice + mora（音の拍）。
