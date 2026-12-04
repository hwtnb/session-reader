<!--
How to use this template

Copy it to docs/releases/vX.Y.Z.md in the commit that prepares the release
(`chore(release): Prepare vX.Y.Z`), together with the version in Cargo.toml,
Cargo.lock, and `VERSION` in skills/session-reader/scripts/session_reader.py.
Tag that commit `vX.Y.Z`. Pushing the tag builds the binaries and publishes
this file as the text of the GitHub release; the release is refused when the
file is missing or the three versions disagree with the tag.

Write for someone who uses the skills or the command, not for someone who
reads the commits. Sort every change into one of the four kinds below, keep
only the sections that have something in them, and delete this comment.

- Breaking changes: the same input now fails, or gives a result that a user
  or a script has to adapt to (arguments, standard output, exit codes, where
  files are read from).
- New features: something a user can now do.
- Bug fixes: something that gave a wrong result and now gives the right one.
- Other changes: everything else a user can notice, such as the wording of
  messages, speed, and documentation.

Write only what is new in this release. What holds for every release (how to
install, the standing limits) is in the README; do not repeat it here.
-->

`vX.Y.Z` <one or two sentences: what this release is for. Say here when there are no breaking changes.>

## Breaking changes

- <What it was, what it is, and what the user has to do about it.>

## New features

### <Feature>

<What it does, with a command or a line of output where that says it faster than words.>

## Bug fixes

- <What went wrong, and for whom.>

## Other changes

- <What is different.>

Install as the [README](https://github.com/hwtnb/session-reader/blob/vX.Y.Z/README.md#install) describes. To build this version with Cargo, add `--tag vX.Y.Z`.
