# 共演ステージ / Cast stage

[日本語](#日本語) · [English](#english)

## 日本語

1. **音声設定 → 共演アバター**で、利用許諾のあるVRM 1.0を追加します。複数選択可。出演者ごとに名前と声を設定できます。名前は任意で、未入力なら番号だけ表示します。
2. **会話台本・複数話者**に `1:`、`2:`、`3:` などを行頭に付けて書くと、書いた順に読み上げます。旧形式の `A:`、`B:`、`C1:` も使用できます。1回の上限は16発話です。
3. **ロールプレイ · 共演**で「自分も参加」または「AI同士」を選びます。選択したローカルモデルが必要です。まず「生成だけ」で確認できます。「生成して読み上げ」はmacOS向けです。LoRAや有料APIは必須ではありません。
4. 共演アバターの**ステージ視点**で「手動」「全員」「選んだ人」「話者を追う」を選びます。話者を追うと、音声再生中に発話者へ寄り、会話終了後は全員に戻ります。カメラは仮想の舞台視点で、Webカメラは不要です。Syphon出力を使う場合、OBSも同じ視点になります。

5. **共演プリセット**で「雑談」「3人ロールプレイ」などの名前を入力し、**新規保存**を押します。保存済みの名前を選び **切り替え** を押すと、VRM・出演者名・声・ピッチ・カメラが戻ります。今の設定で更新するときは **選択中を上書き** を選びます。最後に保存・適用したプリセットが次回の通常起動で開きます。VRMはコピーしません。移動したVRMは選び直してください。台本・会話履歴・APIキーは含まれず、エンジン共通の声・接続設定は通常の設定で保存します。

VRM・AIモデル・音声などの用意は [HELP.md](../HELP.md#日本語) を参照してください。

## English

1. Under **Audio → Cast avatars**, add one or more VRM 1.0 files you have permission to use. Each actor can have their own voice and optional display name. Blank names appear as numbers.
2. Under **Dialogue script**, prefix lines with `1:`, `2:`, `3:`, and so on. Lines play in script order. The legacy prefixes `A:`, `B:`, and `C1:` are still accepted. Each run can contain up to 16 lines.
3. Under **Roleplay · Cast**, choose **Join as yourself** or **AI-only**. Use a configured local model and try **Generate text** first. **Generate and speak** is for macOS. A LoRA adapter or paid API is not required.
4. Choose **Manual**, **Wide**, **Selected actor**, or **Follow speaker** under **Stage camera**. Follow speaker moves in during playback and returns to a wide shot when the exchange ends. These virtual views do not use your webcam. With Syphon output, OBS shares the camera framing.

5. Under **Cast presets**, enter a name such as *Just chatting* or *Three-person roleplay* and choose **Save new**. Select a saved name and choose **Apply preset** to restore its VRMs, display names, voices, pitch offsets, and camera. Use **Update selected** to replace a saved preset with the current setup. The last saved or applied preset returns on the next normal launch. VRMs stay where they are; select them again if they move. Scripts, chat history, and API keys are excluded. Save shared engine voices and connection settings separately in the regular settings.

See [HELP.md](../HELP.md#english) for assets and tools you need to bring.

### 読み方を役別に指定 / Per-role pronunciation

会話台本の1番・B役、または選んだ共演アバターの「読み方（任意）」に
`VRM=ブイアールエム` のように1行ずつ入力します（最大12件）。1番・B役は
「話者設定を保存」、共演者は共演セットの保存・上書きで保持します。
行を消して保存し直すと解除できます。共演者をB役に割り当てたときは共演者の設定を使います。
置換するのは会話台本・ロールプレイのローカル音声に渡す文字だけで、台本・画面・OBS字幕の表記は変わりません。

Enter literal `term=kana` rules in the lead/B role settings or the selected cast avatar's
voice settings. Save the speaker setup or cast preset respectively. Deleting a rule and saving
removes it. The local dialogue and roleplay voice use the reading; scripts and OBS captions do not change.

### 一時ミュート / Temporary actor mute

「共演アバター」で役を選び「この人を一時ミュート」をオンにすると、次の会話台本・
ロールプレイではその人の音声もライブ字幕も出さず、残りの役を元の順に再生します。
履歴の文章は残り、通常チャット・BGM・システム音量には影響しません。主役と共演者を
割り当てていないB役は主役欄で設定します。設定は保存されず、共演セットの切替や再起動で解除されます。

Enable **Temporarily mute this actor** under Cast avatars. Upcoming dialogue and roleplay
skip that actor's audio and live captions without changing conversation history or reordering
other roles. Normal chat, BGM, and system volume are unchanged. The cast preset does not save mute.
