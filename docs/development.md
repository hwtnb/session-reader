# session-reader Development

[日本語](ja/development.md) | [README](../README.md)

Repository layout, tests, architecture, and implementation parity rules for `session-reader`.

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

When changing CLI options or behavior, update both [SKILL.md](../skills/session-reader/SKILL.md) and [cli.md](cli.md) (and its translations).

The comparison cannot find a mistake that both implementations make. When fixing a bug, first add a test whose expectations verify that the relevant messages, turns, and exit information from the original log remain in the output.

The storage formats are private to each tool. If an app update breaks reading, compare `references/formats.md` with the actual files and update it as well.
