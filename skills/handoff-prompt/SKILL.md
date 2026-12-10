---
name: handoff-prompt
description: >-
  Draft a short, paste-ready prompt for handing off or delegating a task from
  a local agent session to another agent (Claude Code, Codex, or Antigravity)
  using `session-reader` instead of copying raw context into the prompt. Use
  this when the user wants to pass implementation, fixes, documentation,
  investigation, or continuation work to another agent ("別エージェントに渡す
  指示文を作って", "Codexに引き継ぐプロンプトを作って", "Geminiに任せるための
  依頼文を作って", "この作業を引き継ぐプロンプトを書いて", "draft a handoff
  prompt", "write a prompt to delegate this to another agent", "hand this off
  to Codex/Claude/Gemini"). Requires `session-reader` on the receiving agent.
  Not for reading another session yourself (use `session-reader`), and not for
  getting a critique or review without edits (use `second-opinion` directly on
  the reviewing agent).
---

# Handoff Prompt

Draft a concise, paste-ready prompt so another agent can pick up a task using
`session-reader` for primary context instead of a long manual summary.

Three ground rules:

- **Draft only.** Do not edit project files, commit, push, or start the
  delegated work yourself unless the user explicitly asks you to.
- **Never launch another agent automatically.** Output a prompt for the user to
  paste; do not spawn or call another agent's CLI or service.
- **Link to primary evidence instead of retelling everything.** Keep the prompt
  focused on scope, boundaries, and acceptance criteria; let the receiver read
  the relevant turns with `session-reader` and inspect the workspace directly.

If the user only wants a candid review or critique with no edits, mention that
calling `second-opinion` directly on the reviewing agent avoids framing bias.
If the user still wants a review prompt, keep it neutral—do not summarize your
own conclusion or steer the criteria, and do not ask for an "independent"
review (the receiver will see the earlier reasoning in the transcript).

## 1. Identify the source session and turns

- If the user named a specific past session (ID, `local_…`, `codex://…`, path,
  or title), use that reference.
- If the user is handing off the **current session**:
  - Embed your own session or conversation ID directly if your runtime provides
    it, in your context or in the environment: Codex sets `CODEX_THREAD_ID`,
    and Claude Code sets `CLAUDE_CODE_SESSION_ID` in the environments where it
    is available (check with `printenv CODEX_THREAD_ID` or
    `printenv CLAUDE_CODE_SESSION_ID`).
  - Otherwise, **do not silently guess** by picking the newest session in the
    folder—parallel sessions in the same workspace make that error-prone. Put a
    clear placeholder such as `<this session ID>` in the prompt, and optionally
    run `session-reader list --cwd <current project folder> --limit 5` (with
    `--tool` for your own tool, or the `session-reader` skill's bundled
    `scripts/session_reader.py` if `session-reader` is not on `PATH`) and show
    the candidates *outside* the prompt block so the user can pick the right
    one.
- Prefer explicit turn numbers (`--turns A-B`) over `--tail N`: in an ongoing
  session, `--tail N` shifts as soon as the conversation continues. Verify turn
  numbers from `session-reader`'s header or index when you can. If the exact
  turns of a long session are unknown, instruct the receiver to start with
  `--tail N` or run `session-reader "<reference>"` without `--turns` or
  `--tail` to inspect the per-turn index first.

## 2. Draft the prompt

Match the user's language (Japanese when working in Japanese, English when
working in English) and output the prompt in a single fenced code block so it
is ready to copy and paste. Write each paragraph or bullet on a single line
without hard-wrapping prose mid-sentence.

Include these five parts—and keep each one brief:

1. **Session pointer**: the session reference and turn range to read with
   `session-reader` (noting that the `session-reader` skill's bundled Python
   script works if the command is not on `PATH`). When the user named the
   receiving tool, start the prompt with that tool's way of calling the skill,
   so that the user does not have to add it: `/session-reader` for Claude Code
   and Antigravity, `$session-reader` for Codex.
2. **Task and goal (1–3 sentences)**: what the receiving agent should produce
   or change.
3. **Write boundaries and constraints**: which files or directories it may
   modify, what it must leave untouched, and whether it should commit/push or
   leave changes uncommitted.
4. **Definition of done**: concrete verification steps to run before finishing
   (such as tests, linters, formatting checks, or a short summary of changes).
5. **Off-transcript context (only when needed)**: decisions, preferences, or
   constraints that were *not* yet recorded in the transcript.

Leave out:

- Long logs, diffs, or file contents already present in the transcript or
  workspace.
- Repeated background narrative that the receiver will already see in the
  referenced turns.

If key details (such as whether the receiver may commit or which files are out
of bounds) are unspecified and risky to assume, either ask one short clarifying
question first or default to the safer constraint (for example, "leave changes
uncommitted for review") and note that choice briefly outside the code block.

## 3. Example prompt (template)

```text
Use `session-reader` (or the `session-reader` skill's bundled Python script if the command is not on PATH) to read session `0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d` (`--turns 14-17`), then carry out the documentation update agreed there.

- Scope: edit only `README.md` and `README.ja.md`; do not modify source code or tests.
- Verify: check formatting (`git diff --check`) and confirm both languages stay in sync.
- Git: leave changes uncommitted in the working tree for review; do not commit or push.
- Report: summarize what changed and flag anything that still looks ambiguous.
```

Adapt the wording, language, and constraints to fit the user's actual handoff.

## Limits

- The receiving agent needs the `session-reader` skill or command with read
  access to the same local session stores; cloud-only sessions and sandboxed
  agents without store access cannot follow the pointer.
- Delegating code or file edits assumes both agents can access the same
  workspace.
- A session still in progress is readable only up to what has been flushed to
  disk, so recent thoughts or the very last unsaved message may not appear
  until this turn finishes.
