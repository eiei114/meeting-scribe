<p align="center">
  <img src="assets/icon/icon-1024.png" width="112" alt="meeting-scribe のアイコン">
</p>

<h1 align="center">meeting-scribe</h1>

<p align="center">
  会議の音声をボタン一つで録って、その場で文字起こしし、Markdown のメモに残す Windows アプリ
</p>

![メイン画面: 左が録音の操作、真ん中が書き起こしと日本語訳、右が要約](docs/screenshot-main.png)

Zoom・Gather・Google Meet・Teams など、PC で聞いている会議の「相手の声」と、マイクから入る「自分の声」を別々に録音します。録音しながら 30 秒ごとに文字起こしをして Markdown ファイルに追記していくので、会議が終わったときにはメモができあがっています。

文字起こしは手元の GPU で動く [whisper.cpp](https://github.com/ggml-org/whisper.cpp) で行い、音声を外部のサービスに送りません。英語の発言には日本語訳を付け、ボタン一つで会議の要約も作れます（翻訳と要約は、すでに使っている Claude Code・Codex・pi のどれかに頼みます）。

## できること

- **ボタン一つで2トラック録音**: PC から流れる音（相手）とマイク（自分）を同時に録ります。会議アプリの種類は問いません（WASAPI ループバック）。
- **録音しながら文字起こし**: 30 秒ごと（変更可）に、話の切れ目の静かなところで区切って文字起こしし、メモに追記します。話者は「相手」「自分」で分かれます。
- **書きながら使えるメモ**: メモファイルは追記しかしないので、録音中に Obsidian などで開いて自由に書き込めます。アプリの中のメモ欄からも、その時刻のメモを差し込めます。
- **英語の会議に対応**: 相手と自分の言語を別々に選べます（日本語・英語・自動）。英語の発言には、原文のすぐ下に日本語訳を付けます。
- **ここまでの会話を要約**: 「要約する」を押すと、メモと書き起こしを要約して右側に表示します。エージェント（Claude Code・Codex・pi）、モデル、effort を選べます。
- **音を出しているアプリの画面を記録**: 一番音を出しているアプリ（Zoom など）のウィンドウを 1 分ごとに撮り、メモに時刻付きでリンクします。画面が変わっていなければ撮りません。
- **マイクのミュート**: ボタンでマイクを無音にできます。時刻はずれず、話したことは残りません。
- **停止してもすぐ次へ**: 停止を押すと画面はすぐ戻り、残りの文字起こしは裏で仕上げます。
- **設定は画面から**: 保存先、書き出しの間隔、要約や翻訳の既定のエージェント・モデルなどを、アプリの「設定」で選んで保存できます。

## 必要なもの

- Windows 10 / 11
- NVIDIA の GPU（推奨）。CUDA 版の whisper.cpp を使います。GPU なしでも動きますが、文字起こしが遅くなります。
- [Rust](https://www.rust-lang.org/ja/tools/install)（ビルドに使います）と、Windows SDK の `rc.exe`（アイコンの埋め込みに使います。Visual Studio の C++ ビルドツールに含まれます）
- 翻訳や要約を使う場合は、次のどれかをインストールしてログインしておく
  - [Claude Code](https://docs.claude.com/en/docs/claude-code/overview)（`claude`）
  - [Codex CLI](https://github.com/openai/codex)（`codex`）
  - pi（`pi`）
- ヘッドホン（推奨）。スピーカーだと相手の声をマイクも拾い、「自分」の行に重なって出ます。

## セットアップ

```powershell
git clone https://github.com/eiei114/meeting-scribe.git
cd meeting-scribe

# whisper.cpp とモデル（約 900MB）を %LOCALAPPDATA%\meeting-scribe\ にダウンロード
pwsh scripts/setup-whisper.ps1        # NVIDIA GPU（CUDA 12.4 版）
pwsh scripts/setup-whisper.ps1 -Cpu   # GPU なし

cargo build --release
```

`target\release\meeting-scribe.exe` を起動します。

## 使い方

画面は 3 列です。左が録音の操作、真ん中が書き起こしとメモ欄、右が要約です。

1. 左の「相手の言語」「自分の言語」を選んで「● 録音開始」を押します。メモ（`meeting-YYYY-MM-DD-HHMM.md`）がその場で作られます。
2. 30 秒ごとに、書き起こしが真ん中に流れ、メモファイルにも追記されます。英語の発言には日本語訳が付きます。
3. 気づいたことは、真ん中の下のメモ欄に書いて Enter。その時刻のメモとして残ります。
4. 右の「要約する」を押すと、ここまでの会話の要約が流れます。
5. 「■ 停止」で録音を終えます。残りの区間は裏で仕上げ、終わるとメモの末尾に録音の長さと音声ファイルへのリンクを書きます。

左下の「開く」でメモを開けます。録音していないときでも、右の「メモを選ぶ」で過去のメモを開いて要約できます（`meeting-scribe.exe <メモ.md>` で起動するか、メモを exe にドロップしても同じです）。

## できあがるメモ

```markdown
---
title: 会議メモ 2026-11-30 10:10
created: 2026-11-30T10:10:24+09:00
tags:
  - type/transcript
source: meeting-scribe
---

# 会議メモ 2026-11-30 10:10

## メモ

（ここは自分用。録音中に自由に書けます）

## 文字起こし

**[00:00:00] 相手**: Good morning everyone. Let's get started with the weekly sync.
> 訳: みなさんおはようございます。週次の定例を始めましょう。

**[00:00:05] 画面**: Zoom — Zoom ミーティング
![](file:///C:/Users/…/recordings/20261130-101024/screens/0001-000005.jpg)

**[00:00:13] 自分**: 了解です。テストの参加者は僕の方で集めます。

**[00:00:21] メモ**: ここで質問する予定

## 録音

10:10 〜 10:42（32分5秒）

- PC の音（ヘッドホン、32分5秒）: [system.wav](file:///…/system.wav)
- マイク（マイク、32分5秒）: [mic.wav](file:///…/mic.wav)
```

アプリはメモを作ったあと、**末尾への追記しかしません**。録音中にメモのどこに書き込んでも上書きされません。

## 機能の詳しい説明

### 相手と自分の言語・日本語訳

左の列の「相手の言語」（PC の音）と「自分の言語」（マイク）で、文字起こしの言語を別々に選びます。英語の相手と日本語で話す自分、のような会議に合わせられます。

- **日本語**: 既定です。日本語に固定すると、英語の発言はほとんど書き起こされないか、意味の崩れた日本語になります。
- **英語**: 英語の発言向けです。
- **自動**: 区間ごとに言語を判定します。日本語と英語が混ざるとき向けです。

録音の途中で切り替えても、次の区間から効きます。

文字起こしの見出しにある「英語の日本語訳」をオンにすると、英語の段落にだけ日本語訳を付けます（日本語の段落や「OK」のような短い英語には付けません）。訳は原文のすぐ下に並び、原文はそのまま残ります。訳は区間ごとにまとめて 1 回でエージェントに頼みます。既定は Claude Code の Haiku（effort low）で、1 区間あたり 5 秒ほどです。

### 要約

右の列で、エージェント（タブ）、モデル（メニュー）、effort（タブ）を選んで「要約する」を押します。

- **Claude Code**: 既定・Fable・Opus・Sonnet・Haiku。Opus などは、常にその系列の最新モデルを指します。
- **Codex**: Codex 自身が保存しているモデル一覧から選べます。effort はモデルごとに対応する段階だけ出ます。
- **pi**: `pi --list-models` の一覧を、プロバイダーごとのタブに分けて出します。

要約に渡すのは、メモファイルの今の中身（手で書いたメモ、メモ欄のメモ、ここまでの書き起こし）です。要約は概要・話題ごとの要点・決まったこと・ToDo・未決事項の形で出ます（指示文は設定ファイルで変えられます）。Claude Code と pi は書かれたそばから流れ、Codex は書き終えたものが一度に出ます。「■ 止める」で途中で止め、「コピー」でクリップボードに写せます。

effort を上げるほど、書き始めるまでが長くなります（短いメモでも、Sonnet の max だと 1 分半ほどかかりました。low なら 1 秒ほどです）。

### メモ欄

真ん中の下の入力欄に書いて Enter で、メモとして残ります。日本語入力（IME）に対応していて、変換を確定する Enter では送りません。録音中は書いた時点の時刻で、その区間の書き起こしと一緒に時刻順に差し込みます。録音していないときは、開いているメモの末尾に足します。

### 音源の画面

「音源の画面を撮る」がオンのあいだ、録音中は 1 分ごと（変更可）に、一番音を出しているアプリのウィンドウを撮ります。ブラウザのように子プロセスが音を出す場合も、親のウィンドウを探します。ウィンドウを前面に出さずに撮り、幅 1280px までの JPEG で録音フォルダに保存して、メモからリンクします。前回とほとんど同じ画面なら撮りません。最小化中のウィンドウは撮れません。

### 設定

![設定画面](docs/screenshot-settings.png)

左上の「設定」で、アプリの中に設定画面を開きます。「保存」を押すと、次の録音から使われます。

- メモの保存先（「フォルダを選ぶ」で選択）。Obsidian などのノートのフォルダを指定すれば、そこにメモが作られます。
- 録音データ（WAV と画面）を残すか
- 書き出しの間隔、音源の画面を撮る間隔
- 話者の名前（「相手」「自分」）
- 要約の既定（エージェント・モデル・effort）
- 日本語訳の担当（エージェント・モデル・effort）

画面にない項目（要約の指示文、空耳として捨てる語、CLI や whisper の場所など）は、「config.toml を開く」で設定ファイルを直接編集します。

## 外部に送るデータ

- **音声は外に出しません。** 文字起こしは手元の whisper.cpp で行います。
- **要約**: 「要約する」を押したときだけ、メモファイルの中身を選んだエージェントに渡します。
- **日本語訳**: 「英語の日本語訳」がオンのとき、英語と判定した段落のテキストだけを区間ごとにエージェントに渡します。
- エージェントは、あなたがログインしている Claude Code・Codex・pi をそのまま使います。アプリは API キーを持ちません。エージェントはツールや MCP を切った状態（Codex は読み取り専用のサンドボックス）で、プロジェクトの指示ファイルを読まない作業フォルダから起動します。
- 画面の画像は手元の録音フォルダに置くだけで、どこにも送りません。

## 保存されるもの

| 場所 | 中身 |
|---|---|
| 設定の「メモの保存先」（既定は `ドキュメント\meeting-scribe`） | メモ（`meeting-YYYY-MM-DD-HHMM.md`） |
| `%LOCALAPPDATA%\meeting-scribe\recordings\<開始時刻>\` | `system.wav`（PC の音）、`mic.wav`（マイク）、`screens\`（音源の画面）。1 時間で約 650MB |
| `%LOCALAPPDATA%\meeting-scribe\config.toml` | 設定 |
| `%LOCALAPPDATA%\meeting-scribe\ui-state.json` | 画面で選んだもの（言語、要約のエージェントなど） |
| `%LOCALAPPDATA%\meeting-scribe\whisper\`、`models\` | whisper.cpp とモデル |

## 設定ファイル

`%LOCALAPPDATA%\meeting-scribe\config.toml`。初回起動時に既定値で作られます。

| キー | 既定値 | 内容 |
|---|---|---|
| `output_dir` | `ドキュメント\meeting-scribe` | メモの保存先 |
| `live_interval_secs` | `30` | 録音中に書き出す間隔（秒、10 以上） |
| `screenshot_interval_secs` | `60` | 音源の画面を撮る間隔（秒）。`0` で撮らない |
| `language` | `ja` | 言語を一度も選んでいないときの既定 |
| `prompt` | 空 | whisper への初期プロンプト |
| `system_label` / `mic_label` | `相手` / `自分` | 話者の名前 |
| `keep_audio` | `true` | 終了後も WAV と画面の画像を残す。`false` で削除 |
| `drop_phrases` | 「ご視聴ありがとうございました」など | 区間まるごとこれに一致したら捨てる（whisper の定番の空耳） |
| `whisper_cli` / `model` / `vad_model` / `threads` | セットアップ先 | whisper.cpp まわり |
| `claude_cli` / `codex_cli` / `pi_cli` | 空（PATH から探す） | エージェントの CLI の場所 |
| `summary_prompt` | 概要・要点・決まったこと・ToDo・未決事項 | 要約の指示文 |
| `translate_agent` / `translate_model` / `translate_effort` | `claude` / `haiku` / `low` | 日本語訳を書くエージェント・モデル・effort |

## 仕組み

Rust 製で、GUI は Zed の [gpui](https://github.com/zed-industries/zed) の crates.io 版（`gpui-pre`）です。

| ファイル | 役割 |
|---|---|
| `src/recorder.rs` | 既定の出力デバイスをループバックで、既定のマイクを通常入力で、cpal で同時に録る。無音のあいだもループバックが止まらないよう、同じデバイスに無音を流し続ける |
| `src/pipeline.rs` | 区間ごとに静かな位置で切り、2 トラックを同時に whisper にかけ、訳・メモ・画面を時刻順にまとめて追記する。停止後の仕上げ |
| `src/transcribe.rs` | `whisper-cli.exe` を窓なしで起動して JSON を読む。whisper が同じ文を繰り返したときは 1 回にまとめる |
| `src/translate.rs` | 英語の段落の判定と、番号付きでまとめて訳させる処理 |
| `src/summary.rs` | エージェント（`claude -p` / `codex exec` / `pi -p`）を起動し、出力を読み取って画面に流す |
| `src/agent.rs` | エージェントの場所、モデル一覧、effort の段階、既定値、前回の選択 |
| `src/screens.rs` | 音声セッションから音を出しているアプリを判定し、そのウィンドウを撮る |
| `src/note.rs` | メモの書式（追記のみ）と、開いたメモの読み戻し |
| `src/text_input.rs` | 日本語入力に対応した 1 行の入力欄 |
| `src/app.rs` | 画面（録音・書き起こし・要約・設定） |
| `build.rs` | アイコンとバージョン情報を exe に埋め込む |

## 開発と動作確認

```powershell
cargo test
# 画面なしで 45 秒録音し、10 秒間隔で書き出して、メモのパスを表示する
target\debug\meeting-scribe.exe --selftest 45 <出力先フォルダ> 10
# 要約ボタンと同じ処理を画面なしで流す（モデル・effort は省略か - で既定）
target\debug\meeting-scribe.exe --summarize <メモ.md> claude sonnet low
# WAV 1 本を文字起こしし、英語なら日本語訳も付ける（言語は ja / en / auto）
target\debug\meeting-scribe.exe --transcribe <音声.wav> auto translate
# いま音を出しているアプリの画面を 1 枚撮る
target\debug\meeting-scribe.exe --screenshot shot.jpg
```

アイコンを変えるときは `assets/icon/icon-1024.png` を差し替えて `pwsh scripts/make-icon.ps1` を実行し、ビルドし直します。

## 既知の制限

- 話者は「相手」「自分」の 2 つだけです。PC から聞こえる複数の人は分けません。
- PC で BGM や動画が鳴っていると、それも「相手」として録れます。
- 会議中に既定の出力デバイス（ヘッドホンなど）を切り替えても、録音は元のデバイスのままです。
- GPU が混んでいると文字起こしが区間の長さに追いつかず、遅れがたまります（停止後の仕上げが長くなります）。
- 長い録音で、音の取りこぼしが起きることがあります（原因を調査中です）。
- 要約はメモには書き込みません（コピーして貼ってください）。

## ライセンス

[MIT](LICENSE)

- 文字起こしには [whisper.cpp](https://github.com/ggml-org/whisper.cpp)（MIT）と Whisper のモデル（MIT）、[Silero VAD](https://github.com/snakers4/silero-vad)（MIT）を使います。これらはリポジトリに含めず、セットアップ時にダウンロードします。
- GUI は [gpui](https://github.com/zed-industries/zed)（Apache-2.0）を使っています。`src/text_input.rs` は gpui の入力欄のサンプルをもとにしています。
- アイコンは Codex の画像生成で作りました。
