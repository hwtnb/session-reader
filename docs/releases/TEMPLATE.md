<!--
How to use this template

Copy it to docs/releases/vX.Y.Z.md in the commit that prepares the release
(`chore(release): Prepare vX.Y.Z`), together with the version in Cargo.toml,
Cargo.lock, and `VERSION` in skills/session-reader/scripts/session_reader.py.
Tag that commit `vX.Y.Z`. Pushing the tag builds the binaries and publishes
this file as the text of the GitHub release; the release is refused when the
file is missing or the three versions disagree with the tag.

Write for someone who uses the skills or the command, not for someone who
reads the commits. Say what they can now do, what behaves differently, and
what they have to do about it. Keep only the sections that have something in
them, and delete this comment.
-->

`vX.Y.Z` <one or two sentences: what this release is for and what changes for a user>.

## <The change that matters most>

<What it does, with a command or a line of output where that says it faster than words.>

## Changed behavior

<Anything that now gives a different result for the same input: arguments, output, exit codes, or where files are read from. Say what it was and what it is.>

## Fixes

- <What went wrong, and for whom.>

## Known limits

- <What still does not work, and the way around it if there is one.>

## Install

Install the skills for all projects:

```bash
npx skills add hwtnb/session-reader -g
```

The Rust command is optional. Download the archive for your system below and put `session-reader` (`session-reader.exe` on Windows) on `PATH`, or build it with Cargo (Rust 1.89 or later and a C compiler):

```bash
cargo install --locked --git https://github.com/hwtnb/session-reader --tag vX.Y.Z
```

| System | Archive |
|---|---|
| macOS, Apple silicon | `session-reader-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `session-reader-vX.Y.Z-x86_64-apple-darwin.tar.gz` |
| Linux, x86_64 | `session-reader-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |
| Windows, x86_64 | `session-reader-vX.Y.Z-x86_64-pc-windows-msvc.zip` |

`SHA256SUMS` lists the checksum of each archive.

The binaries are unsigned. If macOS refuses to run one downloaded in a browser, remove the quarantine attribute with `xattr -d com.apple.quarantine session-reader`. The Linux binary is built on Ubuntu 24.04 and requires a C library (glibc) at least as new as Ubuntu 24.04's; on older distributions, build with Cargo.
