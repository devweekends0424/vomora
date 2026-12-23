# キャラクターカードの保存 / Character-card export

「TOML保存をプレビュー」で選択中のカードの内容を確認します。
「この内容で保存先を選ぶ」を押すまでは、ファイル選択も保存も行いません。
別のプロフィールに切り替えても、保存されるのはプレビューに表示した内容です。
反映したい変更がある場合は、保存をやめてプレビューし直してください。
同名カードを読み込むと、既存のプロフィールはそのまま残り、別名で追加されます。

Use **Preview TOML export** to review exactly what the selected card will
write. Later edits or selection changes do not alter that preview. Cancel
and reopen the preview to export any changes. Importing a card with the same
display name creates a separate profile.

When using a development checkout, keep personal exports under
`local-exports/` to keep them out of normal Git staging. This is not a
substitute for reviewing staged files and does not untrack earlier commits.
