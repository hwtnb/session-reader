# session-reader

[日本語](README.ja.md)

A skill that lets an agent read the raw session logs that Claude Code, Codex, and Antigravity (Gemini) keep on this machine. Give it a session ID, a deep link such as `codex://threads/<id>`, a file path, or a session name; it finds the session and prints it in one common Markdown format.

The repository also includes three companion skills built on `session-reader`:

- `second-opinion`: reads another agent's session, verifies its claims against the workspace, and returns a read-only second opinion.
- `handoff-prompt`: drafts a short, paste-ready prompt for handing off or delegating a task to another agent using `session-reader` pointers instead of copied context.
- `agent-board`: coordinates multiple agents through one untracked Markdown board (roles, write boundaries, and `session-reader` pointers) without auto-launching other agents.

There are two implementations, with the same arguments and the same output. The Rust implementation is the reference; the Python implementation follows it.

- **Rust** (the `session-reader` command): a single binary that works where Python is not installed. The `session-reader` skill prefers it.
- **Python** (`scripts/session_reader.py`): Python 3.9 or later, standard library only. It is the fallback when the command is not on PATH. Reading zstd-compressed Codex logs needs Python 3.14 or later, the `zstandard` module, or the `zstd` command.

## Layout

```
Cargo.toml, src/                   Rust implementation
skills/
├── session-reader/
│   ├── SKILL.md                   instructions for reading sessions
│   ├── scripts/session_reader.py  Python implementation
│   └── references/formats.md      each tool's storage format, and how to read it by hand when neither implementation can run
├── second-opinion/
│   └── SKILL.md                   return a read-only second opinion on another agent's session
├── handoff-prompt/
│   └── SKILL.md                   draft a paste-ready handoff prompt using session-reader pointers
└── agent-board/
    └── SKILL.md                   coordinate multiple agents via one untracked Markdown board
tests/test_session_reader.py       tests on synthetic data, shared by both implementations
```

## Install

Install the skills globally with `npx skills` (omit `-g` to install only in the current project):

```bash
npx skills add hwtnb/session-reader -g
```

To install only specific skills, pass `--skill` with any of `session-reader`, `second-opinion`, `handoff-prompt`, or `agent-board` (the three companion skills require `session-reader`). Installing `session-reader` places `SKILL.md`, the Python implementation, and `references/formats.md`; if Python 3.9 or later is available, it works right away.

To install manually from a local clone instead, copy or symlink `skills/session-reader` (and any companion skills under `skills/`) into your agent's skills directory (for example, `~/.agents/skills/` or `~/.claude/skills/`).

### Rust CLI (optional)

`npx skills` does not install the Rust binary. To use `session-reader` without Python, or to prefer the native binary, download a prebuilt archive for macOS (Apple silicon or Intel), Linux (`x86_64`), or Windows (`x86_64`) from [GitHub Releases](https://github.com/hwtnb/session-reader/releases), extract it, and put `session-reader` (`session-reader.exe` on Windows) on `PATH`. Each release includes a `SHA256SUMS` file.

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

## Standalone usage

```bash
session-reader codex://threads/<id>
```

```bash
session-reader "<reference>" --index
session-reader "<reference>" --turns 10- --detail messages
```

```bash
session-reader list --query "<part of the name>"
session-reader search "<phrase>" --cwd <project folder> --since 2026-11-01
```

`--detail` accepts `messages` (prose plus a count of tool calls), `dialogue` (default), `tools`, and `full`. `--turns` accepts `N`, `A-B`, `A-`, or `-B`, and `--index` prints the header and complete turn index without writing a file (`--index` cannot be combined with `--stdout` or `--out <path>`). `search` scans user and assistant messages newest-first (case- and width-insensitive) and prints matching turn numbers and excerpts so you can follow up with `--turns`; narrow it with `--tool`, `--cwd`, `--since`, or `--limit` (default 20, `0` for all), and add `--all` to include Codex subagent threads. `--help` lists all options. For the Python implementation, pass the same arguments to `python3 skills/session-reader/scripts/session_reader.py`.

## Tests

Run the tests against the Python implementation. They never touch real data; they read only synthetic data created in a temporary directory.

```bash
python3 -m unittest discover -s tests
```

With `SESSION_READER_BIN` set to a binary, the same tests run against the Rust implementation and also check that the two implementations print the same output.

```bash
SESSION_READER_BIN=target/debug/session-reader python3 -m unittest discover -s tests
```

The Rust unit tests run with `cargo test`.

## Development

The Rust implementation defines the output. Its main modules are organized by responsibility:

```
src/main.rs                 arguments and the four commands
src/session.rs              session data and listing
src/event.rs                common events every transcript format is parsed into
src/store.rs, src/store/    store lookup and one submodule per tool (file locations and readers)
src/search.rs, src/search/  cross-session message search (candidates, matching, reporting, parallel reads)
src/render.rs               Markdown and index rendering from events
src/out.rs                  safe transcript output that never replaces tool files
```

To add a tool, implement `Store` and handle the new `Tool` variant wherever the compiler reports a missing match arm. The following registrations need a manual update.

- Add the tool to `Tool::ALL` so searches include it.
- Call its `keep` method from `Stores::kept` so `--out` protects its files.
- Teach `sniff_tool` to recognize its transcript format when a user supplies a file path.
- Register its supported deep-link schemes in `Tool::from_scheme`.

For the same input, the two implementations must agree on standard output, standard error, and the exit code, with the following exceptions:

- `--help` text and invalid arguments: both implementations reject abbreviated options, repeated options, and invalid counts with exit code 2, but `argparse` and `clap` differ in error messages. Exit codes can also differ when an option value starts with `-` (such as `--since -2026-01-03`, where Rust exits 2 and Python exits 1) or when an invalid option is followed by `--help` (Rust exits 2; Python prints help and exits 0).
- `session-reader help`: the Rust implementation prints help, while the Python implementation looks for a session named `help`.
- Write failures on standard output or standard error: only a non-zero exit is guaranteed; the exact exit code and error message need not match. Exceptions: a broken pipe where the reader closes first (as with `| head`) is not treated as a failure and exits normally, and failing to write a warning to standard error does not change the exit code.
- Paths containing non-UTF-8 bytes: the Rust implementation replaces invalid bytes with `U+FFFD`, while the Python implementation prints surrogate escapes such as `\udcff`.
- Windows with automatic daylight saving time disabled: the Rust implementation reads only the time zone name from Windows and still applies daylight saving time when displaying times and evaluating `--since`, whereas the Python implementation follows the Windows setting. To work around this in the Rust implementation, set `TZ` to a fixed-offset time zone (for example, `PST8`).
- Timestamps from `9999-12-30T22:00:01Z` onward (after truncating fractional seconds): the Rust implementation omits the timestamp on that turn, while the Python implementation depends on the platform's `localtime` range (it prints the timestamp on Unix and macOS; Windows's C runtime does not support year 9999).
- Unicode normalization and case folding (`list --query`, name lookup, and `search`): the Rust implementation uses `unicode-normalization` and its bundled standard-library Unicode tables, while the Python implementation uses the runtime's `unicodedata` and `str` case mapping. When the two Unicode versions differ, matching and `search` excerpts can disagree on characters added or changed between versions.

When changing behavior, update the Rust implementation first, update the Python implementation to match, and verify with the comparison test in [Tests](#tests).

The comparison cannot find a mistake that both implementations make. When fixing a bug, first add a test whose expectations verify that the relevant messages, turns, and exit information from the original log remain in the output.

The storage formats are private to each tool. If an app update breaks reading, compare `references/formats.md` with the actual files and update it as well.
