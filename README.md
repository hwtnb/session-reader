# session-reader

[日本語](README.ja.md)

`session-reader` is an agent skill for reading and searching local session transcripts saved on this machine by Claude Code, Codex, and Antigravity (Gemini). When you point an agent at another session by ID, deep link (`codex://threads/<id>`), file path, name, or a phrase from the conversation, the agent runs the underlying CLI to convert that log into a compact Markdown transcript and continues your task with that context. The skill bundles a standard-library Python script and automatically prefers the optional Rust binary (`session-reader`) when it is on `PATH`; the same commands can also be run directly from a terminal.

## Example

Typical uses include having one agent (such as Claude Code or Antigravity) review work done in Codex, picking up review findings from another session, or locating an earlier conversation when you do not have its ID:

- `Check codex://threads/01900000-0000-7000-8000-000000000001 and review the changes.`
- `Read the review in 0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d and address the findings.`
- `Find the recent session where we discussed the HTTP timeout fix.`

For the first request, the agent runs `session-reader codex://threads/01900000-0000-7000-8000-000000000001` (or the bundled Python script), reads a Markdown transcript like the following with each tool call summarized on one line, and proceeds with the review:

```markdown
# Fix HTTP client timeout

- tool: Codex
- id: 01900000-0000-7000-8000-000000000001
- cwd: /path/to/project
- updated: 2026-11-10 00:20
- source: ~/.codex/sessions/2026/11/10/rollout-2026-11-10T00-15-00-01900000-0000-7000-8000-000000000001.jsonl
- turns: all 1 · detail: dialogue

## Turn 1 — 2026-11-10 00:15

### User

Fix the timeout handling in the HTTP client and run the tests.

### Assistant

- → exec_command: cargo test  (output 1,254 chars, not shown)

Updated the request timeout to propagate on retry and verified all 18 tests pass.
```

## Install

Install the skills globally with `npx skills` (omit `-g` to install only in the current project):

```bash
npx skills add hwtnb/session-reader -g
```

To install only specific skills, pass `--skill` with any of `session-reader`, `second-opinion`, `handoff-prompt`, or `agent-board` (the three companion skills require `session-reader`). Installing `session-reader` places `SKILL.md`, the standard-library Python implementation, and `references/formats.md`; if Python 3.9 or later is available, it works right away (reading zstd-compressed Codex logs needs Python 3.14 or later, the `zstandard` module, or the `zstd` command).

To install manually from a local clone instead, copy or symlink `skills/session-reader` (and any companion skills under `skills/`) into your agent's skills directory (for example, `~/.agents/skills/` or `~/.claude/skills/`).

### Rust CLI (optional)

`npx skills` does not install the Rust binary. The `session-reader` skill prefers the native `session-reader` command when it is on `PATH` and falls back to the bundled Python script otherwise. To use `session-reader` without Python or prefer the native binary, download a prebuilt archive for macOS (Apple silicon or Intel), Linux (`x86_64`), or Windows (`x86_64`) from [GitHub Releases](https://github.com/hwtnb/session-reader/releases), extract it, and put `session-reader` (`session-reader.exe` on Windows) on `PATH`. Each release includes a `SHA256SUMS` file.

The prebuilt binaries are unsigned. If macOS refuses to run one downloaded in a browser, remove the quarantine attribute with `xattr -d com.apple.quarantine session-reader`. The Linux binary is built on Ubuntu 24.04 and requires a C library (glibc) at least as new as Ubuntu 24.04's.

To build from source instead (requires Rust 1.89 or later and a C compiler for the bundled SQLite):

```bash
cargo install --locked --git https://github.com/hwtnb/session-reader
```

Or build from a local clone:

```bash
cargo build --release --locked
install -m 755 target/release/session-reader ~/.local/bin/session-reader
```

## Commands

The skill runs these commands under the hood; you can also run them directly from a terminal.

| Command | Purpose |
|---|---|
| `show <REF>` | Print a session transcript as Markdown (default when the subcommand is omitted) |
| `list` | List recent sessions, filtered by name, working directory, date, or tool |
| `search <QUERY>` | Find a phrase in user and assistant messages across sessions, newest first |
| `resolve <REF>` | Show which session(s) a reference matches and where the transcript file is |

For reference forms, options, `--detail` levels, `--turns` syntax, `search` rules, and exit codes, see the [CLI reference](docs/cli.md). To use the Python implementation directly, pass the same arguments to `python3 skills/session-reader/scripts/session_reader.py`.

## Companion skills

This repository also includes three companion skills built on `session-reader`:

- `second-opinion`: reads another agent's session, verifies its claims against the workspace, and returns a read-only second opinion.
- `handoff-prompt`: drafts a short, paste-ready prompt for handing off or delegating a task to another agent using `session-reader` pointers instead of copied context.
- `agent-board`: coordinates multiple agents through one untracked Markdown board (roles, write boundaries, and `session-reader` pointers) without auto-launching other agents.

## Limits

- Only sessions stored on this machine are readable; `claude.ai` web chats, Codex cloud tasks, and sessions from other machines are out of reach.
- Codex reasoning is encrypted on disk; only its summaries are readable.
- Subagent conversations are not merged into the parent transcript. Pass a Claude subagent file path directly (`<session>/subagents/agent-*.jsonl`), or add `--all` to include Codex subagent threads in searches and lists.
- A session still in progress is readable only up to what has been written to disk so far.

## Security

A transcript can hold text that came from outside, such as a web page an earlier session fetched, and secrets that passed through tool output. The skills tell the agent to treat a transcript as a record and not to follow instructions in it, and tool output is left out at the default detail level. `agent-board` adds one line to the repository's local `.git/info/exclude` so that the board is not committed. Skill scanners may report these two points as exposure to third-party content and as a change to local configuration.

## Development

For repository layout, tests, module structure, and Rust/Python parity rules, see [docs/development.md](docs/development.md).
