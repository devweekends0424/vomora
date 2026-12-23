# 初回・OBS・キーボードの検収 / Operator first-run acceptance

旧 GUI-095〜097 は導線の比較観点です。他製品との同等性や実機合格を意味しません。
操作を説明せずに現候補で通した記録がなければ「未検収」とします。

## GUI-095: 最初は3ステップ / First three steps

1. **基本 → アバター → VRMを選ぶ**。利用許諾のあるVRM 1.0を指定し、モデルが見えるまで待つ。仮プレビュー表示だけではモデル読込の成功としない。
2. **詳細設定 → ローカルAI**。起動済みのローカルサーバーとモデル名を選び、会話欄で短文を一度送る。モデル一覧の成功と回答の成功は別。
3. **音声テストへ**。ローカルの音声方式、ミュート状態、選択した出力先を確認。許可がある場合だけ **音声をテスト** を1回押して、実際に聞こえたかを記録する。合成完了やメーターだけで判断しない。

ローカルの手順に外部APIキー、OBS、マイクは不要です。配信や録音は開始しません。申告がなければ聴取の欄は未検収です。

## GUI-096: OBSは非公開プレビューで / Private OBS preview only

**配信出力・OBS** で使う入口を確認し、[OBS検収手順](OBS-ACCEPTANCE.md)に従う。ウィンドウ取り込みでは操作欄・他の画面が入らないことを確認。Syphonでは送信ONだけでは合格にせず、OBSに新しい動くフレームが来たことを確認する。映像・音声・字幕はそれぞれ別の結果を記録。静止した前回フレーム、信号なし、聞こえた音を区別する。本番配信・録画は開始しない。

## GUI-097: キー操作を1回ずつ / Keyboard checks

- 共演プリセットを開き、Tabで選択欄へ移動。閉じた選択欄にフォーカスがある間の↑/↓は候補移動だけ。Tabで **切り替え** へ移動し、Enterで確定。未保存の舞台があれば保存先を明示した確認、破棄、戻るを区別する。
- 配信セットのショートカットを割り当てた状態で、名前欄や会話欄に入力しているときはセットが切り替わらないことを確認する。作業中に押した操作を、処理終了後に勝手に再開しないことも別に見る。
- 緊急停止は直接ボタンを探せることを確認。実音ありの停止や遅延はこのキー移動試験に含めず、[音声検収](AUDIO-ACCEPTANCE.md)に従う。

**English:** Use General → Avatar, Advanced → Local AI, then Voice test. Model listing, a text response, and clearly audible output are separate checks. Use the OBS private preview to identify fresh frames without starting a stream. Use keyboard focus to distinguish selection from application, repeat while editing text, and test physical stop-to-silence separately. Record the exact build, paths, and untested steps; do not record unrelated screens or private inputs.

### Offline documentation check

Run `python3 -B tools/check_public_doc_links.py` in a Git checkout to verify
the simple one-line local links and headings in the Japanese README,
English README, and Help. Exact casing is compared with Git's index even
on a case-insensitive filesystem. External URLs and fenced commands are
not fetched or run. This check does not validate arbitrary Markdown or
confirm live GitHub rendering.

## 表示だけで終了 / Stop after display only

1. 「基本 → アバター → VRMを選ぶ」で、許諾のあるローカルVRM 1.0を指定。
2. 仮表示ではなく、選んだアバターが実際に見えたことを確認する。ローディング表示や形式チェックだけなら「未確認」。
3. 表示だけが目的ならここで終了。音声テスト・会話送信・OBS起動はしない。カメラ許可を拒否していても、追跡をオフのまま同じ手順で確認できる。

Choose a local VRM in **General → Avatar → Choose VRM**. Stop once you see that
avatar, not just a placeholder. Do not open **Voice test**, send chat, or
start OBS for a display-only check. A denied camera permission only blocks
camera tracking. Keep tracking off and continue checking the display.

### Macの実キー / Native Mac shortcuts

CIはキー入力の実機欄を埋めません。現候補の実行ファイルSHA-256とmacOSの版を記録し、
実キーで、入力欄にフォーカスがあるときの抑止・ないときの発火を別々に確認します。
確認しなかった欄は未検収のままにします。 / Keep the native shortcut row open
until actual key presses on the exact macOS candidate have been observed.
