# session-reader

[日本語](README.ja.md)

A skill that lets an agent read the raw session logs that Claude Code, Codex and Antigravity (Gemini) keep on this machine. Give it a session ID, a deep link such as `codex://threads/<id>`, a file path or a session name; it finds the session and prints it in one common Markdown format.

There are two implementations, with the same arguments and the same output. The Rust one is the reference; the Python script follows it.

- **Rust** (the `session-reader` command): a single binary that works where Python is not installed. The skill prefers it.
- **Python** (`scripts/session_reader.py`): Python 3.9 or later, standard library only. It is the fallback when the command is not on PATH. Reading zstd-compressed Codex logs needs Python 3.14 or later, the `zstandard` module, or the `zstd` command.

## Layout

```
Cargo.toml, src/                 Rust implementation
skills/session-reader/
├── SKILL.md                     instructions for the agent
├── scripts/session_reader.py    Python implementation
└── references/formats.md        each tool's storage format, and how to read it by hand when neither implementation can run
tests/test_session_reader.py     tests on synthetic data, shared by both implementations
```

## Install

The skill stays in this repository, and each agent's skill folder points to it through a symbolic link.

```bash
ln -s "$PWD/skills/session-reader" ~/.agents/skills/session-reader
```

```bash
ln -s ../../.agents/skills/session-reader ~/.claude/skills/session-reader
```

Build the Rust implementation and put it somewhere on PATH.

```bash
cargo build --release
```

```bash
install -m 755 target/release/session-reader ~/.local/bin/session-reader
```

## Use on its own

```bash
session-reader codex://threads/<id>
```

```bash
session-reader list --query "<part of the name>"
```

`--help` lists the options. For the Python implementation, pass the same arguments to `python3 skills/session-reader/scripts/session_reader.py`.

## Tests

These test the Python implementation. They never touch real data; they read only synthetic data created in a temporary directory.

```bash
python3 -m unittest discover -s tests
```

With `SESSION_READER_BIN` set to a binary, the same tests run against the Rust implementation and also check that the two implementations print the same output.

```bash
SESSION_READER_BIN=target/debug/session-reader python3 -m unittest discover -s tests
```

The Rust unit tests run with `cargo test`.

## Making changes

The Rust implementation decides what the output is. Its source is arranged by what each part knows:

```
src/main.rs       the arguments and the three commands
src/session.rs    a session, and how sessions are listed
src/event.rs      the events every transcript format is read into
src/store/        one module per tool: where its files are and how they are read
src/render.rs     events to Markdown and the index
src/out.rs        writing a transcript without replacing what the tools keep
```

To add a tool, implement `Store` and handle the new `Tool` variant wherever the compiler reports a missing match arm. The following registrations need a manual update.

- Add the tool to `Tool::ALL` so searches include it.
- Call its `keep` method from `Stores::kept` so `--out` protects its files.
- Teach `sniff_tool` to recognize its transcript format when a user supplies a file path.
- Register its supported deep-link schemes in `Tool::from_scheme`.

For the same input, the two implementations must agree on standard output, standard error and the exit code. The only exceptions are the `--help` text and the error text for wrong arguments (argparse and clap differ). `session-reader help` is one more: the Rust implementation prints the help, and the script looks for a session named `help`. When standard output or standard error cannot be written, the only guarantee is a non-zero exit; the exact exit code and error text need not agree. A pipe that its reader closed first (as with `| head`) is not a failure, and the command ends normally. When you change behavior, change the Rust implementation first, make the script follow, and pass the comparison above.

The comparison cannot find a mistake that both implementations make. When you fix a bug, first add a test whose expected values say which messages, turns and exit information of the original log must remain in the output.

The storage formats are private to each tool. If an app update breaks reading, compare `references/formats.md` with the actual files, and update the format notes as well.
