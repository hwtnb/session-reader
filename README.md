# session-reader

Claude Code、Codex、Antigravity（Gemini）がこのマシンに保存しているセッションの生ログを、エージェントに読ませるためのスキルです。セッションID、`codex://threads/<id>` のようなディープリンク、ファイルパス、セッション名のいずれかを渡すと、対象を特定して共通のMarkdown形式で出力します。

## 構成

```
skills/session-reader/
├── SKILL.md                     エージェント向けの手順
├── scripts/session_reader.py    読み取りスクリプト（Python 3.9以上、標準ライブラリのみ）
└── references/formats.md        各ツールの保存形式と、スクリプトなしで読む手順
tests/test_session_reader.py     合成データによるテスト
```

## 導入

スキル本体はこのリポジトリに置き、各エージェントのスキル置き場からシンボリックリンクで参照します。

```bash
ln -s "$PWD/skills/session-reader" ~/.agents/skills/session-reader
```

```bash
ln -s ../../.agents/skills/session-reader ~/.claude/skills/session-reader
```

## 単体で使う

```bash
python3 skills/session-reader/scripts/session_reader.py codex://threads/<id>
```

```bash
python3 skills/session-reader/scripts/session_reader.py list --query "<名前の一部>"
```

オプションは `--help` で確認できます。

## テスト

```bash
python3 -m unittest discover -s tests
```

実データには触れず、一時ディレクトリに作った合成データだけを読みます。保存形式は各ツールの非公開仕様なので、アプリの更新で読めなくなった場合は `references/formats.md` と実際のファイルを見比べてください。
