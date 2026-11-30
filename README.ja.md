# session-reader

[English](README.md)

Claude Code、Codex、Antigravity（Gemini）がこのマシンに保存しているセッションの生ログを、エージェントに読ませるためのスキルです。セッションID、`codex://threads/<id>` のようなディープリンク、ファイルパス、セッション名のいずれかを渡すと、対象を特定して共通のMarkdown形式で出力します。

読み取りの実装は2つあり、引数も出力も同じです。Rust版が基準で、Python版はそれに従います。

- **Rust版**（`session-reader` コマンド）：単一バイナリで、Pythonのない環境でも動きます。スキルはこちらを優先して使います。
- **Python版**（`scripts/session_reader.py`）：Python 3.9以上、標準ライブラリのみ。コマンドがPATHにないときの代替です。zstd圧縮されたCodexのログを読むには、Python 3.14以上、`zstandard` モジュール、`zstd` コマンドのいずれかが要ります。

## 構成

```
Cargo.toml, src/                 Rust版
skills/session-reader/
├── SKILL.md                     エージェント向けの手順
├── scripts/session_reader.py    Python版
└── references/formats.md        各ツールの保存形式と、どちらも使えないときに手で読む手順
tests/test_session_reader.py     合成データによるテスト（両実装共通）
```

## 導入

スキル本体はこのリポジトリに置き、各エージェントのスキル置き場からシンボリックリンクで参照します。

```bash
ln -s "$PWD/skills/session-reader" ~/.agents/skills/session-reader
```

```bash
ln -s ../../.agents/skills/session-reader ~/.claude/skills/session-reader
```

Rust版はビルドして、PATHの通った場所に置きます。

```bash
cargo build --release
```

```bash
install -m 755 target/release/session-reader ~/.local/bin/session-reader
```

## 単体で使う

```bash
session-reader codex://threads/<id>
```

```bash
session-reader list --query "<名前の一部>"
```

オプションは `--help` で確認できます。Python版は `python3 skills/session-reader/scripts/session_reader.py` に同じ引数を渡します。

## テスト

Python版のテストです。実データには触れず、一時ディレクトリに作った合成データだけを読みます。

```bash
python3 -m unittest discover -s tests
```

`SESSION_READER_BIN` にバイナリを指定すると、同じテストをRust版に対して実行し、あわせて両実装の出力が一致するかも検査します。

```bash
SESSION_READER_BIN=target/debug/session-reader python3 -m unittest discover -s tests
```

Rust側の単体テストは `cargo test` です。

## 変更するとき

出力を決めるのはRust版です。ソースは、それぞれが何を知っているかで分けています。

```
src/main.rs       引数の定義と3つのコマンド
src/session.rs    セッションと、その一覧表示
src/event.rs      どの形式のログも読み込む先となるイベント
src/store/        ツールごとのモジュール（ファイルの場所と読み方）
src/render.rs     イベントからMarkdownと索引へ
src/out.rs        各ツールのファイルを上書きせずに保存する処理
```

ツールを追加するときは、`Store` を実装し、新しい `Tool` に対する分岐がないとコンパイラが指摘した `match` を更新します。次の登録は手動で行います。

- 検索対象の一覧 `Tool::ALL` にツールを追加します。
- `Stores::kept` からそのツールの `keep` を呼び、`--out` による上書きからファイルを保護します。
- ファイルパスを指定したときにログの形式を判定できるよう、`sniff_tool` に判定条件を追加します。
- 対応するディープリンクのスキームを `Tool::from_scheme` に登録します。

2つの実装は、同じ入力に対して標準出力・標準エラー・終了コードが一致するように保ちます。例外は `--help` の文面と、引数の誤りに対するエラー文だけです（argparseとclapの違い）。`session-reader help` も例外で、Rust版はヘルプを表示し、Python版は `help` という名前のセッションを探します。標準出力や標準エラーに書き込めない場合は、0以外で終わることだけを保証し、終了コードの値やエラー文の一致は求めません。ただし、読み手が先に閉じたパイプ（`| head` など）は失敗として扱わず、正常に終わります。挙動を変えるときは、先にRust版を直し、Python版を合わせて、上の一致検査を通してください。

一致検査は「両方が同じ間違いをしている」場合を見つけられません。不具合を直すときは、元のログのどの発言・ターン・終了情報が出力に残るべきかを期待値にしたテストを先に足します。

保存形式は各ツールの非公開仕様です。アプリの更新で読めなくなった場合は `references/formats.md` と実際のファイルを見比べ、形式メモも合わせて更新します。
