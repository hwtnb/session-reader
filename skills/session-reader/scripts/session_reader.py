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
import contextlib
import datetime
import errno
import io
import json
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import unicodedata
import urllib.parse
from collections import Counter
from dataclasses import dataclass, field
from typing import Literal

TOOLS = ("claude", "codex", "antigravity")
TOOL_LABEL = {"claude": "Claude Code", "codex": "Codex", "antigravity": "Antigravity"}
UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.I)
ID_PREFIX_RE = re.compile(r"[0-9a-f]{8}(-[0-9a-f-]*)?", re.I)
SCHEME_TOOL = {"codex": "codex", "claude": "claude", "antigravity": "antigravity", "gemini": "antigravity"}

EXIT_ERROR, EXIT_AMBIGUOUS, EXIT_NOT_FOUND = 1, 2, 3
DETAIL_LEVEL = {"final": 0, "messages": 0, "dialogue": 0, "tools": 1, "full": 2}
RESULT_EXCERPT = 600
CALL_SUMMARY = 200
VERSION = "0.5.0"  # keep in step with Cargo.toml
INLINE_LIMIT = 20000
INDEX_EDGE = 40  # index entries printed from each end of a very long session


class ReaderError(Exception):
    def __init__(self, message, code=EXIT_ERROR):
        super().__init__(message)
        self.code = code


def write(stream, text):
    """Write a text at once and return the error, if any."""
    try:
        print(text, end="", file=stream, flush=True)
    except OSError as exc:
        # Otherwise Python tries once more, and complains, when it exits.
        os.dup2(os.open(os.devnull, os.O_WRONLY), stream.fileno())
        return exc


def complain(message):
    write(sys.stderr, message + "\n")


def warn(message):
    complain("session-reader: " + message)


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


def damaged(path):
    return ReaderError("cannot decompress %s; the file may be damaged" % path)


UNREADABLE = []  # folders a search could not enter and files it could not open; turns "not found" into an error


def is_file(path):
    """os.path.isfile, except that a folder that may not be entered is remembered."""
    try:
        return stat.S_ISREG(os.stat(path).st_mode)
    except PermissionError:
        UNREADABLE.append(os.path.dirname(path))
    except (OSError, ValueError):
        pass
    return False


def identity(path):
    """What two paths of one file have in common, hard links included."""
    try:
        found = os.stat(path)
    except (OSError, ValueError):
        return None
    return found.st_dev, found.st_ino


def wildcard(pattern, name):
    """fnmatch restricted to `*`. As in a shell, a leading dot must be matched
    by a literal dot in the pattern."""
    if name.startswith(".") and not pattern.startswith("."):
        return False
    first, *parts = pattern.split("*")
    if not name.startswith(first):
        return False
    rest = name[len(first):]
    if not parts:
        return not rest
    last = parts.pop()
    for part in parts:
        found = rest.find(part)
        if found < 0:
            return False
        rest = rest[found + len(part):]
    return rest.endswith(last)


def glob_paths(base, segments):
    """Paths under `base` whose components match `segments` in turn. Unlike
    glob.glob, a folder that may not be listed is remembered, not ignored."""
    if not segments:
        return [base]
    segment, rest = segments[0], segments[1:]
    if "*" not in segment:
        path = os.path.join(base, segment)
        return glob_paths(path, rest) if os.path.lexists(path) else []
    try:
        names = os.listdir(base)
    except PermissionError:
        UNREADABLE.append(base)
        return []
    except OSError:
        return []
    found = []
    for name in names:
        if wildcard(segment, name):
            found.extend(glob_paths(os.path.join(base, name), rest))
    return found


def is_link(path):
    """Whether a path is a symlink or, on Windows, a junction."""
    try:
        tag = getattr(os.lstat(path), "st_reparse_tag", 0)
    except OSError:
        return False
    return os.path.islink(path) or tag == 0xA0000003  # IO_REPARSE_TAG_MOUNT_POINT


def unpack_frames(path, new_decompressor):
    """Decompress every frame of a .zst file. Each must be complete: a file
    cut short can end in the middle of one."""
    with open(path, "rb") as handle:
        rest = handle.read()
    out = []
    try:
        while rest or not out:
            frame = new_decompressor()
            out.append(frame.decompress(rest))
            if not frame.eof:
                raise damaged(path)
            rest = frame.unused_data
    except ReaderError:
        raise
    except Exception:  # the decompressor's own error types
        raise damaged(path)
    return b"".join(out)


def open_text(path):
    """Open a transcript for line iteration, decompressing .zst when needed."""
    if not path.endswith(".zst"):
        return open(path, "r", encoding="utf-8", errors="replace")
    new_decompressor = None
    try:
        from compression import zstd  # Python 3.14+

        new_decompressor = zstd.ZstdDecompressor
    except ImportError:
        try:
            import zstandard

            # Older versions cannot tell a complete frame from a cut one.
            if hasattr(zstandard.ZstdDecompressor().decompressobj(), "unused_data"):
                new_decompressor = zstandard.ZstdDecompressor().decompressobj
        except ImportError:
            pass
    exe = shutil.which("zstd")
    if new_decompressor:
        data = unpack_frames(path, new_decompressor)
    elif exe:
        # Read to the end before using any of it: a damaged file fails only at the end.
        done = subprocess.run([exe, "-dc", path], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if done.returncode != 0:
            raise damaged(path)
        data = done.stdout
    else:
        raise ReaderError(
            "%s is zstd-compressed; reading it needs Python 3.14+, the zstandard module, "
            "or the zstd command on PATH" % path
        )
    return io.TextIOWrapper(io.BytesIO(data), encoding="utf-8", errors="replace")


def open_db(path):
    """Open SQLite read-only. Falls back to immutable mode, which a WAL database
    needs when its directory is not writable (sandboxes)."""
    last = None
    for mode in ("mode=ro", "immutable=1"):
        con = None
        try:
            con = sqlite3.connect("file:%s?%s" % (urllib.parse.quote(path), mode), uri=True, timeout=2)
            con.execute("select count(*) from sqlite_master").fetchone()
            return con, None
        except sqlite3.Error as exc:
            last = exc
            if con is not None:
                con.close()
    return None, "cannot open %s (%s); falling back to file scan" % (path, last)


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
        lines = iter(handle)
        while True:
            try:
                line = next(lines)
            except StopIteration:
                return
            except OSError as exc:
                exc.filename = exc.filename or path
                raise
            line = line.strip()
            if not line:
                continue
            value = load_record(line)
            if value is not None:
                yield value


def norm(text):
    """Key for name comparison: NFKC, full case folding, single spaces."""
    # Lower, upper, lower folds case fully (ß, ẞ and SS all meet) with only
    # what the Rust port has too. It would also merge the dotless ı with i,
    # and lower() makes the sigma that ends a word a different one.
    parts = unicodedata.normalize("NFKC", text or "").split("ı")
    folded = "ı".join(part.lower().upper().lower() for part in parts)
    return " ".join(folded.replace("ς", "σ").split())


def one_line(text, limit):
    text = " ".join((text or "").split())
    if limit and len(text) > limit:
        return text[: limit - 1] + "…"
    return text


def local_time(stamp):
    """ISO-8601 UTC timestamp -> local 'YYYY-MM-DD HH:MM'."""
    match = re.match(r"([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{2}):([0-9]{2}):([0-9]{2})", stamp or "")
    try:
        parts = datetime.datetime(*map(int, match.groups())).timetuple() if match else None
    except ValueError:  # no such date or time
        parts = None
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(calendar.timegm(parts))) if parts else ""


def local_midnight(date):
    """Local midnight of 'YYYY-MM-DD' in nanoseconds.

    The month and the day may be one digit, and such a day may be padded with
    a space, as `date +%e` prints it.
    """
    match = re.fullmatch(r"([0-9]{4})-([0-9]{1,2})-([0-9]{1,2}| [0-9])", date.strip(" \t\n\f\r"))
    try:
        day = datetime.date(*map(int, match.groups())) if match else None
    except ValueError:  # no such date
        day = None
    if not day:
        raise ReaderError("--since expects YYYY-MM-DD")
    try:
        return int(time.mktime(day.timetuple())) * SECOND
    except (OverflowError, OSError):  # further from today than this system counts
        return float("inf") if day > datetime.date.today() else float("-inf")


def first_stamp(events):
    """The local time of the first event that has a readable one."""
    return next(filter(None, (local_time(event.ts) for event in events)), "")


SECOND = 10**9  # times are kept in nanoseconds, as files have them


def epoch_time(epoch):
    return time.strftime("%Y-%m-%d %H:%M", time.localtime(epoch // SECOND)) if epoch else ""


def as_time(seconds):
    """Seconds, as a database has them, in nanoseconds; 0 when they are none."""
    if isinstance(seconds, str):
        try:
            seconds = float(seconds)
        except ValueError:
            return 0
    if not isinstance(seconds, (int, float)) or seconds != seconds:
        return 0
    limit = 2**63
    if isinstance(seconds, float):
        seconds = int(max(-float(limit), min(float(limit), seconds * 1e9)))
    else:
        seconds *= SECOND
    return max(-limit, min(limit - 1, seconds))


def modified(path):
    """When the file was last written, or 0 when that cannot be asked."""
    try:
        return os.stat(path).st_mtime_ns
    except OSError:
        return 0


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
    updated: int = 0  # nanoseconds
    note: str = ""
    preview: str = ""  # start of the first user message; matched like a name, shown only as a fallback title
    other_cwds: list = field(default_factory=list)  # earlier working directories, matched by --cwd
    cwd_unavailable: bool = False  # a --cwd miss is inconclusive when working-directory metadata is missing

    def in_cwd(self, wanted):
        return any(wanted in cwd.lower() for cwd in [self.cwd] + self.other_cwds)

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


CLAUDE_TITLE_FILE = "custom-title.json"


def claude_logs(id_prefix=""):
    return glob_paths(os.path.join(claude_root(), "projects"), ["*", (id_prefix or "") + "*.jsonl"])


def claude_title_file(log):
    return os.path.join(log[:-6], CLAUDE_TITLE_FILE)


def claude_desktop_records():
    return glob_paths(os.path.join(claude_desktop_root(), "claude-code-sessions"), ["*", "*", "local_*.json"])


def claude_desktop_index(lookup_id=None):
    """Object records for CLI metadata, and the last record for an explicit desktop ID."""
    index, incomplete, found = {}, False, None
    for path in claude_desktop_records():
        try:
            with open(path, encoding="utf-8") as handle:
                record = json.load(handle)
        except (OSError, ValueError):
            incomplete = True
            continue
        local_id = os.path.basename(path)[:-5]
        if isinstance(record, dict):
            local_id = record.get("sessionId") or local_id
            index[local_id] = record
        else:
            incomplete = True
            record = {}
        if local_id == lookup_id:
            found = record
    return index, incomplete, found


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
    sidecar = claude_title_file(path)
    if os.path.isfile(sidecar):
        try:
            with open(sidecar, encoding="utf-8") as handle:
                titles["custom-title"] = json.load(handle).get("customTitle") or titles["custom-title"]
        except (OSError, ValueError):
            pass
    return titles, cwd, preview


def claude_sessions(id_prefix="", desktop=None):
    records, incomplete, _ = claude_desktop_index() if desktop is None else desktop
    by_cli = {}
    for local_id, record in records.items():
        if record.get("cliSessionId"):
            by_cli[record["cliSessionId"]] = (local_id, record)
    sessions = []
    for path in claude_logs(id_prefix):
        sid = os.path.basename(path)[:-6]
        cwd_unavailable = incomplete
        try:
            titles, cwd, preview = _claude_meta(path)
        except OSError as exc:
            cwd_unavailable = True
            # Still a session: reporting it lets the read fail with the real reason.
            # Its names are not known, though, so a search by name has not seen all there is.
            if isinstance(exc, PermissionError) and is_file(path):
                UNREADABLE.append(path)
            titles, cwd, preview = {"custom-title": "", "ai-title": "", "agent-name": ""}, "", ""
        updated = modified(path)
        local_id, record = by_cli.get(sid, ("", {}))
        names = dedupe([titles["custom-title"], record.get("title"), titles["ai-title"], titles["agent-name"]])
        # The transcript starts in the folder the session began in; the app records where it is now.
        cwds = dedupe([record.get("cwd"), cwd, record.get("originCwd")])
        sessions.append(
            Session("claude", sid, path, names, cwds[0] if cwds else "", updated, local_id, preview, cwds[1:], cwd_unavailable)
        )
    return sessions


def claude_by_desktop_id(local_id):
    desktop = claude_desktop_index(local_id)
    _, _, record = desktop
    if record is None:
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


def codex_indexes():
    return glob_paths(codex_root(), ["state_*.sqlite"])


def codex_names_file():
    return os.path.join(codex_root(), "session_index.jsonl")


def _codex_db():
    best, best_version = None, -1
    for path in codex_indexes():
        match = re.search(r"state_([0-9]+)\.sqlite$", path)
        if match and int(match.group(1)) > best_version:
            best, best_version = path, int(match.group(1))
    if best is None:
        return None, None
    try:
        if not stat.S_ISREG(os.stat(best).st_mode):
            return None, None
    except PermissionError:
        pass  # Let SQLite report the inaccessible target through the usual fallback.
    except (OSError, ValueError):
        return None, None
    return open_db(best)


def codex_rollout_folders(name):
    root = codex_root()
    return (
        (os.path.join(root, "sessions"), ["*", "*", "*", name]),
        (os.path.join(root, "archived_sessions"), [name]),
    )


def codex_log_ids(path):
    """(thread id, log id) of a rollout. A thread's first log is named after
    the thread; a log that continues or replaces it is <thread id>_<log id>."""
    ids = [found.lower() for found in UUID_RE.findall(os.path.basename(path))]
    return (ids[0], ids[-1]) if ids else ("", "")


def _codex_rollouts(name):
    """Rollout files whose name matches, in name order (which starts with the
    time), so a thread's newest log comes last. Keep its name even if the
    file is missing. Among existing copies, prefer the plain file, which
    is complete even while the compressed one is being written."""
    def rank(path):
        return (not is_file(path), path.endswith(".zst"), path)

    found = {}
    for base, segments in codex_rollout_folders(name):
        for path in glob_paths(base, segments):
            stem = re.sub(r"\.zst$", "", os.path.basename(path))
            if stem.endswith(".jsonl") and codex_log_ids(path)[0]:
                if stem not in found or rank(path) < rank(found[stem]):
                    found[stem] = path
    return [found[stem] for stem in sorted(found)]


def codex_find_log(log_id, thread_id=""):
    """Path of the log with this id (of this thread), wherever it is now."""
    for path in _codex_rollouts("rollout-*%s.jsonl*" % log_id):
        thread, log = codex_log_ids(path)
        if log == log_id and thread_id in ("", thread) and is_file(path):
            return path
    return ""


def codex_forms(recorded):
    """The names a recorded log may have now: the index keeps the original
    .jsonl path even after the file has been compressed to .jsonl.zst."""
    if not recorded:
        return []
    return [recorded, recorded + ".zst"] + ([recorded[:-4]] if recorded.endswith(".zst") else [])


def codex_locate(sid, recorded=""):
    """Where a thread's log is. The recorded path may be out of date, as the
    file can have been compressed or archived since. It also says which of a
    thread's logs is current: another one is not a substitute."""
    for path in codex_forms(recorded):
        if is_file(path):
            return path
    thread_id, log_id = codex_log_ids(recorded)
    if log_id:
        return codex_find_log(log_id, thread_id)
    logs = [path for path in _codex_rollouts("rollout-*-%s*" % sid) if codex_log_ids(path)[0] == sid]
    if not logs:
        return ""
    newest = codex_log_ids(logs[-1])
    return next((path for path in reversed(logs) if codex_log_ids(path) == newest and is_file(path)), "")


def locate(session):
    """Where a session's transcript is now, or "" when no file is there."""
    if session.tool == "codex":
        return codex_locate(session.id, session.path)
    return session.path if is_file(session.path) else ""


def _codex_from_files(id_prefix):
    names = {}
    index = codex_names_file()
    if os.path.isfile(index):
        try:
            for record in iter_json_lines(index):
                if record.get("id") and record.get("thread_name"):
                    names[record["id"]] = record["thread_name"]
        except OSError:
            pass  # names are optional
    newest = {}
    for path in _codex_rollouts("rollout-*-%s*" % (id_prefix or "")):
        sid = codex_log_ids(path)[0]
        if sid.startswith((id_prefix or "").lower()):
            newest[sid] = path
    return [
        Session("codex", sid, path, dedupe([names.get(sid)]), "", modified(path), cwd_unavailable=True)
        for sid, path in newest.items()
    ]


def codex_sessions(id_prefix="", include_subagents=False):
    con, warning = _codex_db()
    if con is None:
        return _codex_from_files(id_prefix), warning
    try:
        columns = {row[1] for row in con.execute("pragma table_info(threads)")}
        if not {"id", "rollout_path"} <= columns:
            raise sqlite3.Error("threads table has no id/rollout_path")

        def col(name, default="''"):
            return name if name in columns else default + " as " + name

        sql = "select id, rollout_path, %s, %s, %s, %s, %s, %s, %s, %s from threads" % (
            col("name"),
            col("title"),
            col("first_user_message"),
            col("cwd"),
            col("updated_at", "0"),
            col("archived", "0"),
            col("source"),
            col("updated_at_ms", "null"),
        )
        args = ()
        if id_prefix:
            sql += " where id like ?"
            args = (id_prefix.lower() + "%",)
        rows = con.execute(sql, args).fetchall()
    except sqlite3.Error as exc:
        return _codex_from_files(id_prefix), "Codex index query failed (%s); falling back to file scan" % exc
    finally:
        con.close()
    sessions = []
    for sid, rollout, name, title, first, cwd, updated, archived, source, updated_ms in rows:
        subagent = (source or "").startswith("{")
        if subagent and not include_subagents and not id_prefix:
            continue
        notes = [n for n, on in (("archived", archived), ("subagent", subagent)) if on]
        # An unnamed thread's title is just its first message.
        preview = one_line(first or title, 100)
        names = dedupe([name] + ([one_line(title, 100)] if one_line(title, 100) != preview else []))
        # Newer indexes also keep the time to the millisecond.
        if isinstance(updated_ms, int) and updated_ms:
            limit = 2**63
            updated = max(-limit, min(limit - 1, updated_ms * (SECOND // 1000)))
        else:
            updated = as_time(updated)
        sessions.append(Session("codex", sid, rollout or "", names, cwd or "", updated, ", ".join(notes), preview,
                                cwd_unavailable=not cwd))
    if id_prefix:
        # Threads the index has not caught up with still count, or a prefix
        # could look unique when it is not.
        indexed = {session.id for session in sessions}
        sessions += [found for found in _codex_from_files(id_prefix) if found.id not in indexed]
    return sessions, None


# ---- Antigravity


def _pbtxt_title(path):
    """title:"..." from a protobuf text file; non-ASCII bytes are octal-escaped."""
    try:
        with open(path, encoding="utf-8", errors="replace", newline="") as handle:
            # Rust's \s excludes the four separators that Python adds to Unicode whitespace.
            match = re.search(r'title:[^\S\x1c-\x1f]*"((?:[^"\\]|\\.)*)"', handle.read())
    except OSError:
        return ""
    if not match:
        return ""
    simple = {b"n": b"\n", b"t": b"\t", b"r": b"\r"}

    def unescape(found):
        octal, literal = found.groups()
        if octal is not None:
            return bytes([int(octal, 8) & 0xff])
        return simple.get(literal, literal)

    raw = re.sub(rb"\\(?:([0-7]{1,3})|(.))", unescape, match.group(1).encode("utf-8"))
    return raw.decode("utf-8", errors="replace")


def antigravity_summaries_file():
    return os.path.join(antigravity_root(), "conversation_summaries.db")


def antigravity_folders(id_prefix=""):
    return glob_paths(os.path.join(antigravity_root(), "brain"), [(id_prefix or "") + "*"])


def antigravity_logs(folder):
    # transcript.jsonl is the same log with long fields truncated.
    logs = os.path.join(folder, ".system_generated", "logs")
    return [os.path.join(logs, name) for name in ("transcript_full.jsonl", "transcript.jsonl")]


def antigravity_sessions(id_prefix=""):
    root = antigravity_root()
    titles, workspaces = {}, {}
    path = antigravity_summaries_file()
    con, warning = open_db(path) if os.path.isfile(path) else (None, None)
    unavailable = con is None
    if con is not None:
        try:
            for cid, title, uris in con.execute(
                "select conversation_id, title, workspace_uris from conversation_summaries"
            ):
                titles[cid] = title or ""
                found = re.search(r"file://[^\s\",\]]+", uris or "")
                workspaces[cid] = urllib.parse.unquote(found.group(0)[7:]) if found else ""
        except sqlite3.Error as exc:
            unavailable = True
            warning = "Antigravity summaries query failed (%s)" % exc
        finally:
            con.close()
    sessions = []
    for folder in antigravity_folders(id_prefix):
        cid = os.path.basename(folder)
        path = next((p for p in antigravity_logs(folder) if is_file(p)), "")
        if not path:
            continue
        title = titles.get(cid) or _pbtxt_title(os.path.join(root, "annotations", cid + ".pbtxt"))
        sessions.append(
            Session("antigravity", cid, path, dedupe([title]), workspaces.get(cid, ""), modified(path),
                    cwd_unavailable=unavailable and not workspaces.get(cid))
        )
    return sessions, warning


# ---- What --out must not replace


def store_files():
    """(root, path) of the files read above, found by the same searches."""
    for path in claude_logs():
        yield claude_root(), path
        # Also tells where the session's own folder is, title or not.
        yield claude_root(), claude_title_file(path)
    for path in glob_paths(claude_root(), ["projects", "*", "*", "subagents", "*.jsonl"]):
        yield claude_root(), path
    for path in claude_desktop_records():
        yield claude_desktop_root(), path
    for base, segments in codex_rollout_folders("rollout-*.jsonl*"):
        for path in glob_paths(base, segments):
            yield codex_root(), path
    for recorded in codex_recorded():
        for path in codex_forms(recorded):
            yield codex_root(), path
    for path in codex_indexes() + [codex_names_file()]:
        yield codex_root(), path
    for folder in antigravity_folders():
        for path in antigravity_logs(folder):
            yield antigravity_root(), path
    for path in glob_paths(antigravity_root(), ["annotations", "*.pbtxt"]) + [antigravity_summaries_file()]:
        yield antigravity_root(), path


def codex_recorded():
    """Every rollout path in the index, which can be outside Codex's folder."""
    con, _ = _codex_db()
    if con is None:
        return []
    try:
        return [path for (path,) in con.execute("select rollout_path from threads") if isinstance(path, str)]
    except sqlite3.Error:
        return []
    finally:
        con.close()


def store_places():
    """Identities of the places --out must not write in: the tools' folders,
    and wherever their files are when a link or the index leads elsewhere. A
    link that leads to none of them protects nothing: a conversation's own
    files can link to any folder."""
    places = {identity(root) for root in (claude_root(), claude_desktop_root(), codex_root(), antigravity_root())}
    seen = set()
    for root, path in store_files():
        exists = is_file(path)
        if not path.startswith(os.path.join(root, "")):
            if exists:
                places.add(identity(path))
            continue
        # A title may be missing, but not the folder it would be in.
        if not exists and os.path.basename(path) != CLAUDE_TITLE_FILE:
            continue
        while len(path) > len(root) and path not in seen:
            seen.add(path)
            if is_link(path):
                places.add(identity(path))
            path = os.path.dirname(path)
    for database in codex_indexes() + [antigravity_summaries_file()]:
        for suffix in ("-wal", "-shm", "-journal"):  # SQLite's, beside the file itself
            places.add(identity(os.path.realpath(database) + suffix))
    return places - {None}


# ---- Resolution


@dataclass
class DiscoveredSessions:
    sessions: list = field(default_factory=list)
    codex_warning: str | None = None
    summaries_warning: str | None = None


def discover_sessions(tools, id_prefix="", include_subagents=False):
    found = DiscoveredSessions()
    if "claude" in tools:
        found.sessions.extend(claude_sessions(id_prefix))
    if "codex" in tools:
        sessions, found.codex_warning = codex_sessions(id_prefix, include_subagents)
        found.sessions.extend(sessions)
    if "antigravity" in tools:
        sessions, found.summaries_warning = antigravity_sessions(id_prefix)
        found.sessions.extend(sessions)
    return found


def all_sessions(tools, id_prefix="", include_subagents=False):
    found = discover_sessions(tools, id_prefix, include_subagents)
    for warning in (found.codex_warning, found.summaries_warning):
        if warning:
            warn(warning)
    return found.sessions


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
    if is_file(expanded):
        ids = UUID_RE.findall(os.path.basename(expanded))
        sid = ids[-1].lower() if ids else os.path.basename(expanded)
        session = Session(tool or sniff_tool(expanded), sid, expanded, [], "", modified(expanded))
        if session.tool == "codex" and ids:
            session.id = codex_log_ids(expanded)[0]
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
        # Only Claude has such ids, so another --tool finds nothing.
        return (claude_by_desktop_id(ref.lower()) if "claude" in tools else []), "id"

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


def raise_if_unreadable(since=0):
    """Nothing matched, but part of the store could not be searched: say so,
    because the fix is access, not a different reference. `since` is the
    length UNREADABLE had before the search in question."""
    if UNREADABLE[since:]:
        raise ReaderError("cannot read %s; check that this process may read it" % min(UNREADABLE[since:]))


def resolve_one(ref, tool="", include_subagents=False):
    sessions, how = resolve(ref, tool, include_subagents)
    if not sessions:
        raise_if_unreadable()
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
    session.path = located_path(session)
    return session


def located_path(session):
    mark = len(UNREADABLE)
    located = locate(session)
    if not located:
        raise_if_unreadable(mark)
        raise ReaderError(
            "%s session %s is listed but its transcript file is missing" % (TOOL_LABEL[session.tool], session.id),
            EXIT_NOT_FOUND,
        )
    return located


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
    level: int = 0  # visibility: 0 final/messages/dialogue, 1 tools, 2 full
    raw: str = ""  # complete call input, kept at full detail only
    exit_code: object = None  # of a result, when the transcript records one


@dataclass(frozen=True)
class HistoryEntry:
    kind: Literal["follows", "continues", "warning"]
    text: str

    @classmethod
    def gap(cls, reason):
        return cls("warning", "earlier history is incomplete: " + reason)


@dataclass
class Conversation:
    events: list
    sources: list  # every file it was read from
    history: list[HistoryEntry] = field(default_factory=list)

    @property
    def warnings(self):
        return [entry.text for entry in self.history if entry.kind == "warning"]


# The formats are private and change, so a value may be of any type. One that
# is not what the parser expects is treated as absent.


def as_str(value):
    return value if isinstance(value, str) else ""


def as_dict(value):
    return value if isinstance(value, dict) else {}


def as_list(value):
    return value if isinstance(value, list) else []


def as_text(value):
    """Any JSON value as text: a string as it is, anything else as JSON."""
    return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)


def text_or(record, key, default):
    """The value as text, or the default when it is missing or null."""
    return default if record.get(key) is None else as_text(record[key])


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
                picked = picked[-1] if len(picked) == 3 and picked[1] in ("-lc", "-c") else " ".join(map(as_text, picked))
            if isinstance(picked, dict):
                return summarize_input(picked)
            return one_line(as_text(picked), CALL_SUMMARY)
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
    for block in as_list(content):
        if isinstance(block, str):
            parts.append(block)
        elif isinstance(block, dict):
            text = block.get("text")
            if isinstance(text, str):
                parts.append(text)
            elif "image" in text_or(block, "type", ""):
                parts.append("[image]")
            elif block.get("type") == "tool_reference":
                parts.append("[tool: %s]" % text_or(block, "tool_name", "?"))
    return "\n".join(parts)


def result_event(text, call_id, ts, detail, exit_code=None):
    kept = text if detail == "full" else text[: RESULT_EXCERPT + 1] if detail == "tools" else ""
    return Ev("result", kept, ts, call_id=call_id, size=len(text), level=1, exit_code=exit_code)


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
    # Whether this is a user message must not depend on the detail level, or
    # turn numbers would differ between levels.
    visible = REMINDER_RE.sub("", text).strip()
    if not visible:
        return Ev("note", text, ts, level=2) if text.strip() else None
    return Ev("user", text if detail == "full" else visible, ts)


def claude_session_id(path):
    """The id of the session a transcript holds: the one in its name, as when
    a session is found by its path."""
    name = os.path.basename(path)
    ids = UUID_RE.findall(name)
    return ids[-1].lower() if ids else name


def claude_continued_from(record, own_id):
    """The session a `derived-from` record says this one went on from. The
    record lists what the process did, oldest first, and not only this
    session's ancestors. A session is continued in a new file by compacting
    it and forking the result, so the parent is the P of
    `{"id": P, "via": "compact"}, {"id": P, "via": "fork"}`, and only where
    that ends the list or the start of this session comes right after it."""
    steps = [step for step in as_list(record.get("sessions")) if isinstance(step, dict)]
    for index in range(len(steps) - 1, 0, -1):
        step, before, after = steps[index], steps[index - 1], steps[index + 1] if index + 1 < len(steps) else None
        parent = as_str(step.get("id"))
        starts_this = after is not None and after.get("via") == "launch" and as_str(after.get("started")) == own_id
        if (parent and parent != own_id and step.get("via") == "fork"
                and before.get("via") == "compact" and as_str(before.get("id")) == parent and (after is None or starts_this)):
            return parent
    return None


def claude_events(record, detail):
    """What a record of the conversation says, but for a summary of earlier
    turns: that is told apart by where it is."""
    ts = as_str(record.get("timestamp"))
    content = as_dict(record.get("message")).get("content")
    blocks = [{"type": "text", "text": content}] if isinstance(content, str) else as_list(content)
    events = []
    for block in blocks:
        if not isinstance(block, dict):
            continue
        btype = block.get("type")
        if record.get("type") == "assistant":
            if btype == "text" and as_str(block.get("text")).strip():
                events.append(Ev("assistant", block["text"], ts))
            elif btype == "thinking" and as_str(block.get("thinking")).strip():
                events.append(Ev("thinking", block["thinking"] if detail == "full" else "", ts, level=2))
            elif btype in ("tool_use", "server_tool_use"):
                events.append(
                    Ev("call", summarize_input(block.get("input")), ts, text_or(block, "name", "?"),
                       as_str(block.get("id")), raw=raw_input(block.get("input"), detail))
                )
        elif btype == "text":
            event = _claude_user_text(as_str(block.get("text")), record.get("isMeta"), ts, detail)
            if event:
                events.append(event)
        elif btype == "tool_result":
            events.append(result_event(flatten_content(block.get("content")), as_str(block.get("tool_use_id")), ts, detail))
        elif btype == "image":
            events.append(Ev("user", "[image]", ts))
    return events


def claude_speak(events):
    """Whether events are of the conversation itself and not only the harness
    speaking, which a transcript shows as notes."""
    return any(event.kind != "note" for event in events)


def claude_opens_conversation(record):
    """Whether a record can be the first of the conversation itself: one of
    the main conversation that is a summary of earlier turns or says something."""
    return (record.get("type") in ("user", "assistant") and not record.get("isSidechain")
            and bool(record.get("isCompactSummary") or claude_speak(claude_events(record, "dialogue"))))


def claude_went_on_from(path, own_id):
    """The session a transcript went on from: the one its `derived-from`
    record names, if what it then opens with is a summary. A fork without one
    holds its parent's turns, so nothing of it is elsewhere."""
    parent = None
    try:
        for record in iter_json_lines(path):
            if record.get("type") == "derived-from" and parent is None:
                parent = claude_continued_from(record, own_id)
            if claude_opens_conversation(record):
                return parent if record.get("isCompactSummary") else None
    except (ReaderError, OSError):
        pass
    return None


def claude_followers(path, own_id):
    """Sessions in the same folder that went on from this one, by id, with
    their transcripts. The record that says so is at the start of a
    transcript, so only the transcripts that name this one there are read
    further."""
    folder = os.path.dirname(path) or "."  # a bare file name has no folder
    try:
        names = os.listdir(folder) if own_id else []
    except OSError:
        return []
    found = []
    for name in names:
        other, sid = os.path.join(folder, name), claude_session_id(name)
        # Opening anything but a file can wait for ever.
        if not wildcard("*.jsonl", name) or sid == own_id or not os.path.isfile(other):
            continue
        try:
            with open(other, "rb") as handle:
                head = handle.read(8192)
        except OSError:
            continue
        if own_id.encode("utf-8", "replace") in head and claude_went_on_from(other, sid) == own_id:
            found.append((sid, other))
    return sorted(found)


def parse_claude(path, detail):
    """Read the conversation held by this transcript and its reference to an earlier session."""
    events = []  # every conversational record, with whether it is sidechain traffic
    own_id, follows, starts_from_summary, opened = claude_session_id(path), None, False, False
    for record in iter_json_lines(path):
        kind = record.get("type")
        # As in claude_went_on_from, which reads no further than this.
        if kind == "derived-from" and follows is None and not opened:
            follows = claude_continued_from(record, own_id)
        if kind not in ("user", "assistant"):
            continue
        side = bool(record.get("isSidechain"))
        if kind == "user" and record.get("isCompactSummary"):
            ts = as_str(record.get("timestamp"))
            if not side and not opened:
                # The first record of the conversation itself: the tool went on in a new file.
                starts_from_summary = opened = True
                new = [Ev("note", "this transcript starts from a summary; the earlier turns are not in this file", ts)]
            else:
                new = [Ev("note", "context compacted here; earlier turns above remain in this transcript", ts)]
            if detail == "full":
                new.append(Ev("note", flatten_content(as_dict(record.get("message")).get("content")), ts, level=2))
        else:
            new = claude_events(record, detail)
            opened = opened or (not side and claude_speak(new))
        events += [(side, event) for event in new]
    # A session that starts from a summary went on from another one, and only
    # such a session is named: a plain fork holds its parent's turns.
    history = []
    if starts_from_summary and follows:
        history.append(HistoryEntry("follows", "%s (earlier turns, not included here)" % follows))
    main = [event for side, event in events if not side]
    if any(event.kind != "note" for event in main):
        return Conversation(main, [path], history)
    # A subagent transcript: its conversation is sidechain records only.
    return Conversation([event for _, event in events], [path], history)


# ---- Codex

# Context the client injects as role=user messages. Real user text starts
# with a lowercase snake_case tag far less often than these do.
CODEX_INJECTED_TAGS = (
    "environment_context", "user_instructions", "skill", "recommended_plugins", "codex_internal_context",
    "external_codex_apps_open_page", "in-app-browser-context",
)
CODEX_NOTABLE_TAGS = ("turn_aborted", "subagent_notification", "heartbeat")
CODEX_INJECTED_HEADING = "# AGENTS.md instructions"


def opens_with_tag(text, names):
    """True when text starts with <name> or <name ...> for one of the names;
    <name-more> is a different tag."""
    text = text.lstrip()
    for name in names:
        if text.startswith("<" + name):
            after = text[len(name) + 1 : len(name) + 2]
            if after == ">" or after.isspace():
                return True
    return False
CODEX_CALL_TYPES = ("function_call", "custom_tool_call", "local_shell_call", "web_search_call", "tool_search_call")


def _codex_output(output):
    """(text, exit code or None) of a tool output in any of its recorded shapes."""
    if isinstance(output, (list, dict)):
        return (flatten_content(output) if isinstance(output, list) else json.dumps(output, ensure_ascii=False)), None
    if isinstance(output, str) and output.startswith("{"):
        try:
            parsed = json.loads(output)
        except ValueError:
            return output, None
        if isinstance(parsed, dict) and isinstance(parsed.get("output"), str):
            metadata = parsed.get("metadata")
            code = metadata.get("exit_code") if isinstance(metadata, dict) else None
            return parsed["output"], code if isinstance(code, int) and not isinstance(code, bool) else None
    return "" if output is None else as_text(output), None


def _is_count(value):
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


@dataclass
class CodexLog:
    """One rollout file. Ordinals number a conversation's records across the
    logs that hold it, so a log that continues another starts where it left."""
    events: list
    base: object = None  # (log id, first ordinal not shared) of the log this one continues
    base_unknown: bool = False  # it continues one, but how is not in a form known here
    first_ordinal: object = None
    next_ordinal: int = 0


def parse_codex_log(path, detail, before=None):
    """Records of one rollout, or only those before the given ordinal."""
    events, base, base_unknown, first_ordinal, next_ordinal = [], None, False, None, 0
    seen_meta = False
    for record in iter_json_lines(path):
        ordinal = record.get("ordinal")
        if _is_count(ordinal):
            next_ordinal = ordinal + 1
            if first_ordinal is None:
                first_ordinal = ordinal
        if record.get("type") == "session_meta" and not seen_meta:
            seen_meta = True
            shared = as_dict(record.get("payload")).get("history_base")
            log_id, end = as_dict(shared).get("thread_id"), as_dict(shared).get("end_ordinal_exclusive")
            if isinstance(log_id, str) and UUID_RE.fullmatch(log_id) and _is_count(end):
                base = (log_id.lower(), end)
            else:
                base_unknown = shared is not None
        if before is not None and next_ordinal > before:
            break
        kind = record.get("type")
        ts = as_str(record.get("timestamp"))
        payload = as_dict(record.get("payload"))
        ptype = as_str(payload.get("type"))
        if kind == "compacted":
            events.append(Ev("note", "context compacted here; earlier turns above remain in this transcript", ts))
        elif kind == "event_msg" and ptype == "turn_aborted":
            events.append(Ev("note", "turn aborted (%s)" % text_or(payload, "reason", "interrupted"), ts))
        if kind != "response_item":
            continue
        if ptype == "message":
            role = text_or(payload, "role", "?")
            text = flatten_content(payload.get("content"))
            if not text.strip():
                continue
            if role == "assistant":
                events.append(Ev("assistant", text, ts))
            elif role == "user":
                notable = opens_with_tag(text, CODEX_NOTABLE_TAGS)
                injected = opens_with_tag(text, CODEX_INJECTED_TAGS) or text.lstrip().startswith(CODEX_INJECTED_HEADING)
                if notable or injected:
                    events.append(
                        Ev("note", text if detail == "full" else one_line(text, 300), ts, level=1 if notable else 2)
                    )
                else:
                    events.append(Ev("user", text, ts))
            elif detail == "full":
                events.append(Ev("note", "[%s] %s" % (role, text), ts, level=2))
        elif ptype == "agent_message":
            text = flatten_content(payload.get("content")) or as_text(payload.get("message") or payload.get("text") or "")
            if text.strip():
                events.append(Ev("note", "agent message: " + (text if detail == "full" else one_line(text, 300)), ts, level=1))
        elif ptype == "reasoning":
            text = flatten_content(payload.get("summary")) or flatten_content(payload.get("content"))
            if text.strip():
                events.append(Ev("thinking", text if detail == "full" else "", ts, level=2))
        elif ptype in CODEX_CALL_TYPES:
            if ptype == "function_call":
                name, value = text_or(payload, "name", "?"), payload.get("arguments")
            elif ptype == "custom_tool_call":
                name, value = text_or(payload, "name", "?"), payload.get("input")
            elif ptype == "local_shell_call":
                name, value = "shell", payload.get("action")
            else:
                name, value = ptype[: -len("_call")], payload.get("action") or payload.get("arguments") or payload
            events.append(
                Ev("call", summarize_input(value), ts, name, as_str(payload.get("call_id")), raw=raw_input(value, detail))
            )
        elif ptype.endswith("_output"):
            text, exit_code = _codex_output(payload.get("output"))
            events.append(result_event(text, as_str(payload.get("call_id")), ts, detail, exit_code))
    return CodexLog(events, base, base_unknown, first_ordinal, next_ordinal)


def codex_start_gap(log, path, before):
    """What is wrong with where a log starts, or "". Every log numbers its
    records on from the end of the one it continues, or from 0."""
    if log.base_unknown:
        return "%s has a history_base this version cannot read" % path
    expected = log.base[1] if log.base else 0
    first = log.first_ordinal
    if first is None or first == expected or (before is not None and min(first, expected) >= before):
        return ""  # as it should be, or after the part that is used
    return "%s starts at record %d, not %d" % (path, first, expected)


def parse_codex(path, detail):
    """A log and, before it, the part it shares with the logs it continues."""
    log, before = parse_codex_log(path, detail), None
    parts, notes, sources = [log.events], [], [path]
    seen = {codex_log_ids(path)[1]}
    while True:
        gap = codex_start_gap(log, sources[-1], before)
        if gap:
            notes.append(HistoryEntry.gap(gap))
        if not log.base:
            break
        log_id, end = log.base
        before = end if before is None else min(before, end)
        mark = len(UNREADABLE)
        found = "" if log_id in seen else codex_find_log(log_id)
        if not found:
            raise_if_unreadable(mark)
            notes.append(HistoryEntry.gap("log %s (records before %d) was not found" % (log_id, before)))
            break
        seen.add(log_id)
        sources.append(found)
        log = parse_codex_log(found, detail, before)
        parts.append(log.events)
        if log.events:
            notes.append(HistoryEntry("continues", "%s (records before %d)" % (found, before)))
        if log.next_ordinal < before:
            notes.append(HistoryEntry.gap("%s ends at record %d" % (found, log.next_ordinal)))
            break
    return Conversation(
        [event for part in reversed(parts) for event in part],
        sources,
        notes[::-1],
    )


# ---- Antigravity


def parse_antigravity(path, detail):
    events, pending = [], []
    for record in iter_json_lines(path):
        kind = record.get("type")
        ts = as_str(record.get("created_at"))
        content = as_str(record.get("content"))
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
            thinking = as_str(record.get("thinking"))
            if thinking:
                events.append(Ev("thinking", thinking if detail == "full" else "", ts, level=2))
            if content.strip():
                events.append(Ev("assistant", content, ts))
            for position, call in enumerate(map(as_dict, as_list(record.get("tool_calls")))):
                call_id = "step%s-%d" % (text_or(record, "step_index", "?"), position)
                pending.append(call_id)
                events.append(
                    Ev("call", summarize_input(call.get("args")), ts, text_or(call, "name", "?"), call_id,
                       raw=raw_input(call.get("args"), detail))
                )
        elif kind == "GENERIC":
            # Tool results carry no call id; they follow their calls in order.
            call_id = pending.pop(0) if pending else ""
            if record.get("error"):
                content += "\n[error] " + as_text(record["error"])
            events.append(result_event(content, call_id, ts, detail))
        elif content.strip():
            events.append(Ev("note", content if detail == "full" else one_line(content, 300), ts, level=1))
    return events


def parse(session, detail):
    if session.tool == "codex":
        return parse_codex(session.path, detail)
    if session.tool == "claude":
        return parse_claude(session.path, detail)
    return Conversation(parse_antigravity(session.path, detail), [session.path])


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


def closing_messages(events, called):
    """Positions of the messages the assistant ended on: its last one, and any
    other that a note or a result of no call comes right after. Those set the
    assistant to work again after its report, as when a background task ends or
    another thread sends a request. A message can be recorded in pieces, so
    each is everything said since the tool call before it."""
    closing = set()
    ends_here, in_message, found = True, False, False
    for position in range(len(events) - 1, -1, -1):
        kind = events[position].kind
        if kind == "note" or kind == "result" and events[position].call_id not in called:
            ends_here = True
        elif kind == "assistant":
            in_message = in_message or ends_here
            ends_here, found = False, True
            if in_message:
                closing.add(position)
        elif kind == "call":
            in_message, ends_here = False, not found
        elif kind == "result":
            ends_here = not found
    return closing


def fence(text, indent=""):
    longest = max((len(run) for run in re.findall(r"`+", text)), default=0)
    ticks = "`" * max(3, longest + 1)
    body = "\n".join(indent + line for line in text.split("\n"))
    return "%s%s\n%s\n%s%s" % (indent, ticks, body, indent, ticks)


def render_turn(number, events, detail, results, called):
    level = DETAIL_LEVEL[detail]
    blocks = []  # (kind, text); adjacent "call" blocks join without a blank line
    role = None

    def hide(messages, calls):
        """Count something the assistant did, with what was counted just before."""
        if blocks[-1][0] == "hidden":
            messages, calls = messages + blocks[-1][1][0], calls + blocks[-1][1][1]
            blocks.pop()
        blocks.append(("hidden", (messages, calls)))

    closing = closing_messages(events, called)
    for position, event in enumerate(events):
        if event.level > level:
            continue
        if event.kind == "result":
            if event.call_id in called or level == 0:
                continue
            body = event.text[:RESULT_EXCERPT] if detail == "tools" else event.text
            status = "" if event.exit_code is None else ", exit code %d" % event.exit_code
            blocks.append(("text", "← tool result (%s chars%s)\n\n%s" % (format(event.size, ","), status, fence(body))))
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
            if detail in ("final", "messages"):
                hide(0, 1)
                continue
            line = "- → %s: %s" % (event.name, event.text)
            result = results.get(event.call_id) if event.call_id else None
            if level == 0:
                if result is not None:
                    failed = "exit %d, " % result.exit_code if result.exit_code else ""
                    line += "  (%soutput %s chars, not shown)" % (failed, format(result.size, ","))
                blocks.append(("call", line))
                continue
            if event.raw and one_line(event.raw, 0) != event.text:
                line += "\n" + fence(event.raw, "  ")
            if result is not None and result.size:
                shown = result.text[:RESULT_EXCERPT] if detail == "tools" else result.text
                line += "\n" + fence(shown, "  ")
                if len(shown) < result.size:
                    line += "\n  … (%s of %s chars shown)" % (format(len(shown), ","), format(result.size, ","))
            if result is not None and result.exit_code is not None:
                line += "\n  [exit code %d]" % result.exit_code
            blocks.append(("text", line))
        elif detail == "final" and event.kind == "assistant" and position not in closing:
            hide(1, 0)
        else:
            blocks.append(("text", event.text.strip("\n")))
    if not blocks:
        return ""
    stamp = first_stamp(events)
    title = "## Turn %d" % number if number else "## Before the first user message"
    out = title + (" — " + stamp if stamp else "")
    previous = "text"
    for kind, text in blocks:
        if kind == "hidden":
            counted = ["%s %s%s" % (format(count, ","), noun, "" if count == 1 else "s")
                       for count, noun in zip(text, ("message", "tool call")) if count]
            text = "- → %s, not shown" % " and ".join(counted)
        out += ("\n" if kind == "call" and previous == "call" else "\n\n") + text
        previous = kind
    return out


def parse_turn_range(spec):
    """N, A-B, A- or -B as (first, last, whether it is a range); a side that
    is left out is None."""
    match = re.fullmatch(r"([0-9]*)(-?)([0-9]*)", spec)
    if not match or not (match.group(1) or match.group(3)):
        raise ReaderError('--turns expects N, A-B, A- or -B (got "%s")' % spec)
    first, last = (_turn_number(digits) if digits else None for digits in match.group(1, 3))
    return first, last, bool(match.group(2))


def _turn_number(digits):
    """The number, or the largest one a turn can have when it is larger: int
    refuses to read thousands of digits."""
    digits = digits.lstrip("0")
    limit = 2**64 - 1
    return limit if len(digits) > len(str(limit)) else min(int(digits or "0"), limit)


def turn_range_text(turns):
    first, last, is_range = turns
    return "%s%s%s" % ("" if first is None else first, "-" if is_range else "", "" if last is None else last)


def build_document(session, detail, turn_range=None, tail=0, turns_typed=""):
    conversation = parse(session, detail)
    events = conversation.events
    results = {e.call_id: e for e in events if e.kind == "result" and e.call_id}
    called = {e.call_id for e in events if e.kind == "call" and e.call_id}
    turns = split_turns(events)
    total = len(turns) - 1
    first, last = 1, total
    if turn_range:
        start, end, is_range = turn_range
        start = 1 if start is None else start
        first, last = max(start, 1), min(total if end is None and is_range else start if end is None else end, total)
        if first > last:
            raise ReaderError("--turns %s selects no turn (the session has %d turn%s)" % (
                turns_typed, total, "" if total == 1 else "s"))
    elif tail:
        first = max(1, total - tail + 1)
    whole = not turn_range and not tail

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
    header.extend("- %s: %s" % (entry.kind, entry.text) for entry in conversation.history)
    if session.tool == "claude":
        followers = claude_followers(session.path, claude_session_id(session.path))
        for sid in dedupe(sid for sid, _ in followers):
            header.append("- followed by: %s (later turns, not included here)" % sid)
        # Copies share a heading, but --out must protect every transcript.
        conversation.sources.extend(path for _, path in followers)
    shown = "all %d" % total if whole else "%d-%d of %d" % (first, last, total)
    header.append("- turns: %s%s · detail: %s" % (shown, " (earlier history missing)" if conversation.warnings else "", detail))

    sections = []  # (turn number, text, preview)
    for number in range(0 if whole else first, last + 1):
        text = render_turn(number, turns[number], detail, results, called)
        if not text:
            continue
        preview = next((one_line(e.text, 70) for e in turns[number] if e.kind == "user"), "")
        stamp = first_stamp(turns[number])
        sections.append((number, text, preview, stamp))
    return "\n".join(header), sections, conversation.sources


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


def fnv1a(text):
    value = 0x811C9DC5
    for byte in text.encode("utf-8"):
        value = ((value ^ byte) * 0x01000193) & 0xFFFFFFFF
    return "%08x" % value


def default_output_path(session, detail, turns, tail, document):
    """One file per session, view and content. Ids alone are not enough: Codex
    ids share their leading characters, and a transcript read by path may have
    no id. The content hash keeps an earlier copy, and the index printed for
    it, intact when a session that is still growing is read again."""
    safe_id = re.sub(r"[^A-Za-z0-9._-]", "_", session.id)[:80]
    suffix = ("-turns" + turn_range_text(turns)) if turns else ("-tail%d" % tail if tail else "")
    source = fnv1a(os.path.realpath(session.path))
    name = "%s-%s-%s-%s%s-%s.md" % (session.tool, safe_id, source, detail, suffix, fnv1a(document))
    return os.path.join(tempfile.gettempdir(), "session-reader", name)


def absolute(path):
    """The absolute path with its `..` kept, unlike os.path.abspath: after a
    symlink, `..` is the parent of what the link leads to."""
    if os.name == "nt":  # where the system itself drops the .. first
        return os.path.abspath(path)
    full = os.path.join(os.getcwd(), path)
    root = "//" if full.startswith("//") and not full.startswith("///") else "/"
    name = "/".join(part for part in full.split("/") if part not in ("", "."))
    return root + name + ("/" if name and full.endswith("/") else "")


def destination(out):
    """The path of `out` with every link followed. Writing only there, and
    checking that very path, leaves no spelling that is checked as one file
    and replaces another."""
    path = os.path.join(os.getcwd(), out)
    for _ in range(40):  # a link can lead to a link
        folder, name = os.path.split(path)
        if name in ("", ".", ".."):
            raise IsADirectoryError(path)
        path = os.path.join(real_folder(folder), name)
        # A device is opened by the name it was given.
        if not os.path.islink(path) or (os.path.exists(path) and not os.path.isfile(path)):
            return path
        path = os.path.join(os.path.dirname(path), os.readlink(path))
    raise OSError("too many links: " + path)


def real_folder(folder):
    """A folder's path with every link followed. Missing folders are to be
    made later, so nothing may lead back out of one, as for the system."""
    missing = []
    while not os.path.lexists(folder):
        parent, name = os.path.split(folder)
        if name == ".." or parent == folder:
            raise FileNotFoundError(folder)
        if name not in ("", "."):
            missing.insert(0, name)
        folder = parent
    if not os.path.isdir(folder):
        raise NotADirectoryError(folder)
    return os.path.join(os.path.realpath(folder), *missing)


def write_private(path, text, shared_folder):
    """Transcripts carry whatever passed through the session, so keep the copy
    readable by its owner only.

    The text goes to a new file that then takes the name, so nobody reading
    the old file sees it half-written, and another name of the old file (a
    hard link) keeps its content. Missing folders are made, and removed again
    if the writing fails."""
    made = []
    try:
        make_folders(os.path.dirname(path), made)
        write_file(path, text, shared_folder)
    except BaseException:
        for folder in reversed(made):
            try:
                os.rmdir(folder)  # refuses when something else has been put there
            except OSError:
                break
        raise


def make_folders(folder, made):
    """Make a folder and those above it that are missing, for their owner
    only, and add each one made to `made`."""
    missing = []
    while not os.path.lexists(folder) and os.path.dirname(folder) != folder:
        missing.append(folder)
        folder = os.path.dirname(folder)
    for folder in reversed(missing):
        try:
            os.mkdir(folder, 0o700)
        except FileExistsError:  # made by another process meanwhile
            continue
        made.append(folder)


def write_file(path, text, shared_folder):
    data = text.encode("utf-8")
    folder = os.path.dirname(path)
    if shared_folder and os.name != "nt" and stat.S_IMODE(os.stat(folder).st_mode) & 0o077:
        os.chmod(folder, 0o700)
    if os.path.lexists(path) and not os.path.isfile(path):  # a device or a pipe
        with open(path, "wb") as handle:
            handle.write(data)
        return
    descriptor, draft = tempfile.mkstemp(prefix=".session-reader-", dir=folder)  # mode 0600
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(data)
        os.replace(draft, path)
    except BaseException:
        os.remove(draft)
        raise


def has_content(path, text):
    try:
        with open(path, "rb") as handle:
            return handle.read() == text.encode("utf-8")
    except OSError:
        return False


def leads_through(path, places):
    """Whether a path, or a folder on the way to it, is one of `places`."""
    while True:
        if identity(path) in places:
            return True
        if os.path.basename(path) == "..":  # back out of the folders before it
            path = os.path.realpath(path)
            continue
        if os.path.dirname(path) == path:
            return False
        path = os.path.dirname(path)


def in_stores(out, place):
    """Whether a file is inside a folder one of the tools keeps its data in, by
    the path it was given as or with the links followed."""
    places = store_places()
    return leads_through(absolute(out), places) or leads_through(place, places)


def check_out(out, place, sources):
    """Refuse to replace what cannot be made again: a transcript being read,
    or anything else the tools keep. `place` is the destination of `out`."""
    if not os.path.exists(place):
        return
    for source in sources:
        if os.path.samefile(place, source):
            raise ReaderError("--out points at the transcript being read (%s); choose another path" % source)
    if not os.path.isdir(place) and in_stores(out, place):
        raise ReaderError("--out points at a file of the session stores (%s); choose another path" % out)


def cmd_show(args):
    turns = parse_turn_range(args.turns) if args.turns else None
    session = resolve_one(args.ref, args.tool, args.all)
    header, sections, sources = build_document(session, args.detail, turns, args.tail, args.turns)
    document, index = assemble(header, sections)
    if args.index:
        print(header)
        print()
        print("Index only (%s chars, %d lines); no transcript was printed or written." %
              (format(len(document), ","), document.count("\n")))
        print("Re-run without --index to read it: add --turns A-B / --tail N for a slice, or --out <path> for a file.")
        print()
        print("## Index")
        print("\n".join(index))
        return 0
    if not args.out and (args.stdout or len(document) <= args.inline_limit):
        sys.stdout.write(document)
        return 0

    out = args.out or default_output_path(session, args.detail, turns, args.tail, document)
    try:
        place = destination(out)
        if args.out:
            check_out(out, place, sources)
        # The default name carries a content hash: a file already there is this
        # document, perhaps being read, and stays as it is.
        if args.out or not has_content(place, document):
            write_private(place, document, shared_folder=not args.out)
    except OSError:
        raise ReaderError("cannot write the transcript to %s; pass --out <writable path>" % out)
    where = "Full transcript (%s chars, %d lines) written to:\n%s" % (
        format(len(document), ","), document.count("\n"), absolute(out))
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
    if not args.out:
        # Whatever reads this through a pipe would otherwise find nothing and
        # not know why.
        complain("note: the transcript went to a file; standard output has only the index. "
                 "Add --stdout to pipe the transcript.")
    return 0


def cmd_resolve(args):
    sessions, how = resolve(args.ref, args.tool, args.all)
    if not sessions:
        raise_if_unreadable()
    sessions.sort(key=newest_first)
    missing = 0
    for session in sessions:
        mark = len(UNREADABLE)
        located = locate(session)
        if located:
            session.path = located
            continue
        if len(sessions) == 1:
            raise_if_unreadable(mark)
        if len(UNREADABLE) == mark:
            missing += 1
            session.path = ""
            session.note = ", ".join(filter(None, [session.note, "missing"]))
    if args.json:
        print(json.dumps({"matched_by": how, "sessions": [s.as_dict() for s in sessions]}, ensure_ascii=False, indent=2))
    elif sessions:
        print("matched by %s: %d" % (how, len(sessions)))
        print(format_table(sessions))
        if len(sessions) == 1 and not missing:
            print("path: " + sessions[0].path)
    else:
        print('no session matches "%s"' % args.ref)
    if len(sessions) > 1:
        return EXIT_AMBIGUOUS
    return EXIT_NOT_FOUND if missing or not sessions else 0


def cmd_list(args):
    mark = len(UNREADABLE)
    sessions = all_sessions((args.tool,) if args.tool else TOOLS, "", args.all)
    for folder in sorted(set(UNREADABLE[mark:])):
        warn("cannot read %s; the list may be incomplete" % folder)
    if args.since:
        since = local_midnight(args.since)
        sessions = [s for s in sessions if s.updated >= since]
    if args.query:
        wanted = norm(args.query)
        sessions = [s for s in sessions if s.matches(wanted, False)]
    if args.cwd:
        cwd = args.cwd.lower()
        sessions = [s for s in sessions if s.in_cwd(cwd)]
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


def original_start(original, folded, at):
    """Map an offset back to the original, unless characters composed together."""
    if original.isascii():
        return at
    pos, source = 0, None
    for i, char in enumerate(original):
        piece = char.lower() if char.isascii() else norm(char)
        if not folded.startswith(piece, pos):
            return None
        if pos <= at < pos + len(piece):
            source = i
        pos += len(piece)
    return source if pos == len(folded) else None


def search_excerpt(text, folded, at):
    display = one_line(text, 0)
    source = original_start(display, folded, at)
    if source is None:
        display = folded
    else:
        at = source
    start = max(0, at - 24)
    end = start + 96
    return ("…" if start else "") + display[start:end] + ("…" if end < len(display) else "")


def matching_turns(events, wanted):
    lines, more, count = [], [], 0
    for number, turn in enumerate(split_turns(events)):
        if not number:
            continue
        for event in turn:
            if event.kind not in ("user", "assistant"):
                continue
            folded = norm(event.text)
            at = folded.find(wanted)
            if at < 0:
                continue
            count += 1
            if count <= 3:
                lines.append("- Turn %d, %s: %s" % (number, event.kind, search_excerpt(event.text, folded, at)))
            else:
                if len(more) == 10:
                    del more[5]
                more.append(str(number))
            break
    if more:
        if count - 3 > len(more):
            more.insert(5, "…")
        lines.append("- {:,} more {}: {}".format(count - 3, "turn" if count == 4 else "turns", ", ".join(more)))
    return lines


def search_section(session, lines, source):
    header = ["## " + session.title, "- tool: " + TOOL_LABEL[session.tool], "- id: " + session.id]
    if session.cwd:
        header.append("- cwd: " + session.cwd)
    if session.updated:
        header.append("- updated: " + epoch_time(session.updated))
    if source:
        header.append("- source: " + session.path)
    return "\n".join(header + lines)


def counted(n, noun):
    return "{:,} {}{}".format(n, noun, "" if n == 1 else "s")


@dataclass
class SearchCandidates:
    sessions: list
    claude_copies: Counter
    blocked_ranks: dict
    unknown_cwd: int | None
    first_antigravity: int | None

    def report_skipped(self, examined, limited, summaries_warning):
        def relevant(rank):
            return rank is not None and (not limited or rank < examined)

        if summaries_warning and relevant(self.first_antigravity):
            warn(summaries_warning)
        places = sorted(path for path, rank in self.blocked_ranks.items() if relevant(rank))
        for place in places:
            warn("cannot read %s; the search may be incomplete" % place)
        return bool(places) or relevant(self.unknown_cwd)


def search_candidates(args, found, blocked):
    """Rank uncertain locations by the number of eligible sessions preceding them."""
    copies = Counter(session.id for session in found.sessions if session.tool == "claude")
    since = local_midnight(args.since) if args.since else None
    ranks = dict.fromkeys(blocked, 0)
    unknown_cwd = first_antigravity = None
    candidates = []
    cwd = args.cwd.lower()
    for session in sorted(found.sessions, key=newest_first):
        if since is not None and session.updated < since:
            ranks.pop(session.path, None)
            continue
        keep = not cwd or session.in_cwd(cwd)
        rank = len(candidates) if session.tool == "antigravity" or session.updated else 0
        if first_antigravity is None and session.tool == "antigravity" and (keep or session.cwd_unavailable):
            first_antigravity = rank
        if not keep:
            if session.path in ranks:
                ranks[session.path] = rank
            if session.cwd_unavailable:
                unknown_cwd = rank if unknown_cwd is None else min(unknown_cwd, rank)
        else:
            candidates.append(session)
            ranks.pop(session.path, None)
    return SearchCandidates(candidates, copies, ranks, unknown_cwd, first_antigravity)


def cmd_search(args):
    wanted = norm(args.query)
    if not wanted:
        raise ReaderError("search query is empty", 2)
    mark = len(UNREADABLE)
    found = discover_sessions((args.tool,) if args.tool else TOOLS, "", args.all)
    if found.codex_warning:
        warn(found.codex_warning)
    candidates = search_candidates(args, found, UNREADABLE[mark:])
    sections, examined, unreadable = [], 0, 0
    for session in candidates.sessions:
        examined += 1
        try:
            session.path = located_path(session)
            conversation = parse(session, "messages")
        except ReaderError as exc:
            warn(str(exc))
            unreadable += 1
            continue
        except OSError as exc:
            warn("cannot read %s; check that this process may read it" % (exc.filename or session.path))
            unreadable += 1
            continue
        if warnings := conversation.warnings:
            unreadable += 1
            for warning in warnings:
                warn(warning)
        lines = matching_turns(conversation.events, wanted)
        del conversation
        if lines:
            source = session.tool == "claude" and candidates.claude_copies[session.id] > 1
            sections.append(search_section(session, lines, source))
            if len(sections) == args.limit:
                break
    limited = args.limit != 0 and len(sections) == args.limit

    skipped = candidates.report_skipped(examined, limited, found.summaries_warning)
    incomplete = bool(found.codex_warning) or skipped
    hits = counted(len(sections), "session") if sections else "No session"
    if examined < len(candidates.sessions):
        detail = "{:,} of {} examined; stopped at --limit {}".format(examined, counted(len(candidates.sessions), "session"), args.limit)
    else:
        detail = counted(examined, "session") + " examined"
    if unreadable:
        detail += "; {:,} could not be read".format(unreadable)
    if incomplete:
        detail += "; some locations could not be searched"
    print("# Search: " + one_line(args.query, 0))
    print()
    print("%s matched (%s)." % (hits, detail))
    for section in sections:
        print()
        print(section)
    if sections:
        return 0
    return EXIT_ERROR if unreadable or incomplete else EXIT_NOT_FOUND


class Once(argparse.Action):
    """Store an option value (or True for a flag), rejecting a second occurrence."""
    def __call__(self, parser, namespace, values, option_string=None):
        if not hasattr(namespace, "_given"):
            namespace._given = set()
        if self.dest in namespace._given:
            raise argparse.ArgumentError(self, "cannot be used multiple times")
        namespace._given.add(self.dest)
        setattr(namespace, self.dest, True if self.nargs == 0 else values)


def unsigned_size(text):
    """A decimal usize, as accepted by the binary."""
    if not re.fullmatch(r"\+?[0-9]+", text):
        raise argparse.ArgumentTypeError("expected an unsigned decimal integer")
    digits = text.lstrip("+0") or "0"
    maximum = 2 * sys.maxsize + 1
    if len(digits) > len(str(maximum)) or int(digits) > maximum:
        raise argparse.ArgumentTypeError("integer is too large")
    return int(digits)


def build_parser():
    parser = argparse.ArgumentParser(
        prog="session_reader.py", allow_abbrev=False,
        description="Read local Claude Code, Codex and Antigravity sessions as Markdown. "
        "A bare reference with no subcommand is treated as `show`.",
    )
    parser.add_argument("-V", "--version", action="version", version="session-reader " + VERSION)
    sub = parser.add_subparsers(dest="command", required=True)

    def common(p):
        p.add_argument("--tool", action=Once, choices=TOOLS, default="", help="limit the search to one tool")
        p.add_argument("--all", action=Once, nargs=0, default=False, help="include Codex subagent threads in searches and lists")

    show = sub.add_parser("show", allow_abbrev=False, help="print a session transcript")
    show.add_argument("ref", help="session id, local_<id>, deep link, transcript path, or session name")
    common(show)
    show.add_argument("--detail", action=Once, choices=tuple(DETAIL_LEVEL), default="dialogue",
                      help="final: each request and the messages its answer ended on; "
                           "messages: messages and a count of tool calls; "
                           "dialogue: messages and one line per tool call (default); "
                           "tools: adds an excerpt of each tool output; full: everything, including thinking")
    show.add_argument("--turns", action=Once, default="", help="only turns N, A-B, A- or -B")
    show.add_argument("--tail", action=Once, type=unsigned_size, default=0, help="only the last N turns")
    show.add_argument("--out", action=Once, default="", help="write the transcript to this file and print an index")
    show.add_argument("--index", action=Once, nargs=0, default=False, help="print the header and complete turn index without writing a transcript")
    show.add_argument("--stdout", action=Once, nargs=0, default=False, help="print everything even when it is long")
    show.add_argument("--inline-limit", action=Once, type=unsigned_size, default=INLINE_LIMIT,
                      help="longer transcripts go to a file instead of stdout (default %d chars)" % INLINE_LIMIT)
    show.set_defaults(func=cmd_show)

    res = sub.add_parser("resolve", allow_abbrev=False, help="show which session(s) a reference matches, without the transcript")
    res.add_argument("ref")
    common(res)
    res.add_argument("--json", action=Once, nargs=0, default=False)
    res.set_defaults(func=cmd_resolve)

    def listing(p):
        p.add_argument("--cwd", action=Once, default="", help="substring of the working directory")
        p.add_argument("--since", action=Once, default="", help="updated on or after YYYY-MM-DD")
        p.add_argument("--limit", action=Once, type=unsigned_size, default=20)

    lst = sub.add_parser("list", allow_abbrev=False, help="list recent sessions")
    common(lst)
    lst.add_argument("--query", action=Once, default="", help="substring of the session name")
    listing(lst)
    lst.add_argument("--json", action=Once, nargs=0, default=False)
    lst.set_defaults(func=cmd_list)

    search = sub.add_parser("search", allow_abbrev=False, help="find a phrase in user and assistant messages across sessions")
    common(search)
    listing(search)
    search.add_argument("query", metavar="QUERY", help="phrase to find in a single message")
    search.set_defaults(func=cmd_search)
    return parser


def is_utf8(argument):
    """Whether an argument was UTF-8 before Python decoded it."""
    try:
        os.fsencode(argument).decode("utf-8")
    except UnicodeError:
        return False
    return True


def finish(text, code):
    """The exit code, once the result is known to have arrived."""
    error = write(sys.stdout, text)
    # A closed pipe (`| head`) is not an error worth reporting. Windows calls
    # it an invalid argument.
    closed = (errno.EPIPE, errno.EINVAL) if os.name == "nt" else (errno.EPIPE,)
    if error and error.errno not in closed:
        complain("cannot write to stdout")
        return EXIT_ERROR
    return code


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if not all(map(is_utf8, argv)):
        complain("arguments must be valid UTF-8")
        return EXIT_ERROR
    if argv and argv[0] not in ("show", "resolve", "list", "search", "-h", "--help", "-V", "--version"):
        argv.insert(0, "show")
    try:
        parser = build_parser()
        args = parser.parse_args(argv)
        # argparse accepts some leading-dash phrases (such as -1) as
        # positionals. As with clap, use the option terminator for those.
        if args.func == cmd_search and args.query.startswith("-") and args.query != "-" and argv[-2:] != ["--", args.query]:
            parser.error("use -- before a search query beginning with '-'")
        if args.func == cmd_show and args.index and (args.stdout or args.out):
            parser.error("--index cannot be combined with --stdout or --out <path>")
    except SystemExit as stop:  # --help, --version, or a usage error
        write(sys.stderr, "")  # what argparse has left in the buffer
        return finish("", stop.code)
    del UNREADABLE[:]
    try:
        with contextlib.redirect_stdout(io.StringIO()) as output:
            code = args.func(args)
    except ReaderError as exc:
        complain(str(exc))
        return exc.code
    except OSError as exc:
        complain("cannot read %s; check that this process may read it" % (exc.filename or "the session store"))
        return EXIT_ERROR
    return finish(output.getvalue(), code)


if __name__ == "__main__":
    # Buffered, because `python -u` drops what cannot be written at once, and in
    # UTF-8, because what Windows would use, such as cp932, cannot hold everything.
    for name in ("stdout", "stderr"):
        stream = getattr(sys, name)  # None when it was closed
        raw = getattr(stream.buffer, "raw", stream.buffer) if stream else io.FileIO(os.devnull, "w")
        setattr(sys, name, io.TextIOWrapper(
            io.BufferedWriter(raw), encoding="utf-8", errors="backslashreplace", newline="\n"))
    sys.exit(main())
