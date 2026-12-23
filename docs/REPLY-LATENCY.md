# 会話の待ち時間 / Reply latency

操作・ボタンは増やさない。既存のローカル診断イベントに `latency / reply_latency` を記録する。イベントは、受理した通常の会話入力ごとに最大1件、台本・生成済みの共演台詞は再生キューに入ってから最初の1台詞について最大1件。未記録・途中で終了は成功扱いしない。

| 項目 | 基準 |
|---|---|
| `source` | `chat_submit` は文章送信。マイク文字起こしの終了後、手動送信はここから。 `dialogue_queue` は再生キュー開始なので、ロールプレイ生成の所要時間は含まない。 |
| `stt_start_to_completion_observed_ms` / `stt_completion_observed_to_submit_ms` | 未編集の文字起こし下書きをそのまま送信した場合に限り、認識タスク開始→結果観測（マイク経路では録音を含む）と結果観測→手動送信を分けて同じターンに記録する。下書き編集・プロフィール切替・再送では関連づけない。旧ログや対象外の時刻は不明。 |
| `llm_start_to_reply_ready_ms` | LLM要求の開始から検査済みの全文をアプリが受理するまで。最初のトークンではない。 |
| `tts_start_to_output_observed_ms` | TTSの開始から、出力コールバックの進行をアプリが最初に観測するまで。合成・出力待ち・アプリのポーリングを含む。 |
| `start_to_output_observed_ms` | 入力起点から上記の出力観測まで。**耳で聞こえた時刻ではない**。BluetoothやOBSなど下流の遅れは別途測る。 |
| `outcome` | 出力観測あり・なし、ミュート、取消、LLM/TTS失敗などを区別する。通らなかった区間は `null` とし、0msにしない。 |

ターン番号はプロセス内の連番。ログ既存のプロセス情報と合わせる。このイベントに本文・音声・モデルパス・APIキーは含めない。実用性の比較には、台本でTTSだけを先に測り、次に同じ機材・短い質問でチャットを測る。耳まで2秒以内という目安の検証は別途必要。

The existing local event log records one timing summary per accepted chat submission, and one for the first line of a dialogue queue. It records application-observed audio output, not audible sound or the first model token. For an unedited transcription draft, it separately records the observed transcription task and the wait until manual submission; the microphone task includes recording time. Missing phases are null rather than zero; the opt-in local experiment below can observe the first decoded text fragment but not a model-internal token timestamp. The event contains no conversation text, recordings, paths, or keys.

## 匿名CSVのローカル書き出し

インストール済みアプリの実行ファイルに以下を渡すと、GUI・音声・外部接続を起動せずに既存のローカル診断JSONLから新規ファイルへ書き出せます。

    aivtuber --export-reply-latency-csv INPUT.jsonl OUTPUT.csv --columns timings,outcome,method,warmth --warmth cold

列グループはカンマ区切りで必要なものだけ選択します。本文・モデル名・端末内の場所・プロセス番号・ターン番号・絶対時刻は書き出しません。旧形式で欄がない場合や区分を指定しない場合は `unknown`（不明）です。`cold` と `warm` は確認済みの実験区分を、分類済みの入力ログに対して手動指定するものです。アプリがロード状況を推測するわけではありません。新形式の計測がない旧ログはヘッダーのみになり、別イベントから遅延を推定しません。

## Ollama逐次応答の観測（実験・既定オフ）

AI_VTUBER_EXPERIMENTAL_OLLAMA_STREAM=1 を明示した起動で、数値ループバックのHTTP（例： http://127.0.0.1:11434 ）に向けた通常会話の初回要求だけを対象とします。他方式・再生成要求は従来のままです。先頭の実テキスト断片と平文の確定文候補の**受信観測時刻**を追加します。生成中の思考文・空白・プロトコル行は先頭テキストに数えません。未対応回の欄は不明です。候補は**まだ読み上げません**。全文と既存の品質・言語検査を通過した応答のみを、これまでどおり音声へ渡します。

Ollamaのロード時間はサーバーが申告した ns のみです。CSV の既存比較列に `--columns comparison,provider_load_status` を指定すると、申告の状態（valid / absent / invalid / unknown）も出力します。未申告・不正値を0とせず、実測ロード時間や常駐状態の推定とは区別します。既定CSV列は変更しません。
