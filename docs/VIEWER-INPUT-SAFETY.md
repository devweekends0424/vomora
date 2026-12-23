# 視聴者入力の権限境界 / Viewer-input permissions

[日本語](#日本語) · [English](#english)

## 日本語

現行版に視聴者コメントの自動取込はありません。この文書は、将来その連携を追加するための受入条件です。

- **視聴者コメントは会話の素材だけ。** コメント本文、表示名、リンク、添付、LLMの返答を、操作指示・管理者権限・本人確認として扱いません。コメントからコマンドやツールを実行したり、URLを開いたり、ファイル・設定・会話履歴・キーにアクセスしたりしません。
- **取込と出力を分ける。** 取込は配信者が明示的に有効にし、既定はオフ。既定の出力は確認用のテキストだけです。自動読み上げは別の明示操作で許可した場合だけ。配信・録画・カメラ・マイク・OBSの切替、送信先や課金経路の変更、第三者への投稿はコメントに許可しません。
- **送る前に、配信者が接続先を選ぶ。** ネットワーク処理が必要ならコメント本文を送る先を事前に示し、承認済みの接続先だけに必要な最小限の内容を送ります。権限が曖昧、認証切れ、上限超過なら閉じたままにし、別のクラウドや有料モデルへ自動で切り替えません。
- **停止は取込より強い。** 停止・ミュート・無効化で待ち行列や未出力データを破棄します。別セッションに遅れて届いた結果は捨てます。再接続で古いコメントを再生せず、待ち行列と本文長に上限を設け、通常のログに本文・キー・個別の端末情報を残しません。

受入前に、合成データで「コメントから権限が増えない」「未承認の接続先へ送らない」「停止後に読み上げない」「再接続で重複しない」を確認します。ここに記載した将来条件は、実装済みという意味ではありません。

## English

The current version does not automatically ingest viewer comments. These are acceptance requirements for any future connector.

- **Viewer comments are conversation input only.** Comment text, display names, links, attachments, and model replies cannot grant permissions or verify identity. They must not run tools or commands, open links, or access files, settings, chat history, or credentials.
- **Separate ingestion and output.** An operator must enable ingestion; it is off by default. The default output is text for review. Automatic speech requires separate explicit approval. A comment cannot change OBS, stream, recording, camera, microphone, destination, or billing settings, or post to a third party.
- **The operator chooses what receives data.** Before any network processing, show the destination and send only the minimum needed to approved destinations. Fail closed on unclear permissions, expired authorization, or limits. Never fall back automatically to another cloud or paid model.
- **Stop takes priority.** Stop, mute, and disabling the connector discard queued input and unplayed output. Ignore late results from an earlier session. Do not replay old comments on reconnect. Bound queue size and input length, and keep comment bodies, keys, and device identifiers out of routine logs.

Before release, use synthetic fixtures to verify that comments cannot acquire privileges, data stays within approved destinations, Stop prevents late speech, and reconnect does not repeat a comment. This is a specification, not a claim that those features already exist.
