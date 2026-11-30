# Session store formats

What the `session-reader` command and `scripts/session_reader.py` assume about
each tool's files, and how to read them by hand when neither can run. None of these formats is
documented by its vendor; they were observed on macOS in November 2026 (Claude
Code 2.1, Codex CLI 0.172, Antigravity 2). When either breaks after an
update, compare the store against this file first.

- [Claude Code](#claude-code)
- [Codex](#codex)
- [Antigravity](#antigravity)
- [Reading without the script](#reading-without-the-script)

## Claude Code

**Transcripts**: `~/.claude/projects/<cwd with / replaced by ->/<session-id>.jsonl`
(`$CLAUDE_CONFIG_DIR` overrides `~/.claude`). One JSON object per line,
append-only. Files reach hundreds of megabytes.

**Conversation records** have `type` `user` or `assistant`, a `timestamp`, and
`message.content`, which is a string or a list of blocks:

| Block | Where | Meaning |
|---|---|---|
| `text` | both | prose |
| `thinking` | assistant | reasoning (often empty) |
| `tool_use` (`id`, `name`, `input`) | assistant | tool call |
| `tool_result` (`tool_use_id`, `content`) | user | tool output, matched by id |

Flags that change how a `user` record should be read: `isSidechain` (subagent
traffic; skipped), `isMeta` (harness-injected text; full detail only),
`isCompactSummary` (the summary inserted when context was compacted; earlier
records stay in the file). User strings starting with `<task-notification`,
`<local-command-stdout>`, `<bash-stdout>` or `<system-reminder>` are harness
messages, not something the user typed.

Every other `type` (`api-request`, `attachment`, `file-history-snapshot`,
`last-prompt`, `mode`, …) is bookkeeping and is ignored.

**Names** are records inside the transcript, re-appended as it grows, so the
current one is near the end: `custom-title` (`customTitle`), `ai-title`
(`aiTitle`), `agent-name` (`agentName`). Some sessions also have
`<session-id>/custom-title.json` beside the transcript.

**Desktop app sessions**: `<app data>/claude-code-sessions/*/*/local_<uuid>.json`,
where app data is `~/Library/Application Support/Claude` on macOS. Each file
maps the app's `sessionId` (`local_…`) to `cliSessionId` (the transcript's ID)
and holds the `title` shown in the app, plus `cwd` (where the session is now)
and `originCwd`. The transcript's own `cwd` is where the session started, so a
session moved to another folder is matched by any of the three.

**Subagents**: `<session-id>/subagents/agent-<id>.jsonl`, same record format.

**Not handled**: branches created by rewinding are read in file order, as one
conversation. `continued-in` / `derived-from` links between transcripts are not
followed.

## Codex

**Index**: `~/.codex/state_<N>.sqlite` (`$CODEX_HOME` overrides `~/.codex`; the
script takes the highest N). Table `threads`: `id`, `rollout_path`, `name`
(thread name), `title` (the first user message when the thread is unnamed),
`first_user_message`, `cwd`, `updated_at` (epoch seconds), `updated_at_ms`
(the same in milliseconds; newer indexes only, and preferred when set),
`archived`, `source`. A `source` that starts with `{` marks a subagent thread.
`~/.codex/session_index.jsonl` (`id`, `thread_name`) is the fallback for names.

**Transcripts** ("rollouts"):
`~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<thread-id>.jsonl`, or
`~/.codex/archived_sessions/rollout-….jsonl` once archived.

`rollout_path` goes stale: old rollouts are compressed to `.jsonl.zst` in place
while the index keeps the `.jsonl` path. Probe `<path>`, `<path>.zst`, then
search both directories for the same log ID (below). A thread can also be on
disk before the index has a row for it, so ID lookups combine the index with a
search of the files.

**A thread can have several logs.** Editing or branching a conversation starts
a new log, `rollout-<timestamp>-<thread-id>_<log-id>.jsonl`, and the index then
points at that one; the thread's first log has the thread ID as its log ID. An
older log is never a substitute for the one the index names. Without an index
row, the newest by name is current.

**A log can continue another.** Its first `session_meta` then has
`payload.history_base`: `thread_id` (the *log* ID it continues, of the same
thread or, for a forked conversation, of another) and `end_ordinal_exclusive`.
The conversation is that log's records with an `ordinal` below the end,
followed by this log's own; the base may have a base in turn, and the lowest
end applies to everything before it. Without a `history_base` a replacement log
is complete in itself. Of 4,195 rollouts on one machine, 33 had a base.

Every one of them starts where it should: its first record's `ordinal` is the
base's `end_ordinal_exclusive`, or 0 without a base. A log that does not, or a
`history_base` of another shape, is reported as incomplete history, because
that is how a change of this format would show.

**Records** are `{timestamp, type, payload}`. The script reads `type:
"response_item"`, by `payload.type`:

| `payload.type` | Fields | Meaning |
|---|---|---|
| `message` | `role`, `content[].text` | `user` / `assistant` prose; `developer` is instructions |
| `function_call` | `name`, `arguments` (JSON string), `call_id` | tool call |
| `custom_tool_call` | `name`, `input` (string), `call_id` | tool call |
| `local_shell_call`, `web_search_call` | `action` | tool call |
| `…_output` | `call_id`, `output` | tool output; sometimes a JSON string `{"output": …, "metadata": {"exit_code": …}}` |
| `reasoning` | `summary[].text` | summary only; `encrypted_content` is unreadable |

The client injects context as `role: "user"` messages. Only the tags seen in
real rollouts are treated as injected, because a user may well start a message
with a tag of their own. The tag name must match to its end, so
`<heartbeat-monitor>` is not `<heartbeat>`.

- Hidden below full detail: `<environment_context>`, `<user_instructions>`,
  `<skill>`, `<recommended_plugins>`, `<codex_internal_context>`,
  `<external_codex_apps_open_page>`, `<in-app-browser-context>`, and messages
  starting with `# AGENTS.md instructions`.
- Shown as notes from tools detail: `<turn_aborted>`,
  `<subagent_notification>`, `<heartbeat>`.

A new kind of injected message will show up as a user message until it is
added to the lists in both implementations.

Top-level `compacted` marks a context compaction. `event_msg` records repeat
the same turn as UI events (`item_completed` with `UserMessage`,
`AgentMessage`, `CommandExecution`, …). They are absent from older rollouts, so
nothing here depends on them.

**Deep links**: `codex://threads/<thread-id>`.

## Antigravity

Root: `~/.gemini/antigravity`.

**Transcripts**: `brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl`,
one JSON object per step. `transcript.jsonl` beside it is the same log with
long fields truncated.

| `type` | Fields | Meaning |
|---|---|---|
| `USER_INPUT` | `content` | user message, wrapped in `<USER_REQUEST>…</USER_REQUEST>` plus metadata blocks |
| `PLANNER_RESPONSE` | `content`, `thinking`, `tool_calls[] {name, args}` | model turn |
| `GENERIC` | `content`, `error` | one tool result |
| `SYSTEM_MESSAGE` | `content` | system note |

After the request, `<ADDITIONAL_METADATA>` starts with a "The current local
time is:" line. Anything after that line is what the message's `@[Quote]`-style
mentions and uploads refer to, so it is kept as `[attached context]`.

Tool results carry no call ID. Each `PLANNER_RESPONSE` with n tool calls is
followed by n `GENERIC` steps in the same order.

**Names**: `conversation_summaries.db`, table `conversation_summaries`
(`conversation_id`, `title`, `workspace_uris`). The same title is in
`annotations/<conversation-id>.pbtxt` as `title:"…"` with non-ASCII bytes
octal-escaped. A conversation with only a couple of steps may have neither.

`conversations/<conversation-id>.db` holds the same steps as protobuf blobs and
is not needed.

## Reading without the script

Use these when neither the command nor Python is available. `sqlite3` ships with macOS; `zstd` may
need installing. Open databases read-only (`mode=ro`); if that fails with
"unable to open database file", the directory is not writable and SQLite cannot
create its WAL side files, so use `immutable=1` instead.

**Find by ID**

```bash
ls ~/.claude/projects/*/<id>.jsonl
sqlite3 "file:$HOME/.codex/state_5.sqlite?mode=ro" "select rollout_path from threads where id='<id>'"
ls ~/.gemini/antigravity/brain/<id>/.system_generated/logs/transcript_full.jsonl
```

For a Claude `local_…` ID, read `cliSessionId` from
`~/Library/Application Support/Claude/claude-code-sessions/*/*/<local id>.json`.

**Find by name**

```bash
grep -l -F '"customTitle":"<name>' ~/.claude/projects/*/*.jsonl
grep -l -F '"title":"<name>' ~/Library/Application\ Support/Claude/claude-code-sessions/*/*/local_*.json
sqlite3 "file:$HOME/.codex/state_5.sqlite?mode=ro" "select id, name, rollout_path from threads where name like '%<name>%' or title like '%<name>%'"
sqlite3 "file:$HOME/.gemini/antigravity/conversation_summaries.db?immutable=1" "select conversation_id, title from conversation_summaries where title like '%<name>%'"
```

**Read**

For a Codex rollout, check the first line for `history_base` before anything
else: if it is there, the start of the conversation is in another file (see
[Codex](#codex)).

Decompress Codex rollouts first when the file on disk ends in `.zst`:
`zstd -dc <path>.zst > /tmp/rollout.jsonl`.

The transcripts are too large to read whole; most of each one is tool output.
Search for the conversational records and read those lines:

- Claude Code: lines containing `"type":"user"` or `"type":"assistant"`; the
  prose is in `message.content` (`text` blocks).
- Codex: lines containing `"type":"message"` with `"role":"user"` or
  `"role":"assistant"`.
- Antigravity: lines containing `"type":"USER_INPUT"` or
  `"type":"PLANNER_RESPONSE"`.

With `jq` available, for example:

```bash
jq -r 'select(.type=="response_item" and .payload.type=="message" and (.payload.role=="user" or .payload.role=="assistant"))
       | "## \(.payload.role)\n\(.payload.content | map(.text // "") | join("\n"))\n"' rollout.jsonl
```
