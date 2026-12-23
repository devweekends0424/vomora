# vomora 0.2.2 — ソースプレビュー候補 / Source preview candidate

これはリリース用の下書きで、公開済みという意味ではありません。
Draft release notes. This does not mean the candidate has been published.

| | 日本語 | English |
| --- | --- | --- |
| 追加 / Added | VRMの共演、出演者別の名前・声、番号付き台本、話者を追うステージ視点 | Multi-avatar stage, per-actor names and voices, numbered scripts, and a speaker-following camera |
| 制限 / Limits | ソースのみ。標準ビルドにSyphonは不要。ライブ音声はこの候補ではMac向け。VRM・モデル・OBSは同梱しない | Source only. No Syphon required for the standard build. Live audio is Mac-oriented in this candidate. Avatars, models, and OBS are not bundled |
| 実機確認 / Evidence | 先行Mac版で画面の共演と画角、先行Linux版でネイティブビルドとWAV変換を確認 | Earlier Mac preview: cast and framing. Earlier Linux preview: native build and offline WAV conversion |
| 未検収 / Unverified | このアーカイブそのものの最終スモーク、Linux／WindowsのGUI、実マイクと共演版のOBS連携 | Final smoke test on this exact archive, Linux/Windows GUI, and real microphone plus cast-to-OBS integration |
| 初回 / Start | Cargoでビルドし、許諾のあるVRM 1.0を表示。ローカルAI・音声はその後で追加 | Build with Cargo and display a licensed VRM 1.0; add local AI and speech afterward |
| ライセンス / License | MITまたはApache-2.0を選択。第三者の素材とサービスは各自の条件 | MIT or Apache-2.0 at your option; separate terms for third-party assets and services |

[導入 / Japanese setup](../README.md#ローカルで試す) · [English setup](../README.en.md#try-it-locally) · [Help / 自己調達](../HELP.md) · [Third-party notices](../THIRD_PARTY_NOTICES.md)


## 候補の識別 / Candidate identity

| 記録 / Record | 確認した範囲 / Verified scope |
| --- | --- |
| ソース候補 / Source candidate, `4dc26f179c16d89c385c5a5ccede465b5ab64706` | ローカルのソースアーカイブの内容と389ファイルのハッシュを照合。配布、実GUI、実機音声の証拠ではない。 / Local source archive matched its manifest (389 payloads). This is not distribution or native GUI/audio evidence. |
| Mac別名検証版 / Separate Mac QA app, `f24f785551df4a768675859296b9c23970862821` | この名前空間の無音起動と通常版からの設定隔離のみ。配布候補でもソース候補の同一バイナリでもない。 / Silent startup and settings isolation only. It is not the distributed app or a binary identified by the source archive hash. |
| 旧r7・先行Linux / Earlier r7 and Linux previews | 先行版の実測は[方式別の証拠](COMPATIBILITY-EVIDENCE.md)に区分。上の候補へ転用しない。 / Earlier checks are separately scoped in the evidence table, not inherited by either candidate above. |

バージョン名や「最新」で対象を推定せず、検収記録と同じコミットを指定する。
ネイティブ版ではさらに実行ファイルのSHA-256を照合する。
旧r7のランチャーや公開済み候補の表示をこの文書は変更しない。

Identify a candidate by the exact recorded commit, not by “latest” or the
version label. For a native app, also match the binary SHA-256. These notes do
not modify or verify the legacy r7 launcher or old published artifacts.

## 固定した開発差分 / Fixed development comparison

- 比較元 / Local development baseline: `58f546bc944d4ec5ac141fda831d6a806ec7a0c6`
  （このローカル履歴に取り込んだ0.2.2ソース / the imported 0.2.2 development source）
- 比較先 / Snapshot reviewed through: `da3b91d155044c328f74a26fe6911dc51e63d884`
- この2つはローカルソースの比較で、公開タグでもアプリ配布物でもない。
  The diff is between two local source commits, not between GitHub releases or app binaries.
- 過去のアーカイブ検収・別名アプリの証拠は上表の範囲だけ。
  Earlier archive and separate app evidence remains scoped to the records above.

```sh
git diff --stat 58f546bc944d4ec5ac141fda831d6a806ec7a0c6 da3b91d155044c328f74a26fe6911dc51e63d884
```

[互換性と移行の区別 / Compatibility and migration](COMPATIBILITY-EVIDENCE.md#移行判定--migration-disposition)

## 既知の制約と未検収 / Known limits and pending checks

- **既知の制約:** この候補はリアルタイム再生がMac向け。ほかのOSは表示・文字会話から試し、確認済みのWAV変換とライブ音声は別に扱う。 / Live playback is Mac-oriented in this candidate. On other OSes, try avatar display or text chat first; offline WAV conversion is not live playback.
- **未検収:** 統合候補の実マイク字幕と共演OBSは未確認。障害が再現したとは記録しない。まずマイクを使わず、OBSは[非公開プレビュー](OBS-ACCEPTANCE.md#最初のプレビューは映像だけ--first-check-preview-only)だけ。 / Pending microphone and cast-to-OBS checks are not confirmed defects. Start without mic and use Preview only.
- **設定の読み込みエラーが出た場合:** 自動初期化せず、[復旧手順](../HELP.md#壊れた設定を復旧--recover-unreadable-settings)に沿う。別版の設定を上書きしない。 / If settings cannot be read, use the version-matched recovery instructions rather than resetting or copying another version's settings.

## 更新を戻す / Roll back a trial update

| 試した形態 / What you tried | 戻す手順 / How to return |
| --- | --- |
| 旧r7と別名の開発候補 / Legacy r7 plus separately named dev candidate | 旧r7アプリとその設定を残す。別候補だけを終了し、旧r7の実体と設定の組を再利用。候補の設定をr7へコピーしない。 / Keep the r7 app and its settings together. Close only the trial app; return to the matched r7 pair. |
| 0.2.0の公開ソースと0.2.2のローカル候補 / 0.2.0 source plus a local 0.2.2 candidate | ビルド前に、元のソース・固定依存・実行ファイル・対応する設定のバックアップを別に保存。戻すときは元の組で確認し、候補の設定は混ぜない。 / Preserve the original source, locked dependencies, executable and matching settings before the trial. Return to that original set. |
| 同じ設定領域を使うアプリを更新 / In-place update using the same settings profile | 更新前バックアップの版・実行ファイル・設定先を照合。対象アプリを閉じ、現在の設定も退避してから、利用者の承認がある場合だけ同じ版の元データを戻す。 / Match both versions and their profile first. Close the affected app, preserve current data, and restore the original pair only with approval. |

設定フォルダー、Bundle ID、署名、配布名が一致するとは限らない。KeychainはJSONに含まれない。
Settings directories, bundle identities and signing can differ; Keychain data is not part of settings JSON.
復旧コマンドは**読めない設定の救出用**であり、正常な設定を旧版へ戻すコマンドではない。
The recovery CLI is for unreadable settings, not a downgrade command for readable settings.
