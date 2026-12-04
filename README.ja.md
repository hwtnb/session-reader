# session-reader

[English](README.md)

Claude Code、Codex、Antigravity（Gemini）がこのマシンに保存しているセッションの生ログを、エージェントに読ませるためのスキルです。セッションID、`codex://threads/<id>` のようなディープリンク、ファイルパス、セッション名のいずれかを渡すと、対象を特定して共通のMarkdown形式で出力します。

あわせて、`session-reader` を前提にした補助スキルを3つ同梱しています。

- `second-opinion`：別エージェントのセッションを読み、ワークスペースの実物と照合して読み取り専用のセカンドオピニオンを返します。
- `handoff-prompt`：文脈を長々と書き写す代わりに `session-reader` の参照を添えて、別エージェントへ作業を引き継ぐ・委譲するための短い依頼文を作成します。
- `agent-board`：Git管理外の1枚のMarkdownボード（役割・編集境界・`session-reader` 参照）を使い、自動起動なしで複数エージェントをゆるく連携させます。

読み取りの実装は2つあり、引数も出力も同じです。Rust版が基準で、Python版はそれに合わせます。

- **Rust版**（`session-reader` コマンド）：単一バイナリで、Pythonのない環境でも動きます。`session-reader` スキルはこちらを優先して使います。
- **Python版**（`scripts/session_reader.py`）：Python 3.9以上、標準ライブラリのみ。コマンドがPATHにないときの代替です。zstd圧縮されたCodexのログを読むには、Python 3.14以上、`zstandard` モジュール、`zstd` コマンドのいずれかが必要です。

## 構成

```
Cargo.toml, src/                   Rust版
skills/
├── session-reader/
│   ├── SKILL.md                   セッション読み取りスキルの手順
│   ├── scripts/session_reader.py  Python版
│   └── references/formats.md      各ツールの保存形式と、両実装とも使えないときに手動で読む手順
├── second-opinion/
│   └── SKILL.md                   他のエージェントの作業に意見を返すスキル
├── handoff-prompt/
│   └── SKILL.md                   別エージェントへの引き継ぎ用プロンプトを作るスキル
└── agent-board/
    └── SKILL.md                   Git管理外の1枚のボードで複数エージェントをゆるく連携させるスキル
tests/test_session_reader.py       合成データによるテスト（両実装共通）
```

## 導入

`npx skills` でスキルをグローバルに導入できます（現在のプロジェクトだけに導入する場合は `-g` を外します）。

```bash
npx skills add hwtnb/session-reader -g
```

特定のスキルだけ入れる場合は `--skill` に `session-reader`、`second-opinion`、`handoff-prompt`、`agent-board` のいずれかを指定します（3つの補助スキルには `session-reader` が必要です）。`session-reader` を導入すると `SKILL.md`、Python版、`references/formats.md` が配置され、Python 3.9以上が入っていればそのまま使えます。

クローンしたリポジトリから手動で導入する場合は、`skills/session-reader`（必要なら `skills/` 配下の補助スキルも）を各エージェントのスキル置き場（例：`~/.agents/skills/`、`~/.claude/skills/`）にコピーするか、シンボリックリンクを張ります。

### Rust版（任意）

`npx skills` ではRustのバイナリは導入されません。Pythonのない環境で使う場合や、ネイティブバイナリを優先して使いたい場合は、[GitHub Releases](https://github.com/hwtnb/session-reader/releases) からお使いの環境（macOS Apple Silicon / Intel、Linux `x86_64`、Windows `x86_64`）向けのアーカイブを取得して展開し、`session-reader`（Windowsは `session-reader.exe`）を `PATH` の通った場所に置きます。各リリースにはチェックサム用の `SHA256SUMS` を添付しています。

配布バイナリは未署名です。macOSでブラウザからダウンロードしたバイナリの実行が止められた場合は、`xattr -d com.apple.quarantine session-reader` で隔離属性を外してください。Linux版はUbuntu 24.04上でビルドしているため、それ以降のCライブラリ（glibc）が必要です。

ソースからビルドして導入することもできます（Rust 1.89以上と、同梱のSQLiteをコンパイルするためのCコンパイラが必要です）。

```bash
cargo install --locked --git https://github.com/hwtnb/session-reader
```

クローンしたリポジトリから直接ビルドして配置することもできます。

```bash
cargo build --release --locked
install -m 755 target/release/session-reader ~/.local/bin/session-reader
```

## 単体での使い方

```bash
session-reader codex://threads/<id>
```

```bash
session-reader "<参照>" --index
session-reader "<参照>" --turns 10- --detail messages
```

```bash
session-reader list --query "<名前の一部>"
session-reader search "<探す語句>" --cwd <プロジェクトフォルダ名> --since 2026-11-01
```

`--detail` には `messages`（発言本文とツール呼び出し件数のみ）、`dialogue`（既定）、`tools`、`full` を指定できます。`--turns` は `N`、`A-B`、`A-`、`-B` の形式を受け付け、`--index` はファイルを書き出さずにヘッダーと全ターンの索引だけを出力します（`--index` は `--stdout` や `--out <パス>` と併用できません）。`search` は発言本文を新しい順に検索（大文字・小文字と全角・半角を区別しない）し、一致したターン番号と抜粋を出力するため、続けて `--turns` で本文を読めます（`--tool`、`--cwd`、`--since`、`--limit`（既定20、`0` で全件）で絞り込めます。`--all` を付けるとCodexのサブエージェントのスレッドも対象になります）。すべてのオプションは `--help` で確認できます。Python版を使う場合は、`python3 skills/session-reader/scripts/session_reader.py` に同じ引数を渡します。

## テスト

次のコマンドでPython版をテストします。実データには触れず、一時ディレクトリに作った合成データだけを読みます。

```bash
python3 -m unittest discover -s tests
```

`SESSION_READER_BIN` にバイナリを指定すると、同じテストをRust版に対して実行し、あわせて両実装の出力が一致するかも検査します。

```bash
SESSION_READER_BIN=target/debug/session-reader python3 -m unittest discover -s tests
```

Rust側の単体テストは `cargo test` です。

## 開発・変更の指針

出力の仕様を決めるのはRust版です。主なソースは責務ごとに次のように分かれています。

```
src/main.rs                 引数の定義と4つのコマンド
src/session.rs              セッションの表現と一覧表示
src/event.rs                各形式のログを統一的に表すイベント
src/store.rs, src/store/    ストアの解決とツールごとのサブモジュール（ファイルの場所と読み方）
src/search.rs, src/search/  セッション横断のメッセージ検索（候補・照合・出力・並列読取）
src/render.rs               イベントからのMarkdown・索引生成
src/out.rs                  各ツールのファイルを上書きせずに保存する処理
```

ツールを追加するときは、`Store` を実装し、新しい `Tool` バリアントに対する分岐が不足しているとコンパイラが指摘する `match` を更新します。次の登録は手動で行います。

- 検索対象の一覧 `Tool::ALL` にツールを追加します。
- `Stores::kept` からそのツールの `keep` を呼び、`--out` による上書きからファイルを保護します。
- ファイルパスを指定したときにログの形式を判定できるよう、`sniff_tool` に判定条件を追加します。
- 対応するディープリンクのスキームを `Tool::from_scheme` に登録します。

2つの実装は、次の例外を除き、同じ入力に対して標準出力・標準エラー・終了コードが一致するように保ちます。

- `--help` の文面と、引数の誤り（オプションの短縮形、同じオプションの重複、不正な数値はいずれの実装でも終了コード2のエラーになりますが、`argparse` と `clap` でエラー文が異なります。また、`--since -2026-01-03` のように `-` で始まる値ではRust版が2・Python版が1、誤ったオプションの後に `--help` を続けた場合はRust版が2・Python版がヘルプを表示して0と、終了コードが異なることがあります）。
- `session-reader help` の挙動（Rust版はヘルプを表示し、Python版は `help` という名前のセッションを探します）。
- 標準出力や標準エラーに書き込めない場合（0以外で終了することだけを保証し、終了コードの値やエラー文の一致は求めません。ただし、`| head` のように読み手が先に閉じたパイプは失敗として扱わず正常終了し、標準エラーへの警告の出力失敗も終了コードを変えません）。
- UTF-8として不正なバイトを含むパスの表示（Rust版は `U+FFFD` に置き換え、Python版は `\udcff` のようなサロゲートエスケープになります）。
- Windowsで夏時間の自動調整を無効にしている場合（Rust版はWindowsからタイムゾーン名のみを取得するため夏時間を適用して時刻表示と `--since` の絞り込みを行い、Python版はWindowsの設定に従います。Rust版でこれを避けるには、環境変数 `TZ` に固定時差（例：`PST8`）を指定します）。
- `9999-12-30T22:00:01Z` 以降の記録時刻（秒未満は切り捨て。Rust版はそのターンに時刻を出さず、Python版の挙動はOSの `localtime` の対応範囲に依存します。Unix・macOSでは表示しますが、WindowsのCランタイムは西暦9999年を扱えません）。
- Unicodeの正規化と大文字・小文字の畳み込み（`list --query`、名前解決、`search`）：Rust版は `unicode-normalization` と標準ライブラリ同梱のUnicodeテーブルを使い、Python版は実行環境の `unicodedata` と `str` の変換を使います。両者のUnicodeの版が違うと、版の間で追加・変更された文字で一致判定や `search` の抜粋が変わることがあります。

挙動を変更するときは、先にRust版を修正し、Python版を合わせてから、[テスト](#テスト)節の一致検査を通してください。

一致検査では「両実装が同じ間違いをしている」ケースを見つけられません。不具合を直すときは、元のログの発言・ターン・終了情報が出力に正しく残ることを検証するテストを先に追加します。

保存形式は各ツールの非公開仕様です。アプリの更新で読めなくなった場合は、実際のファイルと `references/formats.md` を見比べ、同ファイルも合わせて更新します。
