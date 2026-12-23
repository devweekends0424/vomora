# ローカル .app の版ズレ確認 / Local app provenance check

検収したい完全コミットIDは、アプリや同梱JSONではなく作業指示や別の検収記録から取得する。
作成側は例として `python3 tools/build_receipt.py --mode build --release --embed-commit` を使い、
出力を `BUILD.json` に保存する。自前のビルド手順を使う場合も、成功時にだけ完全
コミット・出力SHA・実行時に指定したbuild IDを記録する。ビルドの前後にHEAD一致と
cleanを実際に確認した場合だけ `source_tree: "clean"` を記録する。この控えはビルド担当の
記録であり、外部署名付きのソース証明ではない。確認していない過去の控えには後付けしない。

署名前に `tools/capture_package_mock.py` と `tools/package_input_manifest.py prepare` で
同梱用の `Contents/Resources/build-inputs.json` を作成する。署名を終えてから、既に検証できる
候補の `--build-info-json` 出力を `signed-build-info.json` に保存する。署名後の
`Contents` 相対パス付きSHA-256一覧（`<hash><空白2つ><相対パス>`）を
`signed-bundle.sha256` に作り、Info.plist、実行ファイル、build-inputs.jsonを含める。
以後はコード署名を施し直した候補や差し替え済み候補へこれらの記録を流用しない。

署名完了時に、上記記録と実行ファイルのダイジェストを控える。以下のテンプレートの
山括弧は実測値で置換する。確定した `FINAL.json` のダイジェストは、後で比較したい候補から
取り直すのではなく、信頼できる別の保管先に確定値として残す。

```json
{
  "schema": 1,
  "phase": "post_signing",
  "source_commit": "<FULL_COMMIT>",
  "signed_executable_sha256": "<AFTER_SIGNING_SHA256>",
  "bundle_manifest_sha256": "<SIGNED_BUNDLE_SHA256_FILE_DIGEST>",
  "build_receipt_sha256": "<BUILD_JSON_DIGEST>",
  "build_info_sha256": "<SIGNED_BUILD_INFO_JSON_DIGEST>"
}
```

```sh
python3 tools/verify_app_provenance.py '/path/to/vomora QA.app' \
  --expected-commit "$FULL_COMMIT" \
  --final-receipt FINAL.json --expected-final-receipt-sha256 "$TRUSTED_FINAL_SHA256" \
  --signed-manifest signed-bundle.sha256 --build-receipt BUILD.json \
  --build-info signed-build-info.json
```

この照合はアプリ、Git、モデル、OSのデバイスを起動しない。署名前の実行ファイルSHAと、
署名後の実ファイルのSHAは別段階である。古い候補、混じった記録、cleanの未確認、欠けた
情報を正常扱いしない。署名後に一覧へ含めたファイルのみ検査し、署名の真正性、公証、
見えていないファイル、GUI・可聴性・カメラ・配信、機能の実機検収は合格扱いしない。
必要な署名検査は別途行う。完了時も `acceptance: "not_evaluated"` と記録する。

## 表示名と許可文言 / Display name and usage strings

バンドル雛形の表示名は `vomora`。実行名 `aivtuber` と既存のバンドルID
`org.example.aivtuberpreview` は変えない。設定の保存先も既存の内部名を使う。
これはソースの照合で、署名候補のFinder表示やOSが既存の権限を引き継ぐことの検証ではない。

パッケージング時は `assets/macos/en.lproj/InfoPlist.strings` と
`assets/macos/ja.lproj/InfoPlist.strings` を、対応する
`Contents/Resources/*.lproj/InfoPlist.strings` へ収録する。英日ともマイクは
ローカル文字起こしのための録音、カメラは明示開始時のアバター用追跡で画像の保存・送信なし。
リソース収録と文言はビルド後に候補へ照合し、許可ダイアログは別の実機確認とする。

### 標準版・開発版の取り違えを防ぐ / Checking the intended variant

見た目が同じ `vomora` でも、別の検収記録で固定したIDを
`verify_app_provenance.py --expected-bundle-id <expected-id>` として指定する。
対象の実行ファイルやplistから期待値を逆算しない。開発版のIDは手元の証跡から選ぶ。
オプションを省いた照合は「版の区分未確認」で、権限継承も証明しない。
macOSで権限を確認する前に、どの候補を操作しているか、表示名・候補のパス・IDを
照合する。同名の標準版・開発版の権限を一緒に変えない。
