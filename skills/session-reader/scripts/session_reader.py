#!/usr/bin/env python3
"""Read local Claude Code, Codex and Antigravity sessions as Markdown.

Standard library only. Runs on Python 3.9+; zstd-compressed Codex rollouts
need Python 3.14+, the `zstandard` module, or the `zstd` command.

The on-disk formats are private to each tool and change without notice.
references/formats.md records what this script assumes about them.

The `session-reader` binary built from this repository's src/ takes the same
arguments and must print the same output; change both together.
"""
from __future__ import annotations

import argparse
import calendar
import glob
import io
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unicodedata
import urllib.parse
from dataclasses import dataclass, field

TOOLS = ("claude", "codex", "antigravity")
TOOL_LABEL = {"claude": "Claude Code", "codex": "Codex", "antigravity": "Antigravity"}
UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.I)
ID_PREFIX_RE = re.compile(r"[0-9a-f]{8}(-[0-9a-f-]*)?", re.I)
SCHEME_TOOL = {"codex": "codex", "claude": "claude", "antigravity": "antigravity", "gemini": "antigravity"}

EXIT_ERROR, EXIT_AMBIGUOUS, EXIT_NOT_FOUND = 1, 2, 3
DETAIL_LEVEL = {"dialogue": 0, "tools": 1, "full": 2}
RESULT_EXCERPT = 600
CALL_SUMMARY = 200
INLINE_LIMIT = 20000
INDEX_EDGE = 40  # index entries printed from each end of a very long session


class ReaderError(Exception):
    def __init__(self, message, code=EXIT_ERROR):
        super().__init__(message)
        self.code = code


def warn(message):
    print("session-reader: " + message, file=sys.stderr)


# --------------------------------------------------------------------------
# Locations


def claude_root():
    return os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(os.path.expanduser("~"), ".claude")


def claude_desktop_root():
    override = os.environ.get("SESSION_READER_CLAUDE_DESKTOP_DIR")
    if override:
        return override
    home = os.path.expanduser("~")
    if sys.platform == "darwin":
        return os.path.join(home, "Library", "Application Support", "Claude")
    if os.name == "nt":
        return os.path.join(os.environ.get("APPDATA", home), "Claude")
    return os.path.join(os.environ.get("XDG_CONFIG_HOME", os.path.join(home, ".config")), "Claude")


def codex_root():
    return os.environ.get("CODEX_HOME") or os.path.join(os.path.expanduser("~"), ".codex")


def antigravity_root():
    return os.environ.get("SESSION_READER_ANTIGRAVITY_DIR") or os.path.join(
        os.path.expanduser("~"), ".gemini", "antigravity"
    )


# --------------------------------------------------------------------------
# Low-level helpers


def open_text(path):
    """Open a transcript for line iteration, decompressing .zst when needed."""
    if not path.endswith(".zst"):
        return open(path, "r", encoding="utf-8", errors="replace")
    try:
        from compression import zstd  # Python 3.14+

        return zstd.open(path, "rt", encoding="utf-8", errors="replace")
    except ImportError:
        pass
    try:
        import zstandard

        raw = zstandard.ZstdDecompressor().stream_reader(open(path, "rb"))
        return io.TextIOWrapper(io.BufferedReader(raw), encoding="utf-8", errors="replace")
    except ImportError:
        pass
    exe = shutil.which("zstd")
    if exe:
        proc = subprocess.Popen([exe, "-dc", path], stdout=subprocess.PIPE)
        return io.TextIOWrapper(proc.stdout, encoding="utf-8", errors="replace")
    raise ReaderError(
        "%s is zstd-compressed; reading it needs Python 3.14+, the zstandard module, "
        "or the zstd command on PATH" % path
    )


def open_db(path):
    """Open SQLite read-only. Falls back to immutable mode, which a WAL database
    needs when its directory is not writable (sandboxes)."""
    if not os.path.isfile(path):
        return None
    last = None
    for mode in ("mode=ro", "immutable=1"):
        try:
            con = sqlite3.connect("file:%s?%s" % (urllib.parse.quote(path), mode), uri=True, timeout=2)
            con.execute("select count(*) from sqlite_master").fetchone()
            return con
        except sqlite3.Error as exc:
            last = exc
    warn("cannot open %s (%s); falling back to file scan" % (path, last))
    return None


SURROGATE_ESCAPE_RE = re.compile(
    r"\\u[dD][89abAB][0-9a-fA-F]{2}\\u[dD][c-fC-F][0-9a-fA-F]{2}"  # a proper pair: keep
    r"|\\u[dD][89a-fA-F][0-9a-fA-F]{2}"  # half a pair: replace
    r"|\\."  # any other escape, so an escaped backslash is never misread
)


def load_record(line):
    """Parse one transcript line; None unless it is a JSON object.

    A tool that cuts its output in the middle of an emoji leaves half a
    surrogate pair (`\\ud83d`) behind. Python would load it as a character
    that cannot be printed, so it becomes U+FFFD first."""
    if isinstance(line, bytes):
        try:
            line = line.decode("utf-8")
        except UnicodeDecodeError:
            return None
    if "\\ud" in line or "\\uD" in line:
        line = SURROGATE_ESCAPE_RE.sub(lambda m: "\\ufffd" if len(m.group(0)) == 6 else m.group(0), line)
    try:
        value = json.loads(line)
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def iter_json_lines(path):
    with open_text(path) as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            value = load_record(line)
            if value is not None:
                yield value


def norm(text):
    return " ".join(unicodedata.normalize("NFKC", text or "").casefold().split())


def one_line(text, limit):
    text = " ".join((text or "").split())
    if limit and len(text) > limit:
        return text[: limit - 1] + "…"
    return text


def local_time(stamp):
    """ISO-8601 UTC timestamp -> local 'YYYY-MM-DD HH:MM'."""
    match = re.match(r"(\d{4})-(\d\d)-(\d\d)[T ](\d\d):(\d\d):(\d\d)", stamp or "")
    if not match:
        return ""
    epoch = calendar.timegm(tuple(int(part) for part in match.groups()) + (0, 0, 0))
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(epoch))


def epoch_time(epoch):
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(epoch)) if epoch else ""


def dedupe(values):
    seen, out = set(), []
    for value in values:
        value = (value or "").strip()
        if value and value not in seen:
            seen.add(value)
            out.append(value)
    return out


# --------------------------------------------------------------------------
# Session discovery


@dataclass
class Session:
    tool: str
    id: str
    path: str = ""
    names: list = field(default_factory=list)  # every known name, most user-facing first
    cwd: str = ""
    updated: float = 0.0
    note: str = ""
    preview: str = ""  # start of the first user message; matched like a name, shown only as a fallback title

    @property
    def title(self):
        return self.names[0] if self.names else self.preview or "(untitled)"

    def matches(self, wanted, exact):
        candidates = [norm(n) for n in self.names + [self.preview] if n]
        return any(c == wanted if exact else wanted in c for c in candidates)

    def as_dict(self):
        return {
            "tool": self.tool,
            "id": self.id,
            "title": self.title,
            "names": self.names,
            "cwd": self.cwd,
            "updated": epoch_time(self.updated),
            "path": self.path,
            "note": self.note,
        }


# ---- Claude Code


def claude_desktop_index():
    """Desktop app sessions: local_<uuid> -> record with cliSessionId and title."""
    index = {}
    pattern = os.path.join(claude_desktop_root(), "claude-code-sessions", "*", "*", "local_*.json")
    for path in glob.glob(pattern):
        try:
            with open(path, encoding="utf-8") as handle:
                record = json.load(handle)
        except (OSError, ValueError):
            continue
        index[record.get("sessionId") or os.path.basename(path)[:-5]] = record
    return index


def _claude_meta(path):
    """Names and cwd from the head and tail of a transcript, without reading
    all of it (some are hundreds of megabytes). Title records are re-appended
    as the session grows, so the current one sits near the end."""
    head_size, tail_size = 262144, 1048576
    size = os.path.getsize(path)
    with open(path, "rb") as handle:
        head = handle.read(head_size)
        if size > head_size + tail_size:
            handle.seek(size - tail_size)
        tail = handle.read()
    titles = {"custom-title": "", "ai-title": "", "agent-name": ""}
    keys = {"custom-title": "customTitle", "ai-title": "aiTitle", "agent-name": "agentName"}
    cwd = preview = ""
    for chunk in (head, tail):
        for raw in chunk.split(b"\n"):
            if b'-title"' in raw or b'"agent-name"' in raw:
                record = load_record(raw)
                if record is None:
                    continue
                kind = record.get("type")
                if kind in titles:
                    titles[kind] = record.get(keys[kind]) or titles[kind]
            elif chunk is head and (not cwd or not preview) and b'"cwd"' in raw:
                record = load_record(raw)
                if record is None:
                    continue
                cwd = cwd or record.get("cwd") or ""
                content = (record.get("message") or {}).get("content")
                if (
                    not preview
                    and record.get("type") == "user"
                    and not record.get("isMeta")
                    and isinstance(content, str)
                    and not content.startswith("<")
                ):
                    preview = one_line(REMINDER_RE.sub("", content), 100)
    sidecar = os.path.join(path[:-6], "custom-title.json")
    if os.path.isfile(sidecar):
        try:
            with open(sidecar, encoding="utf-8") as handle:
                titles["custom-title"] = json.load(handle).get("customTitle") or titles["custom-title"]
        except (OSError, ValueError):
            pass
    return titles, cwd, preview


def claude_sessions(id_prefix="", desktop=None):
    desktop = claude_desktop_index() if desktop is None else desktop
    by_cli = {}
    for local_id, record in desktop.items():
        if record.get("cliSessionId"):
            by_cli[record["cliSessionId"]] = (local_id, record)
    pattern = os.path.join(claude_root(), "projects", "*", (id_prefix or "") + "*.jsonl")
    sessions = []
    for path in glob.glob(pattern):
        sid = os.path.basename(path)[:-6]
        try:
            titles, cwd, preview = _claude_meta(path)
            updated = os.path.getmtime(path)
        except OSError:
            continue
        local_id, record = by_cli.get(sid, ("", {}))
        names = dedupe([titles["custom-title"], record.get("title"), titles["ai-title"], titles["agent-name"]])
        sessions.append(
            Session("claude", sid, path, names, cwd or record.get("cwd") or "", updated, local_id, preview)
        )
    return sessions


def claude_by_desktop_id(local_id):
    desktop = claude_desktop_index()
    record = desktop.get(local_id)
    if not record:
        return []
    cli_id = record.get("cliSessionId")
    found = claude_sessions(cli_id, desktop) if cli_id else []
    if not found:
        raise ReaderError(
            "Claude desktop session %s (%s) has no transcript file under %s"
            % (local_id, record.get("title") or "untitled", os.path.join(claude_root(), "projects")),
            EXIT_NOT_FOUND,
        )
    return found


# ---- Codex


def _codex_db():
    best, best_version = None, -1
    for path in glob.glob(os.path.join(codex_root(), "state_*.sqlite")):
        match = re.search(r"state_(\d+)\.sqlite$", path)
        if match and int(match.group(1)) > best_version:
            best, best_version = path, int(match.group(1))
    return open_db(best) if best else None


def codex_locate(sid, recorded=""):
    """The index keeps the original .jsonl path even after the file has been
    compressed to .jsonl.zst or archived, so probe the variants."""
    candidates = []
    if recorded:
        candidates += [recorded, recorded + ".zst"]
        if recorded.endswith(".zst"):
            candidates.append(recorded[:-4])
    for path in candidates:
        if os.path.isfile(path):
            return path
    root = codex_root()
    name = "rollout-*-%s.jsonl*" % sid
    for pattern in (os.path.join(root, "sessions", "*", "*", "*", name), os.path.join(root, "archived_sessions", name)):
        hits = sorted(glob.glob(pattern))
        if hits:
            return hits[0]
    return ""


def _codex_from_files(id_prefix):
    root = codex_root()
    names = {}
    index = os.path.join(root, "session_index.jsonl")
    if os.path.isfile(index):
        for record in iter_json_lines(index):
            if record.get("id") and record.get("thread_name"):
                names[record["id"]] = record["thread_name"]
    name = "rollout-*-%s*.jsonl*" % (id_prefix or "")
    sessions = []
    for pattern in (os.path.join(root, "sessions", "*", "*", "*", name), os.path.join(root, "archived_sessions", name)):
        for path in glob.glob(pattern):
            ids = UUID_RE.findall(os.path.basename(path))
            if not ids:
                continue
            sid = ids[-1].lower()
            sessions.append(
                Session("codex", sid, path, dedupe([names.get(sid)]), "", os.path.getmtime(path))
            )
    return sessions


def codex_sessions(id_prefix="", include_subagents=False):
    con = _codex_db()
    if con is None:
        return _codex_from_files(id_prefix)
    try:
        columns = {row[1] for row in con.execute("pragma table_info(threads)")}
        if not {"id", "rollout_path"} <= columns:
            raise sqlite3.Error("threads table has no id/rollout_path")

        def col(name, default="''"):
            return name if name in columns else default + " as " + name

        sql = "select id, rollout_path, %s, %s, %s, %s, %s, %s, %s from threads" % (
            col("name"),
            col("title"),
            col("first_user_message"),
            col("cwd"),
            col("updated_at", "0"),
            col("archived", "0"),
            col("source"),
        )
        args = ()
        if id_prefix:
            sql += " where id like ?"
            args = (id_prefix.lower() + "%",)
        rows = con.execute(sql, args).fetchall()
    except sqlite3.Error as exc:
        warn("Codex index query failed (%s); falling back to file scan" % exc)
        return _codex_from_files(id_prefix)
    finally:
        con.close()
    sessions = []
    for sid, rollout, name, title, first, cwd, updated, archived, source in rows:
        subagent = (source or "").startswith("{")
        if subagent and not include_subagents and not id_prefix:
            continue
        notes = [n for n, on in (("archived", archived), ("subagent", subagent)) if on]
        # An unnamed thread's title is just its first message.
        preview = one_line(first or title, 100)
        names = dedupe([name] + ([one_line(title, 100)] if one_line(title, 100) != preview else []))
        sessions.append(
            Session("codex", sid, rollout or "", names, cwd or "", float(updated or 0), ", ".join(notes), preview)
        )
    return sessions


# ---- Antigravity


def _pbtxt_title(path):
    """title:"..." from a protobuf text file; non-ASCII bytes are octal-escaped."""
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            match = re.search(r'title:\s*"((?:[^"\\]|\\.)*)"', handle.read())
    except OSError:
        return ""
    if not match:
        return ""
    simple = {b"n": b"\n", b"t": b"\t", b"r": b"\r"}

    def unescape(found):
        body = found.group(1)
        return bytes([int(body, 8)]) if body[:1].isdigit() else simple.get(body, body)

    raw = re.sub(rb"\\([0-7]{1,3}|.)", unescape, match.group(1).encode("utf-8"))
    return raw.decode("utf-8", errors="replace")


def antigravity_sessions(id_prefix=""):
    root = antigravity_root()
    titles, workspaces = {}, {}
    con = open_db(os.path.join(root, "conversation_summaries.db"))
    if con is not None:
        try:
            for cid, title, uris in con.execute(
                "select conversation_id, title, workspace_uris from conversation_summaries"
            ):
                titles[cid] = title or ""
                found = re.search(r"file://[^\s\",\]]+", uris or "")
                workspaces[cid] = urllib.parse.unquote(found.group(0)[7:]) if found else ""
        except sqlite3.Error as exc:
            warn("Antigravity summaries query failed (%s)" % exc)
        finally:
            con.close()
    sessions = []
    for folder in glob.glob(os.path.join(root, "brain", (id_prefix or "") + "*")):
        cid = os.path.basename(folder)
        logs = os.path.join(folder, ".system_generated", "logs")
        # transcript.jsonl is the same log with long fields truncated.
        path = next(
            (p for p in (os.path.join(logs, n) for n in ("transcript_full.jsonl", "transcript.jsonl")) if os.path.isfile(p)),
            "",
        )
        if not path:
            continue
        title = titles.get(cid) or _pbtxt_title(os.path.join(root, "annotations", cid + ".pbtxt"))
        sessions.append(
            Session("antigravity", cid, path, dedupe([title]), workspaces.get(cid, ""), os.path.getmtime(path))
        )
    return sessions


# ---- Resolution


def all_sessions(tools, id_prefix="", include_subagents=False):
    sessions = []
    if "claude" in tools:
        sessions += claude_sessions(id_prefix)
    if "codex" in tools:
        sessions += codex_sessions(id_prefix, include_subagents)
    if "antigravity" in tools:
        sessions += antigravity_sessions(id_prefix)
    return sessions


def sniff_tool(path):
    for count, record in enumerate(iter_json_lines(path)):
        if "step_index" in record:
            return "antigravity"
        if "payload" in record or record.get("type") in ("session_meta", "response_item", "event_msg"):
            return "codex"
        if "sessionId" in record or "parentUuid" in record:
            return "claude"
        if count > 20:
            break
    raise ReaderError("%s does not look like a Claude, Codex or Antigravity transcript" % path)


def resolve(ref, tool="", include_subagents=False):
    """Return (sessions, how) for a reference: a transcript path, a session id
    (bare, local_<uuid>, inside a deep link, or an 8+ character prefix), or a name."""
    ref = ref.strip().strip("`\"'")
    if not ref:
        raise ReaderError("empty session reference")
    tools = (tool,) if tool else TOOLS

    expanded = os.path.expanduser(ref)
    if os.path.isfile(expanded):
        ids = UUID_RE.findall(os.path.basename(expanded))
        sid = ids[-1].lower() if ids else os.path.basename(expanded)
        session = Session(tool or sniff_tool(expanded), sid, expanded, [], "", os.path.getmtime(expanded))
        if session.tool == "claude" and expanded.endswith(".jsonl"):
            titles, session.cwd, session.preview = _claude_meta(expanded)
            session.names = dedupe([titles["custom-title"], titles["ai-title"], titles["agent-name"]])
        return [session], "path"

    scheme = re.match(r"([a-z][a-z0-9+.-]*)://", ref, re.I)
    if scheme:
        ids = UUID_RE.findall(ref)
        if not ids:
            raise ReaderError("no session id found in link: " + ref)
        hinted = SCHEME_TOOL.get(scheme.group(1).lower())
        if hinted and not tool:
            tools = (hinted,)
        ref = ids[-1]

    local = re.fullmatch(r"local_(%s)" % UUID_RE.pattern, ref, re.I)
    if local:
        return claude_by_desktop_id(ref.lower()), "id"

    if UUID_RE.fullmatch(ref):
        return all_sessions(tools, ref.lower(), include_subagents), "id"

    if ID_PREFIX_RE.fullmatch(ref):
        found = all_sessions(tools, ref.lower(), include_subagents)
        if found:
            return found, "id-prefix"

    wanted = norm(ref)
    sessions = all_sessions(tools, "", include_subagents)
    exact = [s for s in sessions if s.matches(wanted, True)]
    if exact:
        return exact, "name"
    return [s for s in sessions if s.matches(wanted, False)], "name-substring"


def resolve_one(ref, tool="", include_subagents=False):
    sessions, how = resolve(ref, tool, include_subagents)
    if not sessions:
        raise ReaderError(
            'no session matches "%s". Try `list --query <part of the name>`, or pass --tool.' % ref,
            EXIT_NOT_FOUND,
        )
    if len(sessions) > 1:
        sessions.sort(key=newest_first)
        raise ReaderError(
            '%d sessions match "%s" (%s). Pick one and pass its id:\n%s'
            % (len(sessions), ref, how, format_table(sessions[:30])),
            EXIT_AMBIGUOUS,
        )
    session = sessions[0]
    if session.tool == "codex":
        located = codex_locate(session.id, session.path)
        if not located:
            raise ReaderError("Codex thread %s is indexed but its rollout file is missing" % session.id, EXIT_NOT_FOUND)
        session.path = located
    return session


def newest_first(session):
    return (-session.updated, session.tool, session.id)


def format_table(sessions):
    lines = []
    for s in sessions:
        cells = [s.tool, s.id, epoch_time(s.updated), one_line(s.title, 70)]
        if s.cwd:
            cells.append(s.cwd)
        if s.note:
            cells.append("[%s]" % s.note)
        lines.append("  ".join(cells))
    return "\n".join(lines)


# --------------------------------------------------------------------------
# Transcript parsing: each format becomes a flat list of events.


@dataclass
class Ev:
    kind: str  # user | assistant | thinking | call | result | note
    text: str = ""
    ts: str = ""
    name: str = ""  # tool name, for calls
    call_id: str = ""
    size: int = 0  # full length of a result, kept even when its text is not
    level: int = 0  # lowest detail level that shows it: 0 dialogue, 1 tools, 2 full
    raw: str = ""  # complete call input, kept at full detail only


SALIENT_KEYS = (
    "command", "commandline", "cmd", "file_path", "path", "absolutepath", "targetfile",
    "pattern", "query", "url", "prompt", "description", "skill", "message",
)


def summarize_input(value):
    """One line that identifies a tool call: its most telling argument."""
    if isinstance(value, str):
        try:
            parsed = json.loads(value)
        except ValueError:
            return one_line(value, CALL_SUMMARY)
        value = parsed
    if isinstance(value, dict):
        lowered = {str(k).lower(): v for k, v in value.items()}
        for key in SALIENT_KEYS:
            picked = lowered.get(key)
            if picked in (None, "", [], {}):
                continue
            if isinstance(picked, list):
                # ["bash", "-lc", "<script>"] -> the script
                picked = picked[-1] if len(picked) == 3 and picked[1] in ("-lc", "-c") else " ".join(map(str, picked))
            if isinstance(picked, dict):
                return summarize_input(picked)
            return one_line(str(picked), CALL_SUMMARY)
    return one_line(json.dumps(value, ensure_ascii=False), CALL_SUMMARY)


def raw_input(value, detail):
    if detail != "full":
        return ""
    return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, indent=2)


def flatten_content(content):
    """Text of a content value that may be a string or a list of typed blocks."""
    if isinstance(content, str):
        return content
    parts = []
    for block in content or []:
        if isinstance(block, str):
            parts.append(block)
        elif isinstance(block, dict):
            text = block.get("text")
            if isinstance(text, str):
                parts.append(text)
            elif "image" in str(block.get("type", "")):
                parts.append("[image]")
            elif block.get("type") == "tool_reference":
                parts.append("[tool: %s]" % block.get("tool_name", "?"))
    return "\n".join(parts)


def result_event(text, call_id, ts, detail):
    kept = text if detail == "full" else text[: RESULT_EXCERPT + 1] if detail == "tools" else ""
    return Ev("result", kept, ts, call_id=call_id, size=len(text), level=1)


# ---- Claude Code

CLAUDE_HARNESS_PREFIXES = (
    "<task-notification", "<local-command-stdout>", "<local-command-stderr>", "<local-command-caveat>",
    "<bash-stdout>", "<bash-stderr>", "<system-reminder>",
)
REMINDER_RE = re.compile(r"<system-reminder>.*?</system-reminder>\s*", re.S)


def _claude_user_text(text, is_meta, ts, detail):
    stripped = text.lstrip()
    if stripped.startswith("[Request interrupted"):
        return Ev("note", stripped, ts)
    if is_meta:
        return Ev("note", text, ts, level=2)
    if stripped.startswith(CLAUDE_HARNESS_PREFIXES):
        return Ev("note", text if detail == "full" else one_line(text, 300), ts, level=1)
    if stripped.startswith(("<command-name>", "<command-message>")):
        name = re.search(r"<command-name>(.*?)</command-name>", text, re.S)
        args = re.search(r"<command-args>(.*?)</command-args>", text, re.S)
        if name:
            text = (name.group(1).strip() + " " + (args.group(1).strip() if args else "")).strip()
    if detail != "full":
        text = REMINDER_RE.sub("", text).strip()
    return Ev("user", text, ts) if text else None


def parse_claude(path, detail):
    events = []
    for record in iter_json_lines(path):
        kind = record.get("type")
        if kind not in ("user", "assistant") or record.get("isSidechain"):
            continue
        ts = record.get("timestamp", "")
        content = (record.get("message") or {}).get("content")
        if kind == "assistant":
            for block in content if isinstance(content, list) else [{"type": "text", "text": content or ""}]:
                btype = block.get("type")
                if btype == "text" and block.get("text", "").strip():
                    events.append(Ev("assistant", block["text"], ts))
                elif btype == "thinking" and block.get("thinking", "").strip() and detail == "full":
                    events.append(Ev("thinking", block["thinking"], ts, level=2))
                elif btype in ("tool_use", "server_tool_use"):
                    events.append(
                        Ev("call", summarize_input(block.get("input")), ts, block.get("name", "?"),
                           block.get("id", ""), raw=raw_input(block.get("input"), detail))
                    )
            continue
        if record.get("isCompactSummary"):
            summary = flatten_content(content)
            events.append(Ev("note", "context compacted here; earlier turns above remain in this transcript", ts))
            if detail == "full":
                events.append(Ev("note", summary, ts, level=2))
            continue
        blocks = [{"type": "text", "text": content}] if isinstance(content, str) else content or []
        for block in blocks:
            btype = block.get("type")
            if btype == "text":
                event = _claude_user_text(block.get("text", ""), record.get("isMeta"), ts, detail)
                if event:
                    events.append(event)
            elif btype == "tool_result":
                events.append(result_event(flatten_content(block.get("content")), block.get("tool_use_id", ""), ts, detail))
            elif btype == "image":
                events.append(Ev("user", "[image]", ts))
    return events


# ---- Codex

# Context the client injects as role=user messages. Real user text starts
# with a lowercase snake_case tag far less often than these do.
CODEX_INJECTED_RE = re.compile(r"\s*(<[a-z][a-z0-9_]*[\s>]|# AGENTS\.md instructions)")
CODEX_NOTABLE_TAGS = ("<turn_aborted>", "<subagent_notification")
CODEX_CALL_TYPES = ("function_call", "custom_tool_call", "local_shell_call", "web_search_call", "tool_search_call")


def _codex_output_text(output):
    if isinstance(output, (list, dict)):
        return flatten_content(output) if isinstance(output, list) else json.dumps(output, ensure_ascii=False)
    if isinstance(output, str) and output.startswith("{"):
        try:
            parsed = json.loads(output)
        except ValueError:
            return output
        if isinstance(parsed, dict) and isinstance(parsed.get("output"), str):
            return parsed["output"]
    return output or ""


def parse_codex(path, detail):
    events = []
    for record in iter_json_lines(path):
        kind = record.get("type")
        ts = record.get("timestamp", "")
        payload = record.get("payload") or {}
        ptype = payload.get("type")
        if kind == "compacted":
            events.append(Ev("note", "context compacted here; earlier turns above remain in this transcript", ts))
        elif kind == "event_msg" and ptype == "turn_aborted":
            events.append(Ev("note", "turn aborted (%s)" % payload.get("reason", "interrupted"), ts))
        if kind != "response_item":
            continue
        if ptype == "message":
            role = payload.get("role")
            text = flatten_content(payload.get("content"))
            if not text.strip():
                continue
            if role == "assistant":
                events.append(Ev("assistant", text, ts))
            elif role == "user":
                if CODEX_INJECTED_RE.match(text):
                    notable = text.lstrip().startswith(CODEX_NOTABLE_TAGS)
                    events.append(
                        Ev("note", text if detail == "full" else one_line(text, 300), ts, level=1 if notable else 2)
                    )
                else:
                    events.append(Ev("user", text, ts))
            elif detail == "full":
                events.append(Ev("note", "[%s] %s" % (role, text), ts, level=2))
        elif ptype == "agent_message":
            text = flatten_content(payload.get("content")) or str(payload.get("message") or payload.get("text") or "")
            if text.strip():
                events.append(Ev("note", "agent message: " + (text if detail == "full" else one_line(text, 300)), ts, level=1))
        elif ptype == "reasoning" and detail == "full":
            text = flatten_content(payload.get("summary")) or flatten_content(payload.get("content"))
            if text.strip():
                events.append(Ev("thinking", text, ts, level=2))
        elif ptype in CODEX_CALL_TYPES:
            if ptype == "function_call":
                name, value = payload.get("name", "?"), payload.get("arguments")
            elif ptype == "custom_tool_call":
                name, value = payload.get("name", "?"), payload.get("input")
            elif ptype == "local_shell_call":
                name, value = "shell", payload.get("action")
            else:
                name, value = ptype[: -len("_call")], payload.get("action") or payload.get("arguments") or payload
            events.append(
                Ev("call", summarize_input(value), ts, name, payload.get("call_id", ""), raw=raw_input(value, detail))
            )
        elif ptype and ptype.endswith("_output"):
            events.append(result_event(_codex_output_text(payload.get("output")), payload.get("call_id", ""), ts, detail))
    return events


# ---- Antigravity


def parse_antigravity(path, detail):
    events, pending = [], []
    for record in iter_json_lines(path):
        kind = record.get("type")
        ts = record.get("created_at", "")
        content = record.get("content") or ""
        if kind == "USER_INPUT":
            pending = []
            text = content
            wrapped = re.search(r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>", content, re.S)
            if wrapped and detail != "full":
                text = wrapped.group(1)
                # The metadata block holds what @[Quote]-style mentions and uploads refer to.
                meta = re.search(r"<ADDITIONAL_METADATA>\s*(.*?)\s*</ADDITIONAL_METADATA>", content, re.S)
                extra = re.sub(r"\AThe current local time is:[^\n]*\n*", "", meta.group(1)).strip() if meta else ""
                if extra:
                    text += "\n\n[attached context]\n" + extra
            if record.get("media"):
                text += "\n[media attached]"
            events.append(Ev("user", text, ts))
        elif kind == "PLANNER_RESPONSE":
            pending = []
            if record.get("thinking") and detail == "full":
                events.append(Ev("thinking", record["thinking"], ts, level=2))
            if content.strip():
                events.append(Ev("assistant", content, ts))
            for position, call in enumerate(record.get("tool_calls") or []):
                call_id = "step%s-%d" % (record.get("step_index"), position)
                pending.append(call_id)
                events.append(
                    Ev("call", summarize_input(call.get("args")), ts, call.get("name", "?"), call_id,
                       raw=raw_input(call.get("args"), detail))
                )
        elif kind == "GENERIC":
            # Tool results carry no call id; they follow their calls in order.
            call_id = pending.pop(0) if pending else ""
            if record.get("error"):
                content += "\n[error] %s" % record["error"]
            events.append(result_event(content, call_id, ts, detail))
        elif content.strip():
            events.append(Ev("note", content if detail == "full" else one_line(content, 300), ts, level=1))
    return events


PARSERS = {"claude": parse_claude, "codex": parse_codex, "antigravity": parse_antigravity}


# --------------------------------------------------------------------------
# Rendering


def split_turns(events):
    """Turn 0 holds anything before the first user message; a new turn starts
    at each user message that follows assistant activity."""
    turns = [[]]
    for event in events:
        if event.kind == "user" and (len(turns) == 1 or any(e.kind != "user" and e.kind != "note" for e in turns[-1])):
            turns.append([])
        turns[-1].append(event)
    return turns


def fence(text, indent=""):
    longest = max((len(run) for run in re.findall(r"`+", text)), default=0)
    ticks = "`" * max(3, longest + 1)
    body = "\n".join(indent + line for line in text.split("\n"))
    return "%s%s\n%s\n%s%s" % (indent, ticks, body, indent, ticks)


def render_turn(number, events, detail, results, called):
    level = DETAIL_LEVEL[detail]
    blocks = []  # (kind, text); adjacent "call" blocks join without a blank line
    role = None
    for event in events:
        if event.level > level:
            continue
        if event.kind == "result":
            if event.call_id in called or level == 0:
                continue
            body = event.text[:RESULT_EXCERPT] if detail == "tools" else event.text
            blocks.append(("text", "← tool result (%s chars)\n\n%s" % (format(event.size, ","), fence(body))))
            continue
        if event.kind == "note":
            blocks.append(("text", "> [note] " + event.text.replace("\n", "\n> ")))
            continue
        wanted = "User" if event.kind == "user" else "Assistant"
        if wanted != role:
            role = wanted
            blocks.append(("text", "### " + role))
        if event.kind == "thinking":
            blocks.append(("text", "> [thinking] " + event.text.strip().replace("\n", "\n> ")))
        elif event.kind == "call":
            line = "- → %s: %s" % (event.name, event.text)
            result = results.get(event.call_id) if event.call_id else None
            if level == 0:
                if result is not None:
                    line += "  (output %s chars, not shown)" % format(result.size, ",")
                blocks.append(("call", line))
                continue
            if event.raw and one_line(event.raw, 0) != event.text:
                line += "\n" + fence(event.raw, "  ")
            if result is not None and result.size:
                shown = result.text[:RESULT_EXCERPT] if detail == "tools" else result.text
                line += "\n" + fence(shown, "  ")
                if len(shown) < result.size:
                    line += "\n  … (%s of %s chars shown)" % (format(len(shown), ","), format(result.size, ","))
            blocks.append(("text", line))
        else:
            blocks.append(("text", event.text.strip("\n")))
    if not blocks:
        return ""
    stamp = local_time(next((e.ts for e in events if e.ts), ""))
    title = "## Turn %d" % number if number else "## Before the first user message"
    out = title + (" — " + stamp if stamp else "")
    previous = "text"
    for kind, text in blocks:
        out += ("\n" if kind == "call" and previous == "call" else "\n\n") + text
        previous = kind
    return out


def parse_turn_range(spec, total):
    match = re.fullmatch(r"(\d*)(-?)(\d*)", spec or "")
    if not match or not (match.group(1) or match.group(3)):
        raise ReaderError('--turns expects N, A-B, A- or -B (got "%s")' % spec)
    first = int(match.group(1)) if match.group(1) else 1
    last = int(match.group(3)) if match.group(3) else (total if match.group(2) else first)
    return max(first, 1), min(last, total)


def build_document(session, detail, turns_spec="", tail=0):
    events = PARSERS[session.tool](session.path, detail)
    results = {e.call_id: e for e in events if e.kind == "result" and e.call_id}
    called = {e.call_id for e in events if e.kind == "call" and e.call_id}
    turns = split_turns(events)
    total = len(turns) - 1
    first, last = 1, total
    if turns_spec:
        first, last = parse_turn_range(turns_spec, total)
    elif tail:
        first = max(1, total - tail + 1)
    whole = not turns_spec and not tail

    header = ["# " + session.title, ""]
    header.append("- tool: " + TOOL_LABEL[session.tool])
    header.append("- id: " + session.id + (" (desktop: %s)" % session.note if session.tool == "claude" and session.note else ""))
    if len(session.names) > 1:
        header.append("- also known as: " + " / ".join(one_line(n, 80) for n in session.names[1:]))
    if session.cwd:
        header.append("- cwd: " + session.cwd)
    if session.updated:
        header.append("- updated: " + epoch_time(session.updated))
    header.append("- source: " + session.path)
    shown = "all %d" % total if whole else "%d-%d of %d" % (first, last, total)
    header.append("- turns: %s · detail: %s" % (shown, detail))

    sections = []  # (turn number, text, preview)
    for number in range(0 if whole else first, last + 1):
        text = render_turn(number, turns[number], detail, results, called)
        if not text:
            continue
        preview = next((one_line(e.text, 70) for e in turns[number] if e.kind == "user"), "")
        stamp = local_time(next((e.ts for e in turns[number] if e.ts), ""))
        sections.append((number, text, preview, stamp))
    return "\n".join(header), sections


def assemble(header, sections):
    """Join the document and record each turn's line span for the index."""
    parts, index = [header], []
    line = header.count("\n") + 1
    for number, text, preview, stamp in sections:
        start = line + 2  # one blank line between sections
        end = start + text.count("\n")
        index.append("- Turn %d · L%d-L%d · %s chars · %s · %s" % (number, start, end, format(len(text), ","), stamp, preview))
        parts.append(text)
        line = end
    return "\n\n".join(parts) + "\n", index


# --------------------------------------------------------------------------
# Commands


def cmd_show(args):
    session = resolve_one(args.ref, args.tool, args.all)
    header, sections = build_document(session, args.detail, args.turns, args.tail)
    document, index = assemble(header, sections)
    if not args.out and (args.stdout or len(document) <= args.inline_limit):
        sys.stdout.write(document)
        return 0

    out = args.out
    if not out:
        suffix = ("-turns" + args.turns) if args.turns else ("-tail%d" % args.tail if args.tail else "")
        folder = os.path.join(tempfile.gettempdir(), "session-reader")
        out = os.path.join(folder, "%s-%s-%s%s.md" % (session.tool, session.id[:8], args.detail, suffix))
    try:
        os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
        with open(out, "w", encoding="utf-8") as handle:
            handle.write(document)
        where = "Full transcript (%s chars, %d lines) written to:\n%s" % (
            format(len(document), ","), document.count("\n"), os.path.abspath(out))
    except OSError as exc:
        where = "Could not write the transcript to %s (%s). Pass --out <writable path>." % (out, exc)
    print(header)
    print()
    print(where)
    print()
    print("Read the file by line range using the index below, or re-run with --turns A-B / --tail N")
    print("to print a slice here. --detail tools|full adds tool output.")
    print()
    print("## Index")
    if len(index) > 2 * INDEX_EDGE:
        hidden = len(index) - 2 * INDEX_EDGE
        index = index[:INDEX_EDGE] + ["- … %d turns not listed; every turn starts with a `## Turn N` line in the file" % hidden] + index[-INDEX_EDGE:]
    print("\n".join(index))
    return 0


def cmd_resolve(args):
    sessions, how = resolve(args.ref, args.tool, args.all)
    sessions.sort(key=newest_first)
    for session in sessions:
        if session.tool == "codex":
            session.path = codex_locate(session.id, session.path) or session.path
    if args.json:
        print(json.dumps({"matched_by": how, "sessions": [s.as_dict() for s in sessions]}, ensure_ascii=False, indent=2))
    elif sessions:
        print("matched by %s: %d" % (how, len(sessions)))
        print(format_table(sessions))
        if len(sessions) == 1:
            print("path: " + sessions[0].path)
    else:
        print('no session matches "%s"' % args.ref)
    return 0 if len(sessions) == 1 else EXIT_AMBIGUOUS if sessions else EXIT_NOT_FOUND


def cmd_list(args):
    sessions = all_sessions((args.tool,) if args.tool else TOOLS, "", args.all)
    if args.query:
        wanted = norm(args.query)
        sessions = [s for s in sessions if s.matches(wanted, False)]
    if args.cwd:
        wanted = args.cwd.casefold()
        sessions = [s for s in sessions if wanted in s.cwd.casefold()]
    if args.since:
        try:
            since = time.mktime(time.strptime(args.since, "%Y-%m-%d"))
        except ValueError:
            raise ReaderError("--since expects YYYY-MM-DD")
        sessions = [s for s in sessions if s.updated >= since]
    sessions.sort(key=newest_first)
    total = len(sessions)
    sessions = sessions[: args.limit] if args.limit else sessions
    if args.json:
        print(json.dumps([s.as_dict() for s in sessions], ensure_ascii=False, indent=2))
    else:
        print(format_table(sessions) if sessions else "no sessions match")
        if total > len(sessions):
            print("… %d more (raise --limit, or narrow with --query/--cwd/--since/--tool)" % (total - len(sessions)))
    return 0


def build_parser():
    parser = argparse.ArgumentParser(
        prog="session_reader.py",
        description="Read local Claude Code, Codex and Antigravity sessions as Markdown. "
        "A bare reference with no subcommand is treated as `show`.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    def common(p):
        p.add_argument("--tool", choices=TOOLS, default="", help="limit the search to one tool")
        p.add_argument("--all", action="store_true", help="include Codex subagent threads in name searches and lists")

    show = sub.add_parser("show", help="print a session transcript")
    show.add_argument("ref", help="session id, local_<id>, deep link, transcript path, or session name")
    common(show)
    show.add_argument("--detail", choices=tuple(DETAIL_LEVEL), default="dialogue",
                      help="dialogue: messages and one line per tool call (default); "
                           "tools: adds an excerpt of each tool output; full: everything, including thinking")
    show.add_argument("--turns", default="", help="only turns N, A-B, A- or -B")
    show.add_argument("--tail", type=int, default=0, help="only the last N turns")
    show.add_argument("--out", default="", help="write the transcript to this file and print an index")
    show.add_argument("--stdout", action="store_true", help="print everything even when it is long")
    show.add_argument("--inline-limit", type=int, default=INLINE_LIMIT,
                      help="longer transcripts go to a file instead of stdout (default %d chars)" % INLINE_LIMIT)
    show.set_defaults(func=cmd_show)

    res = sub.add_parser("resolve", help="show which session(s) a reference matches, without the transcript")
    res.add_argument("ref")
    common(res)
    res.add_argument("--json", action="store_true")
    res.set_defaults(func=cmd_resolve)

    lst = sub.add_parser("list", help="list recent sessions")
    common(lst)
    lst.add_argument("--query", default="", help="substring of the session name")
    lst.add_argument("--cwd", default="", help="substring of the working directory")
    lst.add_argument("--since", default="", help="updated on or after YYYY-MM-DD")
    lst.add_argument("--limit", type=int, default=20)
    lst.add_argument("--json", action="store_true")
    lst.set_defaults(func=cmd_list)
    return parser


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] not in ("show", "resolve", "list", "-h", "--help"):
        argv.insert(0, "show")
    args = build_parser().parse_args(argv)
    try:
        return args.func(args)
    except ReaderError as exc:
        print(str(exc), file=sys.stderr)
        return exc.code
    except BrokenPipeError:
        return 0


if __name__ == "__main__":
    sys.exit(main())
