# CLI Reference

[日本語](ja/cli.md) | [README](../README.md)

```text
session-reader <COMMAND> [OPTIONS]
python3 skills/session-reader/scripts/session_reader.py <COMMAND> [OPTIONS]
```

Passing a bare reference with no subcommand is treated as `show <REF>`, except for `show`, `resolve`, `list`, `search`, `help`, `-h`, `--help`, `-V`, and `--version`.

## Reference forms

| Form | Example | Resolution |
|---|---|---|
| Session / conversation / thread ID | `0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d` | Exact ID match across all three stores |
| ID prefix (8+ hex characters) | `0a1b2c3d` | Prefix match across all three stores |
| Claude desktop app ID | `local_1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d` | Resolved via Claude desktop records |
| Deep link | `codex://threads/01900000-0000-7000-8000-000000000001` | Extracts the UUID; `codex://`, `claude://`, `antigravity://`, and `gemini://` hint the tool |
| Transcript file path | `~/.codex/sessions/2026/11/10/rollout-….jsonl` | Reads the file directly and sniffs the tool format unless `--tool` is given |
| Session name or substring | `"HTTP client timeout"` | Normalized exact name match first, then substring match |

## Commands and options

### `show`

`session-reader [show] [OPTIONS] <REF>`

| Option | Default | Description |
|---|---|---|
| `--tool <TOOL>` | none | Limit lookup to one tool (`claude`, `codex`, `antigravity`) |
| `--all` | off | Include Codex subagent threads in searches and lists |
| `--detail <DETAIL>` | `dialogue` | Output detail level (`final`, `messages`, `dialogue`, `tools`, `full`) |
| `--turns <SPEC>` | none | Show only turns `N`, `A-B`, `A-`, or `-B` (takes precedence over `--tail`) |
| `--tail <N>` | `0` | Show only the last `N` turns (`0` disables) |
| `--out <PATH>` | none | Write the transcript to `<PATH>` and print an index; refuses to overwrite the source transcript or any file kept by the three tools |
| `--index` | off | Print only the header and complete turn index without printing or writing a transcript; cannot be combined with `--stdout` or `--out <PATH>` |
| `--stdout` | off | Print the entire transcript to stdout even when it exceeds `--inline-limit` |
| `--inline-limit <CHARS>` | `20000` | Character limit above which transcripts spill to a temporary file and print an index (showing the first and last 40 turns past 80); a note on standard error says so |

### `list`

`session-reader list [OPTIONS]`

| Option | Default | Description |
|---|---|---|
| `--tool <TOOL>` | none | Limit listing to one tool (`claude`, `codex`, `antigravity`) |
| `--all` | off | Include Codex subagent threads in searches and lists |
| `--query <TEXT>` | none | Normalized substring filter on the session name |
| `--cwd <SUBSTRING>` | none | Case-insensitive substring filter on the working directory |
| `--since <YYYY-MM-DD>` | none | Include sessions updated on or after local midnight of `YYYY-MM-DD` |
| `--limit <N>` | `20` | Maximum number of sessions to print (`0` for all) |
| `--json` | off | Print the session list as JSON |

### `search`

`session-reader search [OPTIONS] <QUERY>`

| Option | Default | Description |
|---|---|---|
| `--tool <TOOL>` | none | Limit search to one tool (`claude`, `codex`, `antigravity`) |
| `--all` | off | Include Codex subagent threads in searches and lists |
| `--cwd <SUBSTRING>` | none | Case-insensitive substring filter on the working directory |
| `--since <YYYY-MM-DD>` | none | Include sessions updated on or after local midnight of `YYYY-MM-DD` |
| `--limit <N>` | `20` | Stop after this many matching sessions (`0` for all) |

### `resolve`

`session-reader resolve [OPTIONS] <REF>`

| Option | Default | Description |
|---|---|---|
| `--tool <TOOL>` | none | Limit lookup to one tool (`claude`, `codex`, `antigravity`) |
| `--all` | off | Include Codex subagent threads in searches and lists |
| `--json` | off | Print the resolution result as JSON |

## Detail levels (`--detail`)

| Level | Included content |
|---|---|
| `final` | For each turn, the user message, the same notes as `messages`, the assistant's last message, and any message that a finished background task, a request from another thread or the like came right after (each is everything said since the tool call before it); the rest is counted (`- → N messages and M tool calls, not shown`) |
| `messages` | User and assistant messages, notes for summary starts / compactions / interruptions, and per-run tool-call counts (`- → N tool calls, not shown`) |
| `dialogue` | Messages plus one line per tool call with tool name, salient argument, output length, and non-zero exit code when recorded (default) |
| `tools` | `dialogue` plus up to 600 characters of each tool output and notable harness notes |
| `full` | Complete tool inputs and outputs, thinking/reasoning summaries, and injected context or meta notes |

## Turn ranges (`--turns`)

| Spec | Meaning |
|---|---|
| `N` | Turn `N` only |
| `A-B` | Turns `A` through `B` (inclusive) |
| `A-` | Turn `A` through the last turn |
| `-B` | Turn `1` through `B` |

Turn numbers start at `1` and are identical across all `--detail` levels. Entries before the first user message (Turn `0`) are printed only when neither `--turns` nor `--tail` is given.

A range that reaches past the last turn shows the turns that exist. A range that covers no turn at all (`--turns 999` in a session of 121 turns, `--turns 0`, or `--turns 5-3`) is an error: nothing is printed or written, standard error says `--turns 999 selects no turn (the session has 121 turns)`, and the exit code is `1`.

## `search` matching and output

| Aspect | Specification |
|---|---|
| Scope | User and assistant messages from Turn 1 onward; Turn 0, tool inputs/outputs, thinking/reasoning blocks, and notes are excluded |
| Matching | Contiguous phrase within a single message; NFKC normalization, full case folding, and whitespace collapse |
| Order and cutoff | Candidates are scanned newest-first; scanning stops once `--limit` sessions match (`0` scans all candidates) |
| Summary line | `# Search: <query>` followed by `<hits> matched (<examined> [of <total>] examined[; stopped at --limit <N>][; <U> could not be read][; some locations could not be searched]).` |
| Per-session output | `## <title>`, metadata lines (`- tool:`, `- id:`, `- cwd:`, `- updated:`, plus `- source:` when multiple Claude files share the same ID), up to 3 turns as `- Turn N, user\|assistant: <excerpt>` (up to 96 characters, starting up to 24 characters before the match), and `- K more turn(s): …` (all turn numbers up to 10; first 5 and last 5 when more than 10) |

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Success (`show` or `list` succeeded; `resolve` matched one session with an existing transcript file; `search` matched at least one session) |
| `1` | Runtime or I/O error (unreadable or damaged file, invalid `--turns` or `--since`, `--turns` that covers no turn, write failure, or `search` found no match while some locations or logs could not be read) |
| `2` | Invalid arguments, `--index` combined with `--stdout` or `--out`, empty `search` query, or an ambiguous reference matching multiple sessions (`show` / `resolve`) |
| `3` | No match (`show` or `resolve` matched no session or the sole matched session's transcript file is missing; `search` scanned all candidates with no match) |
