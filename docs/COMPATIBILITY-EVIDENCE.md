# 互換性の確認状況 / Compatibility evidence

確認日 / Recorded: **2026-12-16**。各行は指定した範囲の結果のみを示す。
Passing a narrower check does not advance a feature to runtime-verified status.

| OS・方式 / Path | 確認範囲 / Evidence | 残り / Not established |
| --- | --- | --- |
| macOS / default cast | 先行0.2.0標準版で3アバター、話者追従、全員表示への復帰を画面で確認。/ Earlier standard 0.2.0: three avatars and speaker-follow/wide framing seen. | 統合後の最終候補 / Final integrated candidate |
| macOS / named presets and speech | 別名開発版で1人と3人の切替、再起動復元、3台詞の聴取を確認。/ Separate development candidate: 1↔3 switch, restored preset after restart, three lines heard. | 異なるVRMの一式と配信連携 / Distinct VRM assets across sets and full broadcast path |
| macOS / reply latency | 計測コードを静かなテストで検査。別名版の無音診断でLLM→WAV→口パクの計算を確認。/ Silent diagnostic confirmed local LLM→WAV→mouth-motion calculation. | 画面の送信から初音・Bluetoothまで / GUI submission through first audible output or Bluetooth |
| Debian 13 x86_64 / default | 先行候補の全ターゲット型チェック、ネイティブビルドと合成WAV変換の記録あり。/ Earlier candidate checked and built natively, with synthetic WAV conversion. | 統合後の再ビルド、GUIとライブ音声 / Integrated rebuild, desktop and live audio |
| Windows / default | 未検収 / Not tested | ネイティブビルド、VRM、設定の再起動復元、日本語・同名パス / Native build, VRM, persistence, Japanese and duplicate path names |
| OBS / Syphon | 先行Mac開発版の映像復帰を確認。/ Earlier development build restored video to OBS. | 共演の声・口・字幕・映像を通した最終候補 / Cast/audio/mouth/captions end-to-end on final candidate |
| マイク・Webカメラ / Mic and webcam | 合成WAVの文字起こしのみ。/ Synthetic WAV transcription only. | 実マイク字幕、実カメラ追跡 / Physical mic captions and webcam tracking |

公開候補の最終確認では、バージョン名だけでなく対象コミット、OS、機能フラグ、
入口、実測ログを一緒に記録する。 / For final acceptance, capture commit, OS,
features, test entry point, and evidence together; a version label alone is not sufficient.

## 移行判定 / Migration disposition

これは対象を指定した移行表で、製品全体の互換宣言ではない。
These dispositions apply only to the stated boundary; they are not an overall compatibility claim.

| 判定 / Disposition | 対象 / Exact boundary | 次の確認 / What to check |
| --- | --- | --- |
| 変更なし / Unchanged | 遅延CSVの既定v1列仕様 / Default latency CSV v1 header and cells | v2は明示指定した場合だけ。比較には[CSV仕様](latency-export-compat.md)を参照。 / Use v2 only when explicitly selected. |
| 移行必須 / Migration required | 共演ひな型を別の端末に移して実際に表示する場合 / Displaying an imported cast layout on a different machine | ローカルVRMを各枠に再指定。端末パスや声・接続設定はひな型で移らない。 / Relink local VRMs; paths, voices, and connections are not in the template. |
| 未確認 / Unverified | 最終候補のLinux・Windows GUI、実マイク、OBS受信 / Final candidate Linux/Windows GUI, physical mic and OBS receiver | 同じビルドを実機で個別検収。先行版や合成試験を転用しない。 / Verify the exact build independently; earlier or synthetic evidence is not enough. |

## CIと実機の受入境界 / CI and native acceptance boundary

| 確認 / Check | 合格に必要な証拠 / Required evidence | 現行候補 / Current candidate |
| --- | --- | --- |
| 標準CI / Standard CI | 該当ランナーのオフライン検査結果 / Offline checks for that runner | 実行結果ごとに記録 / Record per run |
| Macのショートカット / Mac shortcuts | 現候補上で実キーを押し、フォーカス内外の動作・抑止を観測 / Real key presses on the exact candidate, inside and outside text focus | CIが緑でも未検収 / Unverified even when CI is green |
| Debian 13 標準起動 / Debian 13 default launch | 現候補で合成VRMが実描画される / Exact candidate renders a synthetic VRM | HOLD：この候補の実機記録なし / No current native receipt |

### Debian 13の未検収を解く手順 / Clearing Debian 13 HOLD

許可済みのDebian 13デスクトップで、対象のコミットと実行ファイルSHA-256、OS・CPU、
標準機能構成とセッション方式を記録する。通常の利用者向け入口から標準版を起動し、
「基本 → アバター → VRMを選ぶ」で、配布可能な合成VRM 1.0を1体指定する。
数秒間、対象モデルの外見が描画されることを確認し、合成素材のSHA-256と観測結果を別々に保存する。
空画面、仮表示、旧フレーム、ファイル選択やログだけでは合格にしない。音声、カメラ、OBSは不要。
Use an authorized Debian 13 desktop. Record commit, executable and fixture hashes, OS, CPU,
default features and session type. Launch normally and observe actual synthetic model pixels;
a placeholder or a load log is insufficient. No audio, camera or OBS is needed.

## OS別の追加検収 / Additional native checks (V-0750–0754)

| 検収 / Check | 合格に必要な観測 / Required observation | 現行候補 / Current candidate |
| --- | --- | --- |
| Linux X11 / Wayland | 同じ標準候補を各セッションで起動し、選んだVRMが両方で実描画される。Waylandセッション上のXWayland起動はX11方式として別記。 / Observe the selected VRM in each backend; record XWayland separately. | 両方HOLD / Both held |
| Windows 日本語ファイル / Japanese paths | 別の日本語フォルダに同名でSHA-256が異なる合成VRMを置き、後者を選択・保存・再起動。復元されたファイルのSHAが後者と一致する。 / Reopen and compare the selected file's SHA-256, not the basename. | Mac上で保存・再読込のバイト一致を合成データで確認。Windows実機HOLD / Local fixture only |
| Windows 初回画面 / First display | コミット・実行ファイルと素材のSHA-256、CPU、GPU、ドライバ版をローカル控えに記録。標準版を初期設定から起動し、仮表示でない合成VRMを数秒観測。 / Keep exact hashes, CPU/GPU and driver version local; observe model pixels for several seconds. | HOLD |
| Linux ARM64 標準版 / ARM64 Linux default | GPUや音声を起動せず、ARM64実機で標準版をビルドし、AArch64向け実行ファイルがリンクされたことを記録。型検査ログやx86_64実績で補わない。 / Record a native AArch64 link, not x86_64 or check-only evidence. | HOLD |
| Intel Mac / Rosetta | Intel実機のx86_64版と、Apple Siliconでのx86_64変換起動を別々の記録にする。 / Native Intel and translated x86_64 on Apple Silicon are separate records. | Intel実機HOLD |

`tools/native_platform_boundary.py` は、独立した候補のSHA-256と、固定欄の
OS・ホスト/バイナリのCPU・実行方式・セッション・観測種別の整合だけを検査する。
`labels_match` は自己申告欄の整合で、実機による再観測ではない。
GPU・ドライバの控え、パス、端末固有情報はこのJSONに転記しない。

## 録画・ヘッドレス・起動条件 / Recording, headless, and startup (V-0755–0759)

- 合成AVIのデコードが通っても、確認したのは合成フレームだけ。カメラ取得、OBSへの
  受信、配信の成否はそれぞれ未確認。 / A decoded synthetic AVI does not verify capture,
  receiver video, or streaming.
- `aivtuber --platform-diagnostics-json` は画面・実機プローブ・ユーザー設定を開かず、
  コンパイル対象と任意カメラ補助の区分をJSONで返す。アクセラレーションは
  `not_probed`、対象を識別しない場合は `unknown_target`。高速動作を保証しない。
  Linux実機ではGUIセッションのない状態で同じ候補を実行し、終了コードとJSONを控える。
  / This early CLI path reports compile-time labels, not CPU/GPU performance. Native Linux
  headless execution remains unverified.
- macOSバンドル雛形の `LSMinimumSystemVersion` は13.0と宣言されているが、実際の最小
  対応OSではない。署名済みの現候補と実行ファイルSHA-256を固定し、候補を変更せず対象OSの
  ビルド番号ごとに通常起動して、選んだ合成VRMの表示まで確認する。リンク時の対象OSや
  依存条件が異なる場合は個別に記録する。 / The plist declares 13.0; the earliest tested
  native OS remains unknown. A signed candidate and actual first render are required.
- 標準構成ではMacの任意カメラ補助は要求しない。macOSでカメラを明示有効にして
  使う場合だけ別確認する。 / The default build does not require the optional macOS camera helper.

## 標準構成と依存 / Default build and dependencies (V-0760–0764)

<!-- cargo-default-features: [] -->

標準構成はアプリ独自の追加Cargo featureなし。Candle・macOSカメラ・Syphonは
明示選択です。カメラとSyphonはmacOS専用で、Windowsでフラグを指定しても
動作や配信対応を意味しません。 / The app enables no optional Cargo features by default.
Candle, macOS camera and Syphon are opt-in; the latter two are macOS-only.

`python3 -B tools/build_preflight_hints.py --target linux --linux-audio alsa_pc_missing`
は、Debian/Ubuntu向けに不足が申告されたALSA開発ファイルを `libasound2-dev` と案内。
pkg-config自体の不足であれば `pkg-config`。システムを自動調査・追加しません。
`--rust-version` に使用予定の版を渡すと、開発CIに固定したRustとの一致だけを
依存の解決前に確認できます。CI固定版は最低対応版（MSRV）とは別で、
現時点でMSRVは未検収です。 / Compare a declared toolchain against the CI pin,
not a claimed minimum. The audio hints act on declared Debian/Ubuntu build conditions only.

サイズ比較のために、同一コミット・ロック・ホスト・ターゲット・ツールチェーン・
プロファイルでfeatureだけを変更した二つのビルドと、対応する署名前実行ファイルを用意。
`package_input_manifest.py compare-feature-size` はファイルのSHA-256を照合して
サイズ差を返します。標準CIの差は別の実行証跡に記録し、実行していなければ未確認。
