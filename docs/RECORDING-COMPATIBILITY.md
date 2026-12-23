# ローカル無音録画と編集 / Local silent recording and editing

## AVIを調べる / Check an AVI

`python3 tools/avi_structure_check.py ./avatar.avi`

編集元にする前に、構造とフレーム索引を読み取り専用で確認します。終了コード:
0 = 構造が一致、2 = 未確定または途中で切れた、3 = 構造不一致、4 = 読み込み不能。
0でも画素の完全デコードや第三者プレイヤーの対応までは保証しません。
This checks Vomora's single-track profile, not arbitrary AVI codecs or containers.

## PNG画像列で編集する / Import a PNG sequence

ImageMagickが既にある場合だけ、絶対パスを指定して実行します。必要なのはローカルの
入力AVIと、まだ存在しない出力フォルダです。元AVIには書き込みません。

`python3 tools/avi_editor_sequence.py ./avatar.avi ./avatar-edit --magick "$(command -v magick)"`

`manifest.json` の `fps` と同じ値で `frame-00001.png` から画像列として読み込みます。
`duration_seconds` は正確な有理数で、例の5枚/29 FPSなら `5/29` 秒です。
画像列の既定FPS（よくある24/30）は使わないでください。音声はありません。
`manifest.json` がなければ未完了、残った画像は使用せず別の新規フォルダで再実行します。
入力はこのアプリで生成した無音MJPEG AVIに限ります。デコード後上限は概算512 MiB。
フォルダは上書きしません。この手順はMP4/AV1への変換や外部エディタの読込を保証しません。

## 対応状況 / Compatibility matrix

| 検査範囲 | macOS arm64 | Linux | Windows |
| --- | --- | --- | --- |
| MJPEG AVI構造・索引・時刻（CPU） | 合成素材で確認 | 未確認 | 未確認 |
| 診断CLI（構造のみ・Python標準ライブラリ） | 合成素材で確認 | 未確認 | 未確認 |
| PNG画像列（既設ImageMagick） | 合成素材で確認 | 未確認 | 未確認 |
| ライブGPU録画・マイク・OBS/Syphon | 今回は未確認 | 未確認 | 未確認 |
| AVIの外部アプリ読込・複数プレイヤー | 未確認 | 未確認 | 未確認 |
| 純Rust AV1の既定化/配布コンテナ | 未採用・未確認 | 未確認 | 未確認 |

CPUの検査と再生・配信の互換性は別です。以前の合成試験については
[OBS-CODEC-ACCEPTANCE.md](OBS-CODEC-ACCEPTANCE.md) を参照してください。

## 純Rust AV1の候補条件 / AV1 go/no-go

暫定の機能採用ゲート。現在のMJPEG品質85を参照として、同じ解像度・FPS、同じ
フレーム列の各30秒を使い、細線/透過縁、顔・口パク、大きい動き、暗部の4素材を
3回ずつ比較します。いずれかが未計測なら採用判断は保留です。

- **画質:** 元のRGBに対してMJPEGより平均Y-SSIMが0.01を超えて劣化しない。細い輪郭の
  20点でデコード後の基準色との各チャンネル差が16以下。色差許容は全素材共通とする。
- **容量:** 各素材3回の中央値が、メタデータ込みでMJPEGの70%以下。
- **CPU・待ち時間:** 1論理CPUを100%とした平均CPU使用率が同じ素材のMJPEGより20ポイント
  以上増えず、エンコード時間p95が100ms以下（5FPSの1枠200msの半分）。
- **フレーム欠落:** 並行出力ありで30秒・150枠あたり欠落1枠以下、かつMJPEGから増えない。
  受信FPSで代用せず、録画で実際に取得できた枠を数える。
- **互換:** 出力候補コンテナで独立した2つのデコーダ/プレイヤーで時刻・順序・無音を確認。
  各配布対象OSの結果を別に残す。

現時点の合成結果だけでは採否を判定しません。依存追加・既定変更・実機ベンチは行っていません。
