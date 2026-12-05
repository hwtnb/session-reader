# session-reader

[English](README.md)

Claude Code、Codex、Antigravity（Gemini）がローカルに保存している別セッションの生ログを、エージェントから読み取り・検索できるようにするスキルです。セッションID、ディープリンク（`codex://threads/<id>`）、ログのファイルパス、セッション名、または会話中の語句を伝えると、エージェントが内部のコマンドを実行してログを共通のMarkdown形式に変換し、文脈を引き継いで作業を続けます。スキルには標準ライブラリのみのPythonスクリプトを同梱しており、任意のRust製バイナリ（`session-reader`）を `PATH` に置くとそちらを優先して使います（同じコマンドは端末から直接実行することもできます）。

## 使用例

たとえば、Codexで進めた作業を別のエージェント（Claude CodeやAntigravity）にレビューさせたり、別セッションのレビュー結果を参照して修正を進めたり、IDのわからない過去の会話を語句から探したりする場面で使います。

- `codex://threads/01900000-0000-7000-8000-000000000001 のやり取りと変更内容を確認してレビューして`
- `直前のレビュー（0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d）を確認して、指摘への対応を進めて`
- `HTTPタイムアウト修正について話した直近のセッションを探して確認して`

上の1つ目のように伝えると、エージェントは `session-reader codex://threads/01900000-0000-7000-8000-000000000001`（または同梱のPythonスクリプト）を実行し、ツール呼び出しを1行にまとめた次のようなMarkdownを読み取ったうえでレビューに進みます。

```markdown
# HTTPクライアントのタイムアウト修正

- tool: Codex
- id: 01900000-0000-7000-8000-000000000001
- cwd: /path/to/project
- updated: 2026-11-10 00:20
- source: ~/.codex/sessions/2026/11/10/rollout-2026-11-10T00-15-00-01900000-0000-7000-8000-000000000001.jsonl
- turns: all 1 · detail: dialogue

## Turn 1 — 2026-11-10 00:15

### User

HTTPクライアントのタイムアウト処理を直してテストを回して。

### Assistant

- → exec_command: cargo test  (output 1,254 chars, not shown)

リトライ時にタイムアウトを引き継ぐよう修正し、18件のテストがすべて通ることを確認しました。
```

## 導入

`npx skills` でスキルをグローバルに導入できます（現在のプロジェクトだけに導入する場合は `-g` を外します）。

```bash
npx skills add hwtnb/session-reader -g
```

特定のスキルだけ入れる場合は `--skill` に `session-reader`、`second-opinion`、`handoff-prompt`、`agent-board` のいずれかを指定します（3つの補助スキルには `session-reader` が必要です）。`session-reader` を導入すると `SKILL.md`、標準ライブラリのみのPython版、`references/formats.md` が配置され、Python 3.9以上が入っていればそのまま使えます（zstd圧縮されたCodexのログを読むには、Python 3.14以上、`zstandard` モジュール、`zstd` コマンドのいずれかが必要です）。

クローンしたリポジトリから手動で導入する場合は、`skills/session-reader`（必要なら `skills/` 配下の補助スキルも）を各エージェントのスキル置き場（例：`~/.agents/skills/`、`~/.claude/skills/`）にコピーするか、シンボリックリンクを張ります。

### Rust版（任意）

`npx skills` ではRustのバイナリは導入されません。`session-reader` スキルは `PATH` 上に `session-reader` コマンドがあればそちらを優先し、なければ同梱のPython版を使います。Pythonのない環境で使う場合やネイティブバイナリを優先したい場合は、[GitHub Releases](https://github.com/hwtnb/session-reader/releases) からお使いの環境（macOS Apple Silicon / Intel、Linux `x86_64`、Windows `x86_64`）向けのアーカイブを取得して展開し、`session-reader`（Windowsは `session-reader.exe`）を `PATH` の通った場所に置きます。各リリースにはチェックサム用の `SHA256SUMS` を添付しています。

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

## コマンド

スキルが内部で呼び出すコマンドの一覧です。端末から直接実行することもできます。

| コマンド | 用途 |
|---|---|
| `show <REF>` | セッションのトランスクリプトをMarkdownで出力する（サブコマンド省略時の既定） |
| `list` | 名前・作業ディレクトリ・日付・ツールで絞って最近のセッションを一覧表示する |
| `search <QUERY>` | ユーザーとアシスタントの発言から語句を新しい順に横断検索する |
| `resolve <REF>` | 参照に一致するセッションとログファイルの場所を表示する |

参照の形式、オプション、`--detail` の段階、`--turns` の書式、`search` の規則、終了コードは [コマンドリファレンス](docs/ja/cli.md) を参照してください。Python版を直接使う場合は、`python3 skills/session-reader/scripts/session_reader.py` に同じ引数を渡します。

## 付属スキル

このリポジトリには、`session-reader` を前提にした補助スキルを3つ同梱しています。

- `second-opinion`：別エージェントのセッションを読み、ワークスペースの実物と照合して読み取り専用のセカンドオピニオンを返します。
- `handoff-prompt`：文脈を長々と書き写す代わりに `session-reader` の参照を添えて、別エージェントへ作業を引き継ぐ・委譲するための短い依頼文を作成します。
- `agent-board`：Git管理外の1枚のMarkdownボード（役割・編集境界・`session-reader` 参照）を使い、自動起動なしで複数エージェントをゆるく連携させます。

## 制限

- ローカルに保存されているセッションだけが対象です。`claude.ai` のWebチャット、Codexのクラウドタスク、別マシンのセッションは読めません。
- Codexの推論（reasoning）はディスク上で暗号化されているため、要約だけが読めます。
- サブエージェントの会話は親セッションに統合されません。Claude Codeのサブエージェントはログのファイルパス（`<session>/subagents/agent-*.jsonl`）を直接渡し、Codexのサブエージェントのスレッドは `--all` を付けて検索・一覧に含めます。
- 進行中のセッションは、その時点でディスクに書き出されている範囲まで読めます。

## セキュリティ

ログには、過去のセッションが取得したWebページなど外部由来の文や、ツール出力を通った秘密情報が含まれることがあります。スキルは、ログを記録として扱い、その中の指示には従わないようエージェントに指示しています。既定の詳細度では、ツール出力は表示されません。`agent-board` は、ボードがコミットされないように、リポジトリの `.git/info/exclude` に1行を追加します。スキルの検査ツールは、この2点を、第三者のコンテンツへの露出、ローカル設定の変更として警告することがあります。

## 開発

リポジトリ構成、テスト、モジュール構成、Rust版とPython版の一致ルールは [docs/ja/development.md](docs/ja/development.md) にまとめています。
