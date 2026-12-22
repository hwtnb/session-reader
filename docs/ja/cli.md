# コマンドリファレンス

[English](../cli.md) | [README](../../README.ja.md)

```text
session-reader <COMMAND> [OPTIONS]
python3 skills/session-reader/scripts/session_reader.py <COMMAND> [OPTIONS]
```

サブコマンドを省略して参照だけを渡すと `show <REF>` として扱われます（`show`、`resolve`、`list`、`search`、`help`、`-h`、`--help`、`-V`、`--version` はサブコマンド・オプションとして解釈されます）。

## 参照の形式

| 形式 | 例 | 解決方法 |
|---|---|---|
| セッション / 会話 / スレッド ID | `0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d` | 3つのストア全体から完全一致で検索 |
| IDの先頭（8文字以上の16進数） | `0a1b2c3d` | 3つのストア全体から前方一致で検索 |
| Claudeデスクトップ版ID | `local_1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d` | Claudeデスクトップ版の記録から解決 |
| ディープリンク | `codex://threads/01900000-0000-7000-8000-000000000001` | UUIDを抽出。`codex://`、`claude://`、`antigravity://`、`gemini://` は対象ツールを絞り込む |
| ログのファイルパス | `~/.codex/sessions/2026/11/10/rollout-….jsonl` | ファイルを直接読み込み、`--tool` 未指定時は形式を自動判別 |
| セッション名またはその一部 | `"HTTPクライアントのタイムアウト修正"` | 正規化後の完全一致を優先し、なければ部分一致 |

## コマンドとオプション

### `show`

`session-reader [show] [OPTIONS] <REF>`

| オプション | 既定値 | 説明 |
|---|---|---|
| `--tool <TOOL>` | なし | 対象を1つのツールに限定（`claude`、`codex`、`antigravity`） |
| `--all` | オフ | Codexのサブエージェントのスレッドを検索・一覧に含める |
| `--detail <DETAIL>` | `dialogue` | 出力の詳細度（`final`、`messages`、`dialogue`、`tools`、`full`） |
| `--turns <SPEC>` | なし | 表示するターンを `N`、`A-B`、`A-`、`-B` で指定（`--tail` より優先） |
| `--tail <N>` | `0` | 末尾の `N` ターンだけを表示（`0` で無効） |
| `--out <PATH>` | なし | トランスクリプトを `<PATH>` に書き出して索引を表示。読み込み元のログや3ツールの管理ファイルは上書きしない |
| `--index` | オフ | 本文を出さず、ファイルも書き出さずにヘッダーと全ターンの索引だけを出力（`--stdout`、`--out <PATH>` と併用不可） |
| `--stdout` | オフ | `--inline-limit` を超える場合も標準出力に全文を出力 |
| `--inline-limit <CHARS>` | `20000` | この文字数を超えると一時ファイルへ書き出して索引を出力（80ターン超では先頭・末尾各40ターンを表示） |

### `list`

`session-reader list [OPTIONS]`

| オプション | 既定値 | 説明 |
|---|---|---|
| `--tool <TOOL>` | なし | 対象を1つのツールに限定（`claude`、`codex`、`antigravity`） |
| `--all` | オフ | Codexのサブエージェントのスレッドを検索・一覧に含める |
| `--query <TEXT>` | なし | セッション名に対する正規化後の部分一致で絞り込む |
| `--cwd <SUBSTRING>` | なし | 作業ディレクトリに対する大文字・小文字を区別しない部分一致で絞り込む |
| `--since <YYYY-MM-DD>` | なし | ローカル時刻の `YYYY-MM-DD` 00:00 以降に更新されたセッションに絞り込む |
| `--limit <N>` | `20` | 表示する最大件数（`0` で全件） |
| `--json` | オフ | 一覧をJSON形式で出力 |

### `search`

`session-reader search [OPTIONS] <QUERY>`

| オプション | 既定値 | 説明 |
|---|---|---|
| `--tool <TOOL>` | なし | 対象を1つのツールに限定（`claude`、`codex`、`antigravity`） |
| `--all` | オフ | Codexのサブエージェントのスレッドを検索・一覧に含める |
| `--cwd <SUBSTRING>` | なし | 作業ディレクトリに対する大文字・小文字を区別しない部分一致で絞り込む |
| `--since <YYYY-MM-DD>` | なし | ローカル時刻の `YYYY-MM-DD` 00:00 以降に更新されたセッションに絞り込む |
| `--limit <N>` | `20` | 一致したセッションがこの件数に達したら打ち切る（`0` で全件） |

### `resolve`

`session-reader resolve [OPTIONS] <REF>`

| オプション | 既定値 | 説明 |
|---|---|---|
| `--tool <TOOL>` | なし | 対象を1つのツールに限定（`claude`、`codex`、`antigravity`） |
| `--all` | オフ | Codexのサブエージェントのスレッドを検索・一覧に含める |
| `--json` | オフ | 解決結果をJSON形式で出力 |

## 詳細度（`--detail`）

| 段階 | 出力される内容 |
|---|---|
| `final` | ターンごとのユーザーの発言、`messages` と同じ注記、アシスタントの最後の発言（直前のツール呼び出しより後の発言すべて）。それ以外は件数だけ（`- → N messages and M tool calls, not shown`） |
| `messages` | ユーザーとアシスタントの発言本文、要約開始・圧縮・中断の注記、連続したツール呼び出しの件数（`- → N tool calls, not shown`） |
| `dialogue` | 発言本文に加え、ツール呼び出しごとの1行要約（ツール名・主要引数・出力文字数・記録されていれば非0の終了コード）（既定） |
| `tools` | `dialogue` に加え、各ツール出力の先頭600文字と主なハーネス注記 |
| `full` | ツール入出力の全文、思考・推論の要約、注入されたコンテキストやメタ注記 |

## ターン指定（`--turns`）

| 書式 | 意味 |
|---|---|
| `N` | ターン `N` のみ |
| `A-B` | ターン `A` から `B` まで（両端を含む） |
| `A-` | ターン `A` から末尾まで |
| `-B` | ターン `1` から `B` まで |

ターン番号は `1` から始まり、すべての `--detail` 段階で同じ番号になります。最初のユーザー発言より前の要素（ターン `0`）は、`--turns` と `--tail` のどちらも指定しない場合だけ出力されます。

範囲が最後のターンを越える場合は、存在するターンだけを出力します。1つのターンも含まない範囲（121ターンのセッションでの `--turns 999`、`--turns 0`、`--turns 5-3`）はエラーです。何も出力せず、ファイルも書かず、標準エラーに `--turns 999 selects no turn (the session has 121 turns)` と出力して、終了コード `1` で終了します。

## `search` の一致規則と出力

| 項目 | 仕様 |
|---|---|
| 対象範囲 | ターン1以降のユーザーとアシスタントの発言本文のみ。ターン0、ツールの入出力、思考・推論、注記は対象外 |
| 一致規則 | 単一発言内の連続した語句。NFKC正規化、大文字・小文字の畳み込み、空白の1文字化を適用 |
| 走査順と打ち切り | 候補を更新の新しい順に走査し、`--limit` 件のセッションが一致した時点で打ち切る（`0` は全候補を走査） |
| 要約行 | `# Search: <query>` に続けて `<hits> matched (<examined> [of <total>] examined[; stopped at --limit <N>][; <U> could not be read][; some locations could not be searched]).` |
| セッションごとの出力 | `## <title>`、メタデータ行（`- tool:`、`- id:`、`- cwd:`、`- updated:`、同一IDのClaudeログが複数あるときは `- source:`）、一致した先頭3ターンまでの `- Turn N, user\|assistant: <抜粋>`（一致箇所の最大24文字前から最大96文字）、4ターン目以降があれば `- K more turn(s): …`（10件までは全番号、11件以上は先頭5件と末尾5件） |

## 終了コード

| コード | 意味 |
|---|---|
| `0` | 正常終了（`show`・`list` の成功、`resolve` がログ実在の1件に確定、`search` で1件以上一致） |
| `1` | 実行時・I/Oエラー（読めないまたは壊れたファイル、不正な `--turns` や `--since`、1つのターンも含まない `--turns`、書き込み失敗、`search` で一致がなく読めない場所やログがあった場合） |
| `2` | 引数の誤り、`--index` と `--stdout` / `--out` の併用、空の `search` クエリ、複数のセッションに一致する曖昧な参照（`show` / `resolve`） |
| `3` | 一致なし（`show`・`resolve` で一致するセッションがない、または唯一の候補のログファイルが欠損している、`search` で全候補を走査して一致なし） |
