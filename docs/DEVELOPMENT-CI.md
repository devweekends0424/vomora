# 開発版のCI

Ubuntu・macOS・Windowsの標準構成を同じ Cargo.lock でコンパイル確認する。
macOSは全機能構成も確認する。各OSでアプリを起動せず、字幕、緊急停止、
設定、録画コンテナ等の単体テストを実行する。Linux・macOSでは配布ツールの
Python単体テストも走る。

- GitHub Actions の **Development CI → Run workflow** で手動実行。
- push・PRでのホスト実行は既定でオフ。料金枠を確認した上で、リポジトリ変数
  VOMORA_HOSTED_CI を true にすると有効になる。外部フォークは対象外。
- Macで再現するなら cargo check --locked --all-targets と python3 tools/ci_smoke.py。
  全機能のコンパイル確認は --all-features を付ける。CIでは Rust 1.100.1 を使う。
- GUI、マイク、実音、Bluetooth、カメラ、OBSの実機受入は別。公開・アプリ差し替えは自動化しない。

## 公開前のローカル判定

公開候補を確定する前に、cleanなGit作業ツリーと対象の完全commit IDを指定して
`tools/local_release_gate.py` を実行する。所有者限定で、リポジトリの外にある
スクラッチディレクトリを使う。Macでは容量に余裕がある外付けSSDを選ぶ。

```sh
python3 -B tools/local_release_gate.py --mode preflight \
  --repository . --commit "$FULL_COMMIT" --scratch "$PRIVATE_SCRATCH"
```

プライバシー検査は対象commitのGit blobを読む。Python回帰試験は同じcommitの
固定ツール一式を隔離先へ取り出して実行する。検出内容・テストの生ログ・ローカル
パスは集約結果には出さない。privacy HOLDでもテストは継続し、失敗を区別する。
`PREFLIGHT_PASS` はソース段階だけの合格で、候補のビルド照合を省略できない。

```sh
python3 -B tools/local_release_gate.py --mode candidate \
  --repository . --commit "$FULL_COMMIT" --scratch "$PRIVATE_SCRATCH" \
  --app "$QA_APP" --evidence-dir "$PRIVATE_EVIDENCE" \
  --expected-final-receipt-sha256 "$TRUSTED_FINAL_SHA256" \
  --expected-bundle-id "$EXPECTED_VARIANT"
```

証跡ディレクトリには BUNDLE-PROVENANCE.md の `FINAL.json`、
`signed-bundle.sha256`、`BUILD.json`、`signed-build-info.json` を置く。
期待値は候補から作り直さず独立の記録を使う。古いcommit、欠けた証跡、候補
実ファイルの差し替え、プライバシー検出、回帰試験失敗は非ゼロのHOLD。
作業ツリーを検査中に切り替えてもHOLDになる。ソース置換の例外はこのゲートに
渡せないので、修正後の正本commitと同一の候補を検査する。

Private release preflight は既存の hosted CI オプトイン設定を共有し、対象の
push・PRでソース段階を判定する。CIには手元の候補や秘密を渡さない。
候補段階も静的な同一性までで、Rustのビルド、署名の真正性、実機受入、
最終配布アーカイブ検査、公開承認の代わりにはならない。公開手順ではHOLDで
停止する。これはGitHubのbranch protectionや公開設定を変更しないため、
ゲートを経由しない手作業の公開まで強制停止するものではない。
