# 音声の検収 / Audio acceptance

## VM-024: 読み上げのピッチ差 / TTS pitch offset

macOSの端末に日本語のKyokoが入っている状態で、リポジトリのルートから
`python3 tools/check_macos_pitch_no_playback.py` を実行します。固定の短い日本語1行を
`say -o` でWAVに変換して比較するだけで、**音は出ず、マイク・出力機器を開きません**。
アプリのmacOS読み上げ経路と同じ `pbas`、180語/分、24 kHzを使います。ピッチの範囲は
既定46に対する−6／0／+6。基音の中央値が低→中→高になり、各収録長の差が
40 msまたは中央値の3%の大きい方を超えない場合に成功します。生のWAVは保存しません。
声が未導入・測定不能なら終了コード2で、合格とは扱いません。

The check synthesizes one fixed Japanese line to temporary WAVs, with no sound or device access.
It establishes pitch direction and duration for Kyoko, not every TTS provider or actual output routing.
The dialogue route unit test separately checks that pitch offsets preserve the saved output selection.

## VM-033: ボイスチェンジャーの無音予備試験 / Offline voice effects fixture

`python3 tools/check_voice_effects_fixture.py` はテスト用の純音・倍音を含むPCMを作り、
アプリの実際の `--voice-effects-wav` ハンドラの処理関数を3種のプリセットで実行します。
比較項目は処理の経過時間（WAVの読み書きも含む）、長さ、クリップ数、基本周波数の方向と
単一トーンから外れた残差エネルギー。ファイルは一時領域だけに作り、終了時に削除します。
残差はピッチ変換で出る側波帯も含み、声の自然さの評価ではありません。マイクやOBSは開かず、
ライブ時の遅延や音質を確認したものでもありません。

## VM-032: 定型テスト音声の再利用 / Reuse of the built-in voice test

音声設定の「音声をテスト」を手動で押したときだけ、macOS標準エンジンによる固定の一文を
同じ声・速度・ピッチ・サンプルレートで再利用できます。メモリ内は最大4件・合計2 MiB、
再利用できるのは合成後10分以内で、古い項目から整理します。専用のファイルは保存しません。
通常の返答・会話台本・他社TTSの音声は対象外です。再利用でも現在の出力先を取り直し、
同じキャンセル条件を使います。準備だけで勝手に発話することはありません。

## VM-023: 役どうしの音量差 / Balance dialogue voices

音声設定の共演者または台本の声にある「役の音量」を20〜100%にして、大きい役を下げます。
既定値の100%は変更前と同じです。読み上げ速度・ピッチ・出力機器の設定は変えず、通常チャット・BGM・
機器側の音量には影響しません。無音で飛ばしたい場合は役の一時ミュートを使います。
合成済みWAVの再生時に調整するため、元の音声が合成段階で既に音割れしていた場合、
波形は修復されません。音声を合成してから聞こえるまでの実機確認は別途必要です。

## 許可後の実機検収 / Hardware acceptance (still pending)

以下は**手順のみ**です。対象機器と実音・収録の許可を得た別の実機検収で実施します。
無音の合成チェック、OSの一覧、アプリ内コールバックだけで合格にはしません。

### VM-018: 停止から耳で聞こえなくなるまで / Actual stop-to-silence

1. 指定した内蔵・有線・Bluetooth出力を一つずつ手動で選び、同じ長めの合成音声を流します。
2. 再生が安定してからアプリの停止を押し、押した時刻、アプリが処理終了を観測した時刻、
   その出力で実際に連続音が途切れた時刻を別欄に記録します。実音の計時は事前許可した計測系
   または立ち会い者を使い、分解能が低い聞き取りは観測範囲として残します。
3. 機器ごとに同条件で少なくとも5回繰り返し、範囲・中央値・測定誤差、停止後の聞こえる再開、
   待機していた台詞の漏れの有無を記録します。アプリの完了時刻を無音到達時刻で代用しません。
   生音のファイルは保存せず、時刻差・観測結果だけを残します。

### VM-021: Bluetooth切替と復帰 / Bluetooth change and recovery

1. 「自動（固定しない）」で、利用者がmacOSの出力を一つずつ手動で切り替えます。
   切替の前後に同じ一文を各1回だけ明示的に鳴らし、アプリの表示と実際に聞こえた機器を照合します。
2. Bluetoothを切断した状態で新しい発話を試します。利用可能な新しいシステム既定を優先し、既定が無効な場合は内蔵スピーカーを優先して、利用可能な別のスピーカーを選ぶことを確認します。
   残量0%の機器は使わず、残量を報告しない機器を0%扱いしないことも別々に確認します。
3. 機器固定では、固定先がない間に別の機器へ出ないことと、再接続後の新しい発話が固定先に出ることを確認します。
4. 発話途中の切断では、ほかの機器から同じ台詞が聞こえたり、自動再生されたりしないことを確認します。自動選択の再判定は次の新しい発話だけです。
   OSの既定出力設定、BGM、マイクはアプリの発話ルーティングから変更しません。実機状態とアプリの表示は別々に記録します。

In Automatic mode, confirm that a usable system default wins. If the default is unusable, confirm the app chooses another available speaker, preferring built-in output. Test disconnected Bluetooth and a reported 0% separately from unknown battery level. In fixed mode, confirm unavailable pinned devices never fall back. Disconnect after speech starts and confirm no mid-utterance switch or replay; only a new utterance can select a different route. Do not change the OS audio settings, BGM, or microphone from the app.

### AIV-010: 緊急停止の追加検収 / Emergency stop boundary

上の VM-018 に加え、別途許可された実機テストで停止ボタンと緊急停止キーを区別します。
テスト用の固定音声だけを使い、TTSのみ・BGMのみ・両方・回答待ちの各ケースを記録します。
出力ごとに「要求受理」「アプリで終了を観測」「実際に聞こえなくなった」を混ぜず、
停止後に待機中の発話が新しく始まらないことも確認します。OBS経路は許可済みの既存プレビューが
ある場合だけ別枠で扱い、配信・録画・設定変更はしません。起動確認、時計、口パクだけでは合格にしません。

Use fixed test audio and record button and hotkey cases separately (TTS, BGM, both, and a pending reply).
Distinguish request accepted, worker ended, and sound stopped. Check that queued speech never restarts.
Use only an authorized existing OBS preview, separately from speaker tests. Do not stream, record, or change its settings.

### AIV-018: 合成中に変わった既定の出力 / Default output changed during synthesis

TTS処理の開始時に、固定先または自動モードの利用可能な出力を機器IDに解決し、同じ発話の再生にもそのIDを
使います。合成の途中で変えた既定値が現在の発話へ自動適用される設計ではありません。
許可後の検収では、準備中に利用者がOSの既定を切り替え、元の発話がどこから聞こえたか、
次に明示的に送った一文が新しい既定先へ出るかを、機器IDの表示とは別に記録します。
固定先または発話開始時の機器が消えた場合、勝手に別の機器へ出たり再生し直したりしないことも確認します。
端末UIの設定を書き換えず、確実に合成中だったと分からない試行は採用しません。

The worker resolves the output device at the start of each speech task and carries that device ID into playback.
After authorization, change the OS default while synthesis is demonstrably pending, then record where the current
and next explicitly requested utterances are heard. Check separate disconnect cases for unwanted fallback or replay.
No hardware verification has been performed for this behavior.

### VM-027: マイク・ヘッドセット入力 / Microphone and headset

1. まず固定の人工無音サンプルと、冒頭・末尾が既知の音声ファイルをローカルで区別します。
   ファイル検査の結果はマイク許可・入力機器選択・ライブ録音が動いた証明にはしません。
2. 許可済みの入力機器で、利用者が通常の録音ボタンを1回押して明示的に約10秒だけ測ります。
   固定のテスト文の冒頭・末尾が認識されたか、無音時と発話時の区別がつくかを、それぞれ記録します。
3. 常時録音・外部STT・配信送信を使いません。生音・認識結果の本文は保存せず、
   既存経路が一時ファイルを作る場合は通常終了・取消後の削除を確認し、記録は判定だけにします。

### 旧監査 GUI-051 / GUI-054 / GUI-055 / GUI-056 / GUI-058

保存した入力の「一覧にあり」は権限・信号・接続中の証明ではない。許可後のみ、
macOSで権限が拒否された場合と、許可を戻して既存の録音ボタンから明示的に再試行
した場合を同じビルドで確認する。次にデジタル無音と、入力信号はあるが文字が得られ
ない場合の案内を別々に観測する。認識中にIMEで下書きを変更して中止し、既存の
下書きを保持し、遅れて届く結果が字幕や送信に使われないことも確認する。最後に
同じ選択・ビルドで、明示録音→編集→明示送信→応答→端末からの音を2往復確認する。
一覧取得・実機の音・OBSメーターは別々に記録する。現時点では実機未検収。
