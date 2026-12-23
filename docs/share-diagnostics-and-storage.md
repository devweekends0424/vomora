# 診断の共有と空き容量 / Sharing diagnostics and checking storage

**診断を共有する場合**は「共有用の最小要約を確認」を開き、コピー前に内容を見てください。
要約の接続方式は固定分類で、接続URL、独自名、モデル名は含みません。
コピーするのはこのテキストだけです。録音、設定ファイル、認証情報、視聴コメント、
生ログは添付しないでください。アプリは送信しません。

Use **Review shareable summary** to preview just the text the app will copy.
No raw log, comment, recording, settings file or credential should be added.

## 空き容量の確認 / Storage check

1. まず対象ボリュームの空きを確認します（例: `df -h .`）。前後の空き差と、ファイルに表示されるサイズは別です。
2. 研究データ、原稿、収録素材、用途不明のデータは残します。名前が `target` でも削除候補とは限りません。
3. 選んだパスがツール自身のビルド用一時領域か不明なら、`tools/scratch_inventory.py --triage build_scratch PATH` で所有を確認できます。再構築可能な領域としての調査候補を示すだけで、回収量の見積もりや削除は行いません。

Verify free space on the intended volume. Preserve unique research/creative
data and anything unclassified. Only verified tool-owned build scratch is a
candidate for a separate review; no cleanup is authorized by triage.
