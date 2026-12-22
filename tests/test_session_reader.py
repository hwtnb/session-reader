"""Tests against synthetic stores shaped like the real ones.

Run from the repository root:

    python3 -m unittest discover -s tests

That exercises the Python script. To run the same tests against the compiled
binary, and to check that both print identical output, point
SESSION_READER_BIN at it:

    SESSION_READER_BIN=target/debug/session-reader python3 -m unittest discover -s tests
"""
import contextlib
import importlib.util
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
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "skills", "session-reader", "scripts", "session_reader.py")
spec = importlib.util.spec_from_file_location("session_reader", SCRIPT)
sr = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = sr  # dataclasses look the module up here on Python 3.9
spec.loader.exec_module(sr)

CLAUDE_ID = "11111111-1111-4111-8111-111111111111"
CLAUDE_LOCAL = "local_22222222-2222-4222-8222-222222222222"
CODEX_ID = "01a2025a-0000-7000-8000-000000000001"
CODEX_TWIN_A = "01a2025a-0000-7000-8000-00000000000a"
CODEX_TWIN_B = "01a2025a-0000-7000-8000-00000000000b"
AGY_ID = "33333333-3333-4333-8333-333333333333"
AGY_NO_DB_ID = "44444444-4444-4444-8444-444444444444"
CLAUDE_MIX_ID = "55555555-5555-4555-8555-555555555555"
CODEX_MIX_ID = "01a2025a-0000-7000-8000-0000000000c1"
CODEX_SUB_ID = "01a2025a-0000-7000-8000-0000000000c2"
AGY_MIX_ID = "66666666-6666-4666-8666-666666666666"

CLAUDE_THINK_ID = "77777777-7777-4777-8777-777777777777"
CODEX_UNINDEXED_ID = "01a2025a-0000-7000-8000-0000000000d1"
CODEX_PAIR_INDEXED = "0bbb0000-0000-7000-8000-000000000001"
CODEX_PAIR_UNINDEXED = "0bbb0000-0000-7000-8000-000000000002"
CODEX_REPLACED_THREAD = "0ccc0000-0000-7000-8000-000000000001"
CODEX_REPLACED_LOG = "0ddd0000-0000-7000-8000-000000000002"
# Threads whose log continues another log (session_meta.history_base).
CODEX_PARENT = "0f000000-0000-7000-8000-000000000001"
CODEX_CHAIN = "0f100000-0000-7000-8000-000000000001"
CODEX_CHAIN_LOG = "0f200000-0000-7000-8000-000000000002"
CODEX_REBRANCH = "0f300000-0000-7000-8000-000000000001"
CODEX_BASE_GONE = "0f400000-0000-7000-8000-000000000001"
CODEX_BASE_SHORT = "0f500000-0000-7000-8000-000000000001"
CODEX_BASE_LOOP = "0f600000-0000-7000-8000-000000000001"
# Threads with an old log and its replacement, in different folders.
CODEX_MOVED = "0f700000-0000-7000-8000-000000000001"
CODEX_LOST = "0f800000-0000-7000-8000-000000000001"
CODEX_TWO_LOGS = "0f900000-0000-7000-8000-000000000001"

BIN = os.environ.get("SESSION_READER_BIN")
if BIN:
    BIN = os.path.abspath(BIN)


def run_python(argv, cwd=None):
    out, err = io.StringIO(), io.StringIO()
    here = os.getcwd()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            if cwd:
                os.chdir(cwd)
            code = sr.main(list(argv))
        except SystemExit as stop:  # argparse: --version, --help, usage errors
            code = stop.code
        finally:
            os.chdir(here)
    return code, out.getvalue(), err.getvalue()


def run_script(argv, cwd=None):
    """The script as a separate process, so its real stdout encoding is exercised."""
    done = subprocess.run([sys.executable, SCRIPT] + list(argv), capture_output=True, encoding="utf-8", cwd=cwd)
    return done.returncode, done.stdout, done.stderr


def run_binary(argv, cwd=None):
    done = subprocess.run([BIN] + list(argv), capture_output=True, encoding="utf-8", cwd=cwd)
    return done.returncode, done.stdout, done.stderr


def write_jsonl(path, records):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as handle:
        for record in records:
            handle.write(json.dumps(record, ensure_ascii=False) + "\n")


QUOTE_METADATA = (
    "\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-01-02T13:00:00+09:00.\n\n"
    "The user has mentioned some items in the form @[ITEM].\n\n@[Quote] is a [Text Block]:\n引用された一節\n"
    "</ADDITIONAL_METADATA>"
)


def compress_zst(path):
    """Replace path with path.zst, the way Codex compresses old rollouts."""
    try:
        from compression import zstd

        with open(path, "rb") as src, zstd.open(path + ".zst", "wb") as dst:
            dst.write(src.read())
    except ImportError:
        subprocess.run(["zstd", "-q", path, "-o", path + ".zst"], check=True)
    os.remove(path)


def zstd_frame(data, checksum=False):
    try:
        from compression import zstd
    except ImportError:
        flag = "--check" if checksum else "--no-check"
        return subprocess.run(["zstd", "-qc", flag], input=data, stdout=subprocess.PIPE, check=True).stdout
    return zstd.compress(data, options={zstd.CompressionParameter.checksum_flag: int(checksum)})


def can_zst():
    try:
        from compression import zstd  # noqa: F401

        return True
    except ImportError:
        return shutil.which("zstd") is not None


def wrong_types(record):
    """The record with each of its values, in turn, replaced by one of another type."""

    def places(value, at=()):
        items = value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ()
        for key, inner in items:
            yield at + (key,)
            yield from places(inner, at + (key,))

    for at in places(record):
        for other in (None, True, 0, 7, 1.5, "", "str", [], ["x"], [1], [None], {}, {"k": "v"}, {"text": 5}):
            changed = json.loads(json.dumps(record))
            holder = changed
            for key in at[:-1]:
                holder = holder[key]
            holder[at[-1]] = other
            yield changed


# One record of every kind the parsers know, by tool; the last is an intact user message.
KNOWN_RECORDS = {
    "claude": [dict({"sessionId": "s", "timestamp": "2026-01-03T00:00:00Z"}, **fields) for fields in (
        {"type": "user", "message": {"content": [{"type": "text", "text": "t"},
                                                 {"type": "tool_result", "tool_use_id": "u", "content": [{"type": "text", "text": "r"}]}]}},
        {"type": "assistant", "message": {"content": [
            {"type": "text", "text": "a"}, {"type": "thinking", "thinking": "th"},
            {"type": "tool_use", "id": "u", "name": "Bash", "input": {"command": "ls"}}]}},
        {"type": "user", "isCompactSummary": True, "message": {"content": "summary"}},
        {"type": "user", "message": {"content": "残る本文"}},
    )],
    "codex": [{"type": "response_item", "timestamp": "2026-01-03T00:00:00Z", "payload": payload} for payload in (
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "a"}]},
        {"type": "function_call", "name": "shell", "call_id": "c", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c", "output": "{\"output\": \"o\", \"metadata\": {\"exit_code\": 1}}"},
        {"type": "local_shell_call", "call_id": "e", "action": {"command": ["a", "b"]}},
        {"type": "web_search_call", "action": {"query": "q"}},
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": "s"}]},
        {"type": "agent_message", "message": "m"},
    )] + [
        {"type": "event_msg", "payload": {"type": "turn_aborted", "reason": "r"}},
        {"type": "compacted", "payload": {}},
        {"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "残る本文"}]}},
    ],
    "antigravity": [dict({"step_index": 1, "created_at": "2026-01-03T00:00:00Z"}, **fields) for fields in (
        {"type": "PLANNER_RESPONSE", "content": "c", "thinking": "th", "tool_calls": [{"name": "n", "args": {"Path": "p"}}]},
        {"type": "GENERIC", "content": "out", "error": "e"},
        {"type": "SYSTEM_MESSAGE", "content": "s"},
        {"type": "USER_INPUT", "content": "残る本文"},
    )],
}


def write_wrong_types(folder, tool):
    path = os.path.join(folder, "wrong-types-%s.jsonl" % tool)
    records = [changed for record in KNOWN_RECORDS[tool] for changed in wrong_types(record)]
    write_jsonl(path, records + KNOWN_RECORDS[tool][-1:])
    return path


class StoreFixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = tempfile.mkdtemp(prefix="session-reader-test-")
        cls.env = {
            "CLAUDE_CONFIG_DIR": os.path.join(cls.root, "claude"),
            "SESSION_READER_CLAUDE_DESKTOP_DIR": os.path.join(cls.root, "claude-desktop"),
            "CODEX_HOME": os.path.join(cls.root, "codex"),
            "SESSION_READER_ANTIGRAVITY_DIR": os.path.join(cls.root, "antigravity"),
        }
        cls.env["TMPDIR"] = os.path.join(cls.root, "tmp")
        os.makedirs(cls.env["TMPDIR"])
        if os.name == "nt":  # where Windows itself looks; Python reads TMPDIR there too
            cls.env["TEMP"] = cls.env["TMP"] = cls.env["TMPDIR"]
        cls.saved = {key: os.environ.get(key) for key in cls.env}
        os.environ.update(cls.env)
        tempfile.tempdir = None  # re-read TMPDIR
        cls.build_claude()
        cls.build_codex()
        cls.build_antigravity()

    @classmethod
    def tearDownClass(cls):
        for key, value in cls.saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        tempfile.tempdir = None
        shutil.rmtree(cls.root, ignore_errors=True)

    @classmethod
    def build_claude(cls):
        base = {"sessionId": CLAUDE_ID, "cwd": "/work/alpha", "isSidechain": False}
        records = [
            dict(base, type="user", timestamp="2026-01-02T03:04:05.000Z",
                 message={"role": "user", "content": "Refactor the tokenizer <system-reminder>hidden</system-reminder>"}),
            dict(base, type="assistant", timestamp="2026-01-02T03:04:06.000Z",
                 message={"role": "assistant", "content": [{"type": "text", "text": "Reading the file first."}]}),
            dict(base, type="assistant", timestamp="2026-01-02T03:04:07.000Z",
                 message={"role": "assistant", "content": [
                     {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "cat tokenizer.rs"}}]}),
            dict(base, type="user", timestamp="2026-01-02T03:04:08.000Z",
                 message={"role": "user", "content": [
                     {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "x" * 1234}]}]}),
            dict(base, type="user", isMeta=True, timestamp="2026-01-02T03:04:09.000Z",
                 message={"role": "user", "content": "meta caveat text"}),
            dict(base, type="user", timestamp="2026-01-02T03:05:00.000Z",
                 message={"role": "user", "content": "Now add tests"}),
            dict(base, type="assistant", timestamp="2026-01-02T03:05:01.000Z",
                 message={"role": "assistant", "content": [{"type": "text", "text": "Tests added."}]}),
            dict(base, type="assistant", isSidechain=True, timestamp="2026-01-02T03:05:02.000Z",
                 message={"role": "assistant", "content": [{"type": "text", "text": "sidechain chatter"}]}),
            {"type": "custom-title", "customTitle": "Tokenizer refactor", "sessionId": CLAUDE_ID},
        ]
        write_jsonl(os.path.join(cls.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID + ".jsonl"), records)
        mix = {"sessionId": CLAUDE_MIX_ID, "cwd": "/work/alpha", "isSidechain": False}

        def user(content, second, **extra):
            return dict(mix, type="user", timestamp="2026-01-03T00:00:%02d.000Z" % second,
                        message={"role": "user", "content": content}, **extra)

        def assistant(blocks, second):
            return dict(mix, type="assistant", timestamp="2026-01-03T00:00:%02d.000Z" % second,
                        message={"role": "assistant", "content": blocks})

        write_jsonl(os.path.join(cls.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_MIX_ID + ".jsonl"), [
            {"type": "ai-title", "aiTitle": "Mixed records", "sessionId": CLAUDE_MIX_ID},
            assistant([{"type": "text", "text": "Preamble before any user message."}], 0),
            user("<command-name>/review</command-name>\n<command-message>review</command-message>\n"
                 "<command-args>src/ --strict</command-args>", 1),
            assistant([{"type": "thinking", "thinking": "Weighing options.\nSecond line.\n\n"},
                       {"type": "text", "text": "\nStarting the review.\n"}], 2),
            assistant([{"type": "tool_use", "id": "t1", "name": "TodoWrite",
                        "input": {"todos": [{"content": "一つ目", "done": False}], "merge": True, "ratio": 0.5}},
                       {"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "/work/alpha/src/lib.rs"}},
                       {"type": "tool_use", "id": "t3", "name": "Bash",
                        "input": {"command": "printf 'a\\n'   &&   ls", "description": "list"}},
                       {"type": "tool_use", "id": "t4", "name": "Empty"}], 3),
            user([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                  {"type": "tool_result", "tool_use_id": "t2",
                   "content": [{"type": "text", "text": "```rust\nfn main() {}\n```\n" + "line\n" * 300},
                               {"type": "image", "source": {"type": "base64"}}]},
                  {"type": "tool_result", "tool_use_id": "t3", "content": ""},
                  {"type": "tool_result", "tool_use_id": "unknown", "content": "orphan output"}], 4),
            user("<task-notification>\n<status>completed</status>\n</task-notification>", 5),
            user([{"type": "text", "text": "[Request interrupted by user]"}], 6),
            user([{"type": "text", "text": "Look at this"}, {"type": "image", "source": {}}], 7),
            assistant([{"type": "text", "text": "Seen. " + "Long answer. " * 40}], 8),
            user("Summary of everything so far.", 9, isCompactSummary=True),
            user("続けて\u3000ください", 10),
            assistant("A plain string answer.", 11),
            {"type": "agent-name", "agentName": "mixed-agent", "sessionId": CLAUDE_MIX_ID},
        ])
        # Half a surrogate pair, as left by output cut inside an emoji.
        with open(os.path.join(cls.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_MIX_ID + ".jsonl"),
                  "a", encoding="utf-8") as handle:
            handle.write('{"type":"user","sessionId":"%s","timestamp":"2026-01-03T00:00:12.000Z",'
                         '"message":{"role":"user","content":"cut here \\ud83d"}}\n' % CLAUDE_MIX_ID)

        desktop = os.path.join(cls.env["SESSION_READER_CLAUDE_DESKTOP_DIR"], "claude-code-sessions", "acct", "org")
        os.makedirs(desktop)
        with open(os.path.join(desktop, CLAUDE_LOCAL + ".json"), "w", encoding="utf-8") as handle:
            json.dump({"sessionId": CLAUDE_LOCAL, "cliSessionId": CLAUDE_ID, "title": "デスクトップ側の名前",
                       "cwd": "/work/moved", "originCwd": "/work/alpha"}, handle)

        projects = os.path.join(cls.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha")
        think = {"sessionId": CLAUDE_THINK_ID, "cwd": "/work/alpha"}
        write_jsonl(os.path.join(projects, CLAUDE_THINK_ID + ".jsonl"), [
            dict(think, type="user", message={"role": "user", "content": "質問A"}),
            dict(think, type="assistant", message={"role": "assistant", "content": [{"type": "thinking", "thinking": "考え中"}]}),
            dict(think, type="user", message={"role": "user", "content": "<system-reminder>only a reminder</system-reminder>"}),
            dict(think, type="user", message={"role": "user", "content": "質問B"}),
            dict(think, type="assistant", message={"role": "assistant", "content": [{"type": "text", "text": "回答B"}]}),
        ])
        mixed_side = {"sessionId": CLAUDE_ID, "cwd": "/work/alpha", "isSidechain": True, "agentId": "def"}
        write_jsonl(os.path.join(projects, CLAUDE_ID, "subagents", "agent-def.jsonl"), [
            {"type": "user", "sessionId": CLAUDE_ID, "isMeta": True, "message": {"role": "user", "content": "harness preface"}},
            dict(mixed_side, type="user", message={"role": "user", "content": "子への別の依頼"}),
            dict(mixed_side, type="assistant", message={"role": "assistant", "content": [{"type": "text", "text": "子の別の回答"}]}),
        ])
        side = {"sessionId": CLAUDE_ID, "cwd": "/work/alpha", "isSidechain": True, "agentId": "abc"}
        write_jsonl(os.path.join(projects, CLAUDE_ID, "subagents", "agent-abc.jsonl"), [
            dict(side, type="user", message={"role": "user", "content": "子への依頼"}),
            dict(side, type="assistant", message={"role": "assistant", "content": [{"type": "text", "text": "子の回答"}]}),
        ])

    @classmethod
    def build_codex(cls):
        home = cls.env["CODEX_HOME"]
        day = os.path.join(home, "sessions", "2026", "01", "02")

        def rollout(sid, user_text):
            path = os.path.join(day, "rollout-2026-01-02T03-04-05-%s.jsonl" % sid)
            write_jsonl(path, [
                {"timestamp": "2026-01-02T03:04:05Z", "type": "session_meta", "payload": {"id": sid, "cwd": "/work/beta"}},
                {"timestamp": "2026-01-02T03:04:05Z", "type": "response_item", "payload": {
                    "type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "<environment_context>\n<cwd>/work/beta</cwd>\n</environment_context>"}]}},
                {"timestamp": "2026-01-02T03:04:06Z", "type": "response_item", "payload": {
                    "type": "message", "role": "user", "content": [{"type": "input_text", "text": user_text}]}},
                {"timestamp": "2026-01-02T03:04:07Z", "type": "response_item", "payload": {
                    "type": "function_call", "name": "shell", "call_id": "call_1",
                    "arguments": json.dumps({"command": ["bash", "-lc", "cargo test"]})}},
                {"timestamp": "2026-01-02T03:04:08Z", "type": "response_item", "payload": {
                    "type": "function_call_output", "call_id": "call_1",
                    "output": json.dumps({"output": "ok " * 100, "metadata": {"exit_code": 0}})}},
                {"timestamp": "2026-01-02T03:04:09Z", "type": "response_item", "payload": {
                    "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "All tests pass."}]}},
            ])
            return path

        recorded = rollout(CODEX_ID, "Run the test suite")
        if can_zst():
            compress_zst(recorded)  # the index below keeps the stale .jsonl path
        def item(second, **payload):
            return {"timestamp": "2026-01-03T00:00:%02dZ" % second, "type": "response_item", "payload": payload}

        mixed = os.path.join(day, "rollout-2026-01-03T00-00-00-%s.jsonl" % CODEX_MIX_ID)
        write_jsonl(mixed, [
            {"timestamp": "2026-01-03T00:00:00Z", "type": "session_meta", "payload": {"id": CODEX_MIX_ID}},
            item(1, type="message", role="developer", content=[{"type": "input_text", "text": "Developer rules."}]),
            item(2, type="message", role="user",
                 content=[{"type": "input_text", "text": "# AGENTS.md instructions for /work\n\nBe careful."}]),
            item(3, type="message", role="user",
                 content=[{"type": "input_text", "text": "パーサを直して"}, {"type": "input_image", "image_url": "data:"}]),
            item(4, type="reasoning", summary=[{"type": "summary_text", "text": "**Planning**\n\nRead first."}],
                 encrypted_content="gAAAA"),
            item(5, type="custom_tool_call", name="apply_patch", call_id="c1",
                 input="*** Begin Patch\n*** Update File: src/parser.rs\n@@\n-old\n+new\n*** End Patch"),
            item(6, type="custom_tool_call_output", call_id="c1", output="Success. Updated the following files:\nM src/parser.rs"),
            item(7, type="local_shell_call", call_id="c2", action={"type": "exec", "command": ["cargo", "check"]}),
            item(8, type="function_call_output", call_id="c2",
                 output=[{"type": "input_text", "text": "warning: unused"}, {"type": "input_image"}]),
            item(9, type="web_search_call", action={"type": "search", "query": "rust nom error handling"}),
            item(10, type="function_call", name="shell", call_id="c3", arguments="not json at all"),
            item(11, type="function_call_output", call_id="c3", output={"exit": 1, "stderr": "boom"}),
            item(12, type="function_call", name="view_image", call_id="c4", arguments=json.dumps({"detail": None})),
            {"timestamp": "2026-01-03T00:00:13Z", "type": "event_msg", "payload": {"type": "turn_aborted", "reason": "interrupted"}},
            item(14, type="message", role="user",
                 content=[{"type": "input_text", "text": "<turn_aborted>\nThe user interrupted.\n</turn_aborted>"}]),
            {"timestamp": "2026-01-03T00:00:15Z", "type": "compacted", "payload": {"message": "summary"}},
            item(16, type="message", role="user", content=[{"type": "input_text", "text": "もう一度"}]),
            item(17, type="agent_message", content=[{"type": "text", "text": "worker finished"}]),
            item(18, type="message", role="assistant", content=[{"type": "output_text", "text": "直しました。"}]),
        ])
        # Present on disk, absent from the index.
        write_jsonl(os.path.join(day, "rollout-2026-01-03T01-00-00-%s.jsonl" % CODEX_UNINDEXED_ID), [
            item(1, type="message", role="user",
                 content=[{"type": "input_text", "text": "<environment_context>\n<cwd>/work</cwd>\n</environment_context>"}]),
            item(2, type="message", role="user", content=[{"type": "input_text", "text": "<div>この要素を中央に寄せたい</div>"}]),
            item(3, type="message", role="assistant", content=[{"type": "output_text", "text": "flex を使います。"}]),
            item(4, type="message", role="user", content=[{"type": "input_text", "text": "<heartbeat>\ntick\n</heartbeat>"}]),
            item(5, type="message", role="user", content=[{"type": "input_text", "text": "テストも流して"}]),
            item(6, type="function_call", name="shell", call_id="t1", arguments=json.dumps({"command": ["bash", "-lc", "npm test"]})),
            item(7, type="function_call_output", call_id="t1", output=json.dumps({"output": "", "metadata": {"exit_code": 1}})),
            item(8, type="message", role="assistant", content=[{"type": "output_text", "text": "失敗しました。"}]),
        ])
        pair_indexed = rollout(CODEX_PAIR_INDEXED, "indexed half of a pair")
        rollout(CODEX_PAIR_UNINDEXED, "unindexed half of a pair")
        # A rollout whose file name carries the thread id and then a second id.
        write_jsonl(os.path.join(day, "rollout-2026-01-03T02-00-00-%s_%s.jsonl" % (CODEX_REPLACED_THREAD, CODEX_REPLACED_LOG)), [
            {"timestamp": "2026-01-03T02:00:00Z", "type": "session_meta", "payload": {"id": CODEX_REPLACED_THREAD}},
            item(1, type="message", role="user", content=[{"type": "input_text", "text": "置換後のログ"}]),
            item(2, type="message", role="user",
                 content=[{"type": "input_text", "text": "<heartbeat-monitor> の使い方を教えて"}]),
            item(3, type="message", role="assistant", content=[{"type": "output_text", "text": "説明します。"}]),
        ])
        linked = cls.build_codex_linked_logs(day, os.path.join(home, "archived_sessions"))
        sub_rollout = rollout(CODEX_SUB_ID, "Fix parser in the subagent")
        twin_a = rollout(CODEX_TWIN_A, "first twin")
        twin_b = rollout(CODEX_TWIN_B, "second twin")
        con = sqlite3.connect(os.path.join(home, "state_5.sqlite"))
        con.execute(
            "create table threads (id text primary key, rollout_path text, name text, title text, "
            "first_user_message text, cwd text, updated_at integer, archived integer, source text)"
        )
        rows = [
            (CODEX_ID, recorded, "Test suite run", "Run the test suite", "Run the test suite", "/work/beta", 1767323045, 0, "vscode"),
            (CODEX_TWIN_A, twin_a, "Fix parser", "first twin", "first twin", "/work/beta", 1767323046, 0, "cli"),
            (CODEX_TWIN_B, twin_b, "Fix parser", "second twin", "second twin", "/work/beta", 1767323047, 1, "cli"),
            (CODEX_MIX_ID, mixed, None, "パーサを直して", "パーサを直して", "/work/delta", 1767400000, 0, "vscode"),
            (CODEX_PAIR_INDEXED, pair_indexed, "Pair", "x", "x", "/work/beta", 1767400002, 0, "cli"),
            (CODEX_SUB_ID, sub_rollout, "Fix parser helper", "x", "x", "/work/beta", 1767400001, 0,
             '{"subagent":{"other":"guardian"}}'),
        ] + linked
        con.executemany("insert into threads values (?,?,?,?,?,?,?,?,?)", rows)
        con.commit()
        con.close()

    @classmethod
    def build_codex_linked_logs(cls, day, archive):
        """Logs that continue or replace other logs; returns their index rows."""

        def log(folder, hour, name, start, texts, base=None):
            """One question and one answer per text, with ordinals from start."""
            payload = {"id": name.split("_")[0]}
            if base:
                payload["history_base"] = {"thread_id": base[0], "end_ordinal_exclusive": base[1], "end_byte_offset": 1}
            records = [{"type": "session_meta", "payload": payload}]
            for text in texts:
                for role, said in (("user", text), ("assistant", text + " への回答")):
                    records.append({"type": "response_item", "payload": {
                        "type": "message", "role": role, "content": [{"type": "input_text", "text": said}]}})
            for number, record in enumerate(records):
                record.update(timestamp="2026-01-05T%02d:00:%02dZ" % (hour, number), ordinal=start + number)
            path = os.path.join(folder, "rollout-2026-01-05T%02d-00-00-%s.jsonl" % (hour, name))
            write_jsonl(path, records)
            return path

        absent = "0fff0000-0000-7000-8000-00000000000a"
        # One log id for two threads: the thread id has to match as well.
        second = "0fff0000-0000-7000-8000-00000000000f"
        parent = log(day, 1, CODEX_PARENT, 0, ["親の質問", "分岐後に親だけでした質問"])  # ordinals 0-4
        first = log(day, 2, CODEX_CHAIN, 3, ["子の質問", "取り消した質問"], (CODEX_PARENT, 3))  # 3-7
        if can_zst():
            compress_zst(first)
        chain = log(archive, 3, CODEX_CHAIN + "_" + CODEX_CHAIN_LOG, 6, ["書き直した質問"], (CODEX_CHAIN, 6))
        log(day, 4, CODEX_REBRANCH, 2, ["さらに前から分岐"], (CODEX_CHAIN, 2))  # before CHAIN's own records
        log(day, 4, CODEX_BASE_GONE, 5, ["前半のない質問"], (absent, 5))
        log(day, 4, CODEX_BASE_SHORT, 50, ["前半が短い質問"], (CODEX_PARENT, 50))
        log(day, 4, CODEX_BASE_LOOP, 3, ["自分を指す質問"], (CODEX_BASE_LOOP, 3))
        log(day, 5, CODEX_MOVED, 0, ["置換前の本文"])
        moved = log(archive, 6, CODEX_MOVED + "_" + second, 0, ["置換後の本文"])
        log(day, 5, CODEX_LOST, 0, ["置換前の本文"])
        log(archive, 5, CODEX_TWO_LOGS, 0, ["置換前の本文"])
        log(day, 6, CODEX_TWO_LOGS + "_" + second, 0, ["置換後の本文"])
        cls.chain_path, cls.moved_path = chain, moved
        cls.chain_bases = [parent, first + ".zst" if can_zst() else first]

        def row(sid, path, age):
            return (sid, path, "Linked %s" % sid[:4], "x", "x", "/work/linked", 1767400100 + age, 0, "cli")

        # The index still points at the folder each replacement was in before.
        return [
            row(CODEX_PARENT, parent, 0),
            row(CODEX_CHAIN, os.path.join(day, os.path.basename(chain)), 1),
            row(CODEX_MOVED, os.path.join(day, os.path.basename(moved)), 2),
            row(CODEX_LOST, os.path.join(day, "rollout-2026-01-05T06-00-00-%s_%s.jsonl" % (
                CODEX_LOST, "0fff0000-0000-7000-8000-0000000000ff")), 3),
        ]

    @classmethod
    def build_antigravity(cls):
        root = cls.env["SESSION_READER_ANTIGRAVITY_DIR"]

        def transcript(cid, steps):
            write_jsonl(os.path.join(root, "brain", cid, ".system_generated", "logs", "transcript_full.jsonl"), steps)

        steps = [
            {"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": "2026-01-02T03:04:05Z",
             "content": "<USER_REQUEST>\n計画を立てて\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n"
                        "The current local time is: 2026-01-02T12:04:05+09:00.\n</ADDITIONAL_METADATA>"},
            {"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-01-02T03:04:06Z",
             "thinking": "private reasoning",
             "tool_calls": [{"name": "read_file", "args": {"Path": "/work/gamma/a.md"}},
                            {"name": "run_command", "args": {"CommandLine": "ls"}}]},
            {"step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE", "created_at": "2026-01-02T03:04:07Z", "content": "a" * 50},
            {"step_index": 3, "source": "MODEL", "type": "GENERIC", "status": "DONE", "created_at": "2026-01-02T03:04:08Z", "content": "b" * 70},
            {"step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-01-02T03:04:09Z",
             "content": "計画は次のとおりです。"},
        ]
        for number in range(2, 9):
            steps.append({"step_index": 3 + 2 * number, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
                          "created_at": "2026-01-02T04:00:00Z", "content": "<USER_REQUEST>\n質問 %d\n</USER_REQUEST>" % number
                          + (QUOTE_METADATA if number == 2 else "")})
            steps.append({"step_index": 4 + 2 * number, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                          "created_at": "2026-01-02T04:00:01Z", "content": "回答 %d\n" % number + "本文の行\n" * 20})
        transcript(AGY_ID, steps)

        def step(index, kind, **fields):
            source = {"USER_INPUT": "USER_EXPLICIT", "SYSTEM_MESSAGE": "SYSTEM"}.get(kind, "MODEL")
            return dict({"step_index": index, "source": source, "type": kind, "status": "DONE",
                         "created_at": "2026-01-03T00:00:%02dZ" % index}, **fields)

        transcript(AGY_MIX_ID, [
            step(0, "SYSTEM_MESSAGE", content="Workspace opened.\nSecond line."),
            step(1, "USER_INPUT", content="no wrapper here", media=[{"mime": "image/png"}]),
            step(2, "PLANNER_RESPONSE", thinking="thinking\n\n", content="見てみます。", model="m", tool_calls=[
                {"name": "edit_file", "args": {"TargetFile": "/work/gamma/a.md", "Edits": [{"old": "a", "new": "b"}]}},
                {"name": "update_focus", "args": {"Focus": {"title": "step"}, "Done": True}},
                {"name": "bare"}]),
            step(3, "GENERIC", content="Created At: 2026-01-03\nedited"),
            step(4, "GENERIC", content="", error="permission denied"),
            step(5, "USER_INPUT", content="<USER_REQUEST>\n次へ\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nx\n</USER_SETTINGS_CHANGE>"),
            step(6, "GENERIC", content="stray result with no call"),
            step(7, "PLANNER_RESPONSE", content="終わりました。"),
        ])
        con = sqlite3.connect(os.path.join(root, "conversation_summaries.db"))
        con.execute("create table conversation_summaries (conversation_id text primary key, title text, workspace_uris text)")
        con.execute("insert into conversation_summaries values (?,?,?)", (AGY_ID, "開発計画の策定", '["file:///work/gamma"]'))
        con.execute("insert into conversation_summaries values (?,?,?)", (AGY_MIX_ID, "Straße plan", ""))
        con.commit()
        con.close()

        transcript(AGY_NO_DB_ID, steps[:1])
        os.makedirs(os.path.join(root, "annotations"))
        escaped = "".join("\\%03o" % byte for byte in "注釈の題名".encode("utf-8"))
        with open(os.path.join(root, "annotations", AGY_NO_DB_ID + ".pbtxt"), "w", encoding="utf-8") as handle:
            handle.write('title:"%s"  last_user_view_time:{seconds:1}' % escaped)

    def run_cli(self, *argv, cwd=None):
        return run_binary(argv, cwd) if BIN else run_python(argv, cwd)


class ClaudeTests(StoreFixture):
    def test_copies_with_the_same_id_and_mtime_keep_both_projects_in_order(self):
        sid = "88888888-8888-4888-8888-888888888883"
        projects = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects")
        copies = ["-work-copy-b", "-work-copy-a"]
        for project in copies:
            folder = os.path.join(projects, project)
            path = os.path.join(folder, sid + ".jsonl")
            write_jsonl(path, [{"type": "custom-title", "customTitle": project}])
            self.addCleanup(shutil.rmtree, folder)
            os.utime(path, (1_900_000_000, 1_900_000_000))
        expected = [name for name in os.listdir(projects) if name in copies]
        for args, status in [(("list", "--query", "work-copy"), 0), (("resolve", sid), sr.EXIT_AMBIGUOUS)]:
            code, out, err = self.run_cli(*args, "--tool", "claude", "--json")
            self.assertEqual((code, err), (status, ""))
            rows = json.loads(out) if args[0] == "list" else json.loads(out)["sessions"]
            self.assertEqual([(row["id"], row["title"]) for row in rows], [(sid, name) for name in expected])

    def test_reads_by_id_with_dialogue_defaults(self):
        code, out, _ = self.run_cli(CLAUDE_ID)
        self.assertEqual(code, 0)
        self.assertIn("# Tokenizer refactor", out)
        self.assertIn("Refactor the tokenizer", out)
        self.assertNotIn("hidden", out)  # system-reminder stripped
        self.assertIn("- → Bash: cat tokenizer.rs  (output 1,234 chars, not shown)", out)
        self.assertNotIn("xxxx", out)
        self.assertNotIn("meta caveat", out)
        self.assertNotIn("sidechain chatter", out)
        self.assertIn("turns: all 2", out)

    def test_desktop_id_and_either_name_resolve_to_same_session(self):
        for ref in (CLAUDE_LOCAL, "Tokenizer refactor", "デスクトップ側の名前", "tokenizer"):
            code, out, err = self.run_cli("resolve", ref, "--json")
            self.assertEqual(code, 0, err)
            self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [CLAUDE_ID], ref)

    def test_desktop_record_without_cli_id_reports_no_transcript(self):
        local_id = "local_22222222-2222-4222-8222-222222222223"
        folder = os.path.join(self.env["SESSION_READER_CLAUDE_DESKTOP_DIR"], "claude-code-sessions", "acct", "org")
        path = os.path.join(folder, local_id + ".json")
        self.addCleanup(os.remove, path)
        error = "Claude desktop session %s (untitled) has no transcript file under %s\n" % (
            local_id, os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects"))
        for record in (None, [], "text", 42, False, {}):
            with self.subTest(record=record):
                with open(path, "w", encoding="utf-8") as handle:
                    json.dump(record, handle)
                self.assertEqual(self.run_cli("resolve", local_id, "--json"), (3, "", error))

    def test_nonobject_desktop_copy_keeps_the_valid_records_cwd(self):
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, SESSION_READER_CLAUDE_DESKTOP_DIR=root):
            paths = []
            for profile in ("first", "second"):
                folder = os.path.join(root, "claude-code-sessions", profile, "org")
                os.makedirs(folder)
                paths.append(os.path.join(folder, CLAUDE_LOCAL + ".json"))
            valid = {"cliSessionId": CLAUDE_ID, "cwd": "/work/moved"}
            for records in ((valid, None), (None, valid)):
                with self.subTest(records=records):
                    for path, record in zip(paths, records):
                        with open(path, "w", encoding="utf-8") as handle:
                            json.dump(record, handle)
                    args = ("--tool", "claude", "--cwd", "/work/moved")
                    code, out, err = self.run_cli("list", "--json", *args)
                    self.assertEqual((code, err), (0, ""))
                    self.assertEqual([(row["id"], row["cwd"]) for row in json.loads(out)], [(CLAUDE_ID, "/work/moved")])
                    code, out, err = self.run_cli("search", "Refactor the tokenizer", *args)
                    self.assertEqual((code, err), (0, ""))
                    self.assertIn("1 session matched", out)
                    self.assertIn("- cwd: /work/moved", out)

    def test_desktop_id_belongs_to_claude_alone(self):
        code, out, err = self.run_cli("resolve", CLAUDE_LOCAL, "--tool", "claude", "--json")
        self.assertEqual(code, 0, err)
        self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [CLAUDE_ID])
        for tool in ("codex", "antigravity"):
            with self.subTest(tool=tool):
                code, out, err = self.run_cli(CLAUDE_LOCAL, "--tool", tool, "--stdout")
                self.assertEqual((code, out), (sr.EXIT_NOT_FOUND, ""))
                self.assertIn('no session matches "%s"' % CLAUDE_LOCAL, err)

    def test_detail_levels_and_turn_slices(self):
        _, tools, _ = self.run_cli(CLAUDE_ID, "--detail", "tools")
        self.assertIn("x" * sr.RESULT_EXCERPT, tools)
        self.assertIn("(600 of 1,234 chars shown)", tools)
        _, full, _ = self.run_cli(CLAUDE_ID, "--detail", "full")
        self.assertIn("x" * 1234, full)
        self.assertIn("meta caveat", full)
        _, second, _ = self.run_cli(CLAUDE_ID, "--turns", "2")
        self.assertIn("Now add tests", second)
        self.assertNotIn("Refactor the tokenizer", second)
        _, tail, _ = self.run_cli(CLAUDE_ID, "--tail", "1")
        self.assertIn("turns: 2-2 of 2", tail)

    def test_mixed_records(self):
        code, out, err = self.run_cli(CLAUDE_MIX_ID, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertIn("# Mixed records", out)
        self.assertIn("- also known as: mixed-agent", out)
        self.assertIn("## Before the first user message", out)
        self.assertIn("/review src/ --strict", out)
        self.assertIn("- → Read: /work/alpha/src/lib.rs  (output 1,533 chars, not shown)", out)
        self.assertIn("> [note] [Request interrupted by user]", out)
        self.assertIn("> [note] context compacted here", out)
        self.assertNotIn("Summary of everything", out)
        self.assertNotIn("task-notification", out)
        self.assertIn("cut here \ufffd", out)

    def test_transcript_path_is_accepted(self):
        path = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID + ".jsonl")
        code, out, _ = self.run_cli(path)
        self.assertEqual(code, 0)
        self.assertIn("# Tokenizer refactor", out)

    def test_a_session_that_went_on_in_a_new_file_names_the_other_one(self):
        parent, child, old_form = "aaaa0001-0000-4000-8000-000000000001", "aaaa0002-0000-4000-8000-000000000002", "aaaa0003-0000-4000-8000-000000000003"
        fork, journal, twin = "aaaa0004-0000-4000-8000-000000000004", "aaaa0005-0000-4000-8000-000000000005", "aaaa0006-0000-4000-8000-000000000006"
        copy = "aaaa0007-0000-4000-8000-000000000007"
        folder = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-lineage")
        outside = os.path.join(self.root, "lineage-copies")

        def said(sid, kind, text, second, **extra):
            return dict({"type": kind, "sessionId": sid, "cwd": "/work/lineage", "timestamp": "2026-03-04T05:06:%02d.000Z" % second,
                         "message": {"role": kind, "content": text}}, **extra)

        def turns(sid, summary):
            opening = [said(sid, "user", "Summary of the earlier turns", 1, isCompactSummary=True)] if summary else []
            return opening + [said(sid, "user", "Go on", 2), said(sid, "assistant", "Going on.", 3)]

        def derived(sid, *steps):
            return {"type": "derived-from", "v": 1, "sessionId": sid, "sessions": [
                {"type": "unknown", "id": None, "via": "launch", "started": other} if via == "launch"
                else {"type": "claude_code_session", "id": other, "via": via} for other, via in steps]}

        def went_on(sid, origin):
            return [(origin, "launch"), (origin, "compact"), (origin, "fork"), (sid, "launch")]

        # The record that names the parent ends past the part of a sibling
        # that is looked at first, and the harness speaks before the summary.
        record = derived(twin, *went_on(twin, parent))
        line = json.dumps(record, ensure_ascii=False)
        padding = {"type": "mode", "mode": ""}
        # write_jsonl ends a line the way the platform does.
        ending = len(os.linesep)
        padding["mode"] = "x" * (8192 - line.index(parent) - len(parent) - len(json.dumps(padding)) - ending)
        self.assertEqual(len(json.dumps(padding)) + ending + line.index(parent) + len(parent), 8192)
        self.assertGreater(len(json.dumps(padding)) + ending + len(line), 8192)
        logs = {
            parent: turns(parent, False),
            # Compacted, then continued in a new file; later compacted in place.
            child: [derived(child, *went_on(child, parent))] + turns(child, True)
            + [derived(child, *went_on(child, parent), (child, "compact")), said(child, "user", "A second summary", 4, isCompactSummary=True),
               said(child, "user", "And on", 5), said(child, "assistant", "Done.", 6)],
            twin: [padding, record, said(twin, "user", "harness preface", 0, isMeta=True),
                   said(twin, "user", "<system-reminder>a notice</system-reminder>", 0)] + turns(twin, True),
            # The record of an older client ends with the fork.
            old_form: [derived(old_form, (child, "compact"), (child, "fork"))] + turns(old_form, True),
            # A fork holds the turns of its parent: nothing is elsewhere,
            # even when the parent's turns start from a summary.
            fork: [derived(fork, (parent, "launch"), (parent, "fork"), (fork, "launch"))] + turns(fork, False),
            copy: [derived(copy, *went_on(child, parent), (child, "fork"), (copy, "launch"))] + turns(copy, True),
            # The record lists other things the process did; none of them made this session.
            journal: [derived(journal, (parent, "launch"), (parent, "compact"), (parent, "fork"), (parent, "clear"), (parent, "launch"),
                              (journal, "launch"))] + turns(journal, True),
        }
        for sid, records in logs.items():
            write_jsonl(os.path.join(folder, sid + ".jsonl"), records)
        follows = "- follows: %s (earlier turns, not included here)"
        followed = "- followed by: %s (later turns, not included here)"
        starts = "> [note] this transcript starts from a summary; the earlier turns are not in this file"
        compacted = "> [note] context compacted here; earlier turns above remain in this transcript"

        def about_others(out):
            return [line for line in out.split("\n## ")[0].splitlines() if line.startswith("- follow")]

        os.makedirs(outside)
        renamed = os.path.join(outside, "export-%s.jsonl" % child)
        kept = os.path.join(outside, parent + ".jsonl")
        shutil.copyfile(os.path.join(folder, child + ".jsonl"), renamed)
        # A copy beside the session it holds does not make two of it.
        shutil.copyfile(renamed, os.path.join(folder, "export-%s.jsonl" % child))
        shutil.copyfile(os.path.join(folder, parent + ".jsonl"), kept)
        with open(renamed, "rb") as handle:
            before = handle.read()
        try:
            shown = {sid: self.run_cli(sid, "--stdout") for sid in logs}
            _, tail, _ = self.run_cli(child, "--tail", "1", "--stdout")
            # Found by a path: a bare file name, and a file named otherwise.
            _, bare, _ = self.run_cli(parent + ".jsonl", "--tool", "claude", "--stdout", cwd=folder)
            _, by_other_name, _ = self.run_cli(renamed, "--stdout")
            refused = self.run_cli(kept, "--out", renamed)
            with open(renamed, "rb") as handle:
                after = handle.read()
        finally:
            shutil.rmtree(folder)
            shutil.rmtree(outside)
        for sid, (code, _, err) in shown.items():
            self.assertEqual(code, 0, err)
        header = {sid: about_others(out) for sid, (_, out, _) in shown.items()}
        self.assertEqual(header, {
            parent: [followed % child, followed % twin],
            child: [follows % parent, followed % old_form],
            twin: [follows % parent],
            old_form: [follows % child],
            fork: [],
            copy: [],
            journal: [],
        })
        self.assertEqual(about_others(tail), header[child])
        self.assertEqual(about_others(bare), header[parent])
        self.assertEqual(about_others(by_other_name), [follows % parent])
        notes = {sid: [line for line in out.splitlines() if line.startswith("> [note]")] for sid, (_, out, _) in shown.items()}
        self.assertEqual(notes, {parent: [], child: [starts, compacted], twin: [starts], old_form: [starts], fork: [], copy: [starts],
                                 journal: [starts]})
        # The lines sit with the others about the transcript, before the turns.
        lines = shown[child][1].splitlines()
        self.assertLess(lines.index(follows % parent), lines.index(followed % old_form))
        self.assertTrue(lines[lines.index(followed % old_form) + 1].startswith("- turns: "))
        # A session that was read to learn it follows is not to be replaced.
        self.assertEqual((refused[0], refused[1], after), (sr.EXIT_ERROR, "", before))
        self.assertIn("--out points at the transcript being read", refused[2])


class CodexTests(StoreFixture):
    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_deep_link_reads_compressed_rollout_behind_stale_index_path(self):
        code, out, err = self.run_cli("codex://threads/" + CODEX_ID)
        self.assertEqual(code, 0, err)
        self.assertIn(".jsonl.zst", out)
        self.assertIn("# Test suite run", out)
        self.assertIn("Run the test suite", out)
        self.assertNotIn("environment_context", out)
        self.assertIn("- → shell: cargo test  (output 300 chars, not shown)", out)
        self.assertIn("All tests pass.", out)

    def test_duplicate_name_lists_candidates_instead_of_guessing(self):
        code, out, err = self.run_cli("Fix parser")
        self.assertEqual(code, sr.EXIT_AMBIGUOUS)
        self.assertEqual(out, "")
        self.assertIn(CODEX_TWIN_A, err)
        self.assertIn(CODEX_TWIN_B, err)
        self.assertIn("[archived]", err)

    def test_unknown_reference_is_not_found(self):
        code, _, err = self.run_cli("no such session anywhere")
        self.assertEqual(code, sr.EXIT_NOT_FOUND)
        self.assertIn("no session matches", err)

    def test_subagent_threads_need_all_for_name_search(self):
        _, out, _ = self.run_cli("list", "--query", "parser helper", "--json")
        self.assertEqual(json.loads(out), [])
        _, out, _ = self.run_cli("list", "--query", "parser helper", "--all", "--json")
        self.assertEqual([(s["id"], s["note"]) for s in json.loads(out)], [(CODEX_SUB_ID, "subagent")])

    def test_unnamed_thread_is_found_by_its_first_message(self):
        code, out, err = self.run_cli(CODEX_MIX_ID)
        self.assertEqual(code, 0, err)
        self.assertIn("# パーサを直して", out)
        self.assertNotIn("also known as", out)
        self.assertNotIn("AGENTS.md", out)
        self.assertIn("> [note] turn aborted (interrupted)", out)
        self.assertIn("- → apply_patch: *** Begin Patch *** Update File: src/parser.rs", out)
        self.assertIn("- → shell: cargo check  (output 23 chars, not shown)", out)
        self.assertIn("- → web_search: rust nom error handling", out)

    def test_falls_back_to_file_scan_without_index(self):
        index = os.path.join(self.env["CODEX_HOME"], "state_5.sqlite")
        os.rename(index, index + ".away")
        try:
            code, out, _ = self.run_cli("resolve", CODEX_TWIN_A)
            self.assertEqual(code, 0)
            self.assertIn(CODEX_TWIN_A, out)
        finally:
            os.rename(index + ".away", index)


class MessageAndIndexTests(StoreFixture):
    def test_messages_preserve_dialogue_except_for_call_lines(self):
        for ref in (CLAUDE_ID, CLAUDE_MIX_ID, CODEX_MIX_ID, AGY_ID, AGY_MIX_ID):
            with self.subTest(ref=ref):
                code, dialogue, err = self.run_cli(ref, "--stdout")
                self.assertEqual((code, err), (0, ""))

                def count_calls(match):
                    count = len(match.group().splitlines())
                    return "- → %d tool %s, not shown\n" % (count, "call" if count == 1 else "calls")

                expected = re.sub(r"(?:^- → .*\n)+", count_calls, dialogue, flags=re.MULTILINE)
                expected = expected.replace(" · detail: dialogue\n", " · detail: messages\n", 1)
                self.assertEqual(self.run_cli(ref, "--detail", "messages", "--stdout"), (0, expected, ""))

    def test_calls_group_across_hidden_events_but_stop_at_speech_and_notes(self):
        path = os.path.join(self.root, "calls.jsonl")
        call = {"type": "tool_use", "name": "Read"}
        def message(role, content, **extra):
            return dict(type=role, message={"content": content}, **extra)
        write_jsonl(path, [
            message("user", "Earlier conversation", isCompactSummary=True),
            message("user", "question"),
            message("assistant", [call] * 1233),
            message("user", [{"type": "tool_result", "content": "result"}]),
            message("assistant", [{"type": "thinking", "thinking": "thinking"}, call,
                                  {"type": "text", "text": "progress"}, call]),
            message("user", "[Request interrupted by user]"),
            message("assistant", [call]),
        ])
        code, out, err = self.run_cli(path, "--tool", "claude", "--stdout", "--detail", "messages")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("> [note] this transcript starts from a summary", out)
        self.assertIn("- → 1,234 tool calls, not shown\n\nprogress\n\n- → 1 tool call, not shown\n\n"
                      "> [note] [Request interrupted by user]\n\n- → 1 tool call, not shown\n", out)

    def final(self, *records):
        path = os.path.join(self.root, "final.jsonl")
        write_jsonl(path, [dict(type=role, message={"content": content}) for role, content in records])
        code, out, err = self.run_cli(path, "--tool", "claude", "--stdout", "--detail", "final")
        self.assertEqual((code, err), (0, ""))
        self.assertIn(" · detail: final\n", out)
        return out.split("\n\n## ", 1)[1]

    def test_final_shows_each_request_and_the_last_message(self):
        call = {"type": "tool_use", "name": "Read"}
        def text(words):
            return {"type": "text", "text": words}
        self.assertEqual(
            self.final(
                ("user", "first request"),
                ("assistant", [text("looking"), call, call]),
                ("assistant", [text("found it"), call]),
                # One message, recorded in pieces.
                ("assistant", [text("**Done.**")]), ("assistant", [{"type": "thinking", "thinking": "hm"}, text("Details.")]),
                ("user", "second request"),
                ("assistant", [text("only answer")]),
            ),
            "Turn 1\n\n### User\n\nfirst request\n\n### Assistant\n\n- → 2 messages and 3 tool calls, not shown\n\n"
            "**Done.**\n\nDetails.\n\n## Turn 2\n\n### User\n\nsecond request\n\n### Assistant\n\nonly answer\n")

    def test_final_counts_what_followed_the_last_message(self):
        call = {"type": "tool_use", "name": "Read"}
        # The turn may still be going on, or have been cut off.
        self.assertEqual(
            self.final(("user", "request"), ("assistant", [{"type": "text", "text": "on it"}, call]),
                       ("user", "[Request interrupted by user]"), ("assistant", [call] * 1000),
                       ("user", "next"), ("assistant", [call])),
            "Turn 1\n\n### User\n\nrequest\n\n### Assistant\n\non it\n\n- → 1 tool call, not shown\n\n"
            "> [note] [Request interrupted by user]\n\n- → 1,000 tool calls, not shown\n\n"
            "## Turn 2\n\n### User\n\nnext\n\n### Assistant\n\n- → 1 tool call, not shown\n")

    def test_final_keeps_a_report_that_something_followed(self):
        call = {"type": "tool_use", "name": "Read"}
        def text(words):
            return {"type": "text", "text": words}
        # The assistant had ended its answer, and was set to work again.
        for role, notice in (("user", "<task-notification>done</task-notification>"),
                             ("user", "<system-reminder>a message came</system-reminder>")):
            with self.subTest(notice=notice):
                self.assertEqual(
                    self.final(
                        ("user", "request"),
                        ("assistant", [text("looking"), call]),
                        ("assistant", [text("**Do not merge.**")]), ("assistant", [text("Two bugs.")]),
                        (role, notice),
                        ("assistant", [text("checking"), call]),
                        ("user", [{"type": "tool_result", "content": "result"}]),
                        ("assistant", [text("Lint passed too.")]),
                    ),
                    "Turn 1\n\n### User\n\nrequest\n\n### Assistant\n\n- → 1 message and 1 tool call, not shown\n\n"
                    "**Do not merge.**\n\nTwo bugs.\n\n- → 1 message and 1 tool call, not shown\n\nLint passed too.\n")
        # A notice while a tool is at work does not end an answer.
        self.assertEqual(
            self.final(("user", "request"), ("assistant", [text("looking"), call]),
                       ("user", "<task-notification>done</task-notification>"), ("assistant", [text("Done.")])),
            "Turn 1\n\n### User\n\nrequest\n\n### Assistant\n\n- → 1 message and 1 tool call, not shown\n\nDone.\n")

    def test_final_reads_the_reports_of_the_other_tools(self):
        def item(**payload):
            return {"type": "response_item", "payload": payload}
        def said(role, words):
            return item(type="message", role=role, content=[{"type": "text", "text": words}])
        codex_call = item(type="function_call", name="shell", call_id="c", arguments="{}")
        def step(kind, content, *calls):
            return {"type": kind, "content": content, "tool_calls": [{"name": name} for name in calls]}
        for tool, records in (
            ("codex", [said("user", "request"), said("assistant", "looking"), codex_call, said("assistant", "Do not merge."),
                       item(type="agent_message", content=[{"type": "text", "text": "worker finished"}]),
                       said("assistant", "checking"), codex_call, said("assistant", "Lint passed too.")]),
            # What another thread asks is recorded as a result of no call.
            ("codex", [said("user", "request"), said("assistant", "looking"), codex_call,
                       item(type="function_call_output", call_id="c", output="found"), said("assistant", "Do not merge."),
                       item(type="function_call_output", name="send_message_to_thread", output="<codex_delegation>more"),
                       # The result of a call does not end an answer.
                       said("assistant", "checking"), item(type="function_call_output", call_id="c", output="ok"),
                       codex_call, said("assistant", "Lint passed too.")]),
            ("antigravity", [step("USER_INPUT", "request"), step("PLANNER_RESPONSE", "looking", "shell"),
                             step("PLANNER_RESPONSE", "Do not merge."), step("SYSTEM_MESSAGE", "task finished"),
                             step("PLANNER_RESPONSE", "checking", "shell"), step("PLANNER_RESPONSE", "Lint passed too.")]),
        ):
            with self.subTest(tool=tool):
                path = os.path.join(self.root, "final-%s.jsonl" % tool)
                write_jsonl(path, records)
                code, out, err = self.run_cli(path, "--tool", tool, "--stdout", "--detail", "final")
                self.assertEqual((code, err), (0, ""))
                self.assertEqual(
                    out.split("\n\n## ", 1)[1],
                    "Turn 1\n\n### User\n\nrequest\n\n### Assistant\n\n- → 1 message and 1 tool call, not shown\n\n"
                    "Do not merge.\n\n- → 1 message and 1 tool call, not shown\n\nLint passed too.\n")

    def test_final_keeps_the_notes_of_messages(self):
        for ref in (CLAUDE_ID, CLAUDE_MIX_ID, CODEX_MIX_ID, AGY_ID, AGY_MIX_ID):
            with self.subTest(ref=ref):
                kept = []
                for detail in ("messages", "final"):
                    code, out, err = self.run_cli(ref, "--detail", detail, "--stdout")
                    self.assertEqual((code, err), (0, ""))
                    kept.append(re.findall(r"^(?:## |> \[note\]).*", out, re.MULTILINE))
                self.assertEqual(*kept)

    def test_only_a_spill_nobody_asked_for_is_noted(self):
        note = ("note: the transcript went to a file; standard output has only the index. "
                "Add --stdout to pipe the transcript.\n")
        target = os.path.join(self.root, "asked.md")
        for extra, expected in ((("--inline-limit", "10"), note), ((), ""), (("--stdout", "--inline-limit", "10"), ""),
                                (("--index", "--inline-limit", "10"), ""), (("--out", target, "--inline-limit", "10"), "")):
            with self.subTest(extra=extra):
                code, out, err = self.run_cli(AGY_ID, *extra)
                self.assertEqual((code, err), (0, expected))
                self.assertEqual("written to:" in out, bool(expected) or "--out" in extra)

    def test_index_matches_selected_transcript_without_writing_it(self):
        folder = os.path.join(self.env["TMPDIR"], "session-reader")
        for detail, selection in (
            ("messages", ("--tail", "2")), ("messages", ("--turns", "2-3")),
            ("tools", ("--turns", "1-2")), ("full", ("--turns", "1-2")),
        ):
            args = (AGY_ID, "--detail", detail, *selection)
            code, document, err = self.run_cli(*args, "--stdout")
            self.assertEqual((code, err), (0, ""))
            code, report, err = self.run_cli(*args, "--index", "--inline-limit", "0", "--out", "")
            self.assertEqual((code, err), (0, ""))
            header = document.rstrip("\n").split("\n\n## ", 1)[0]
            preface, index = report.split("## Index\n")
            self.assertEqual(preface, header + "\n\nIndex only (%s chars, %d lines); no transcript was printed or written.\n"
                             "Re-run without --index to read it: add --turns A-B / --tail N for a slice, or --out <path> for a file.\n\n"
                             % (format(len(document), ","), document.count("\n")))
            lines = document.splitlines()
            entries = index.strip().splitlines()
            starts = [i for i, line in enumerate(lines, 1) if line.startswith("## Turn ")]
            self.assertEqual(len(entries), len(starts))
            for entry, start, end in zip(entries, starts, [s - 2 for s in starts[1:]] + [len(lines)]):
                number = lines[start - 1].split()[2]
                size = len("\n".join(lines[start - 1:end]))
                self.assertTrue(entry.startswith("- Turn %s · L%d-L%d · %s chars · " %
                                                 (number, start, end, format(size, ","))), entry)
        self.assertFalse(os.path.exists(folder))

    def test_only_explicit_index_lists_every_turn(self):
        path = os.path.join(self.root, "many.jsonl")
        write_jsonl(path, [dict(type=role, message={"content": text}) for _ in range(83)
                           for role, text in [("user", "question"), ("assistant", "answer")]])
        for options, expected in [(("--index",), list(range(1, 84))),
                                  (("--out", os.path.join(self.root, "many.md")), list(range(1, 41)) + list(range(44, 84)))]:
            code, out, err = self.run_cli(path, "--tool", "claude", *options)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual([int(n) for n in re.findall(r"^- Turn (\d+) ·", out, re.MULTILINE)], expected)

    def test_index_output_conflicts_are_usage_errors(self):
        target = os.path.join(self.root, "conflict.md")
        for extra in (("--stdout",), ("--out", target)):
            code, out, err = self.run_cli(CLAUDE_ID, "--index", *extra)
            self.assertEqual((code, out), (2, ""))
            self.assertIn("--index", err)
        self.assertFalse(os.path.exists(target))


class AntigravityTests(StoreFixture):
    def test_results_pair_with_calls_in_order(self):
        code, out, _ = self.run_cli(AGY_ID, "--turns", "1")
        self.assertEqual(code, 0)
        self.assertIn("# 開発計画の策定", out)
        self.assertIn("- cwd: /work/gamma", out)
        self.assertIn("計画を立てて", out)
        self.assertNotIn("ADDITIONAL_METADATA", out)
        self.assertNotIn("private reasoning", out)
        self.assertIn("- → read_file: /work/gamma/a.md  (output 50 chars, not shown)", out)
        self.assertIn("- → run_command: ls  (output 70 chars, not shown)", out)

    def test_quoted_text_from_metadata_is_kept(self):
        code, out, _ = self.run_cli(AGY_ID, "--turns", "2")
        self.assertEqual(code, 0)
        self.assertIn("質問 2\n\n[attached context]\nThe user has mentioned", out)
        self.assertIn("引用された一節", out)
        self.assertNotIn("current local time", out)

    def test_title_falls_back_to_annotation_file(self):
        code, out, err = self.run_cli("resolve", "注釈の題名")
        self.assertEqual(code, 0, err)
        self.assertIn(AGY_NO_DB_ID, out)

    def test_list_reads_annotation_title_escapes_and_whitespace(self):
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, SESSION_READER_ANTIGRAVITY_DIR=root):
            log = os.path.join(root, "brain", AGY_NO_DB_ID, ".system_generated", "logs", "transcript_full.jsonl")
            write_jsonl(log, [{"type": "USER_INPUT", "content": "hello"}])
            folder = os.path.join(root, "annotations")
            os.mkdir(folder)
            annotation = os.path.join(folder, AGY_NO_DB_ID + ".pbtxt")
            cases = [
                (br'title:"before\777after"', "before\ufffdafter"),
                (br'title:"before\400after"', "before\x00after"),
                (br'title:"before\8after"', "before8after"),
                (br'title:"before\9after"', "before9after"),
                (b'title:"before\r\nafter"', "before\r\nafter"),
                (b'title:"before\rafter"', "before\rafter"),
                (b'title:\t"example"', "example"),
                ('title:\u00a0"example"'.encode("utf-8"), "example"),
            ]
            cases.extend((b'title:' + bytes([control]) + b'"example"', "(untitled)") for control in range(0x1c, 0x20))
            for record, title in cases:
                with self.subTest(record=record):
                    with open(annotation, "wb") as handle:
                        handle.write(record)
                    code, out, err = self.run_cli("list", "--tool", "antigravity", "--json")
                    self.assertEqual((code, err), (0, ""))
                    rows = json.loads(out)
                    self.assertEqual([(row["id"], row["title"]) for row in rows], [(AGY_NO_DB_ID, title)])

    def test_long_transcript_goes_to_file_with_accurate_index(self):
        target = os.path.join(self.root, "out", "agy.md")
        code, out, _ = self.run_cli(AGY_ID, "--inline-limit", "500", "--out", target)
        self.assertEqual(code, 0)
        self.assertIn(target, out)
        self.assertNotIn("回答 5", out)
        with open(target, encoding="utf-8") as handle:
            lines = handle.read().split("\n")
        entries = [line for line in out.split("\n") if line.startswith("- Turn ")]
        self.assertEqual(len(entries), 8)
        for entry in entries:
            number = int(entry.split()[2])
            start, end = (int(part.lstrip("L")) for part in entry.split(" · ")[1].split("-"))
            self.assertTrue(lines[start - 1].startswith("## Turn %d" % number), entry)
            self.assertNotEqual(lines[end - 1], "", entry)
            self.assertEqual(lines[end], "", entry)


class ReviewFindingTests(StoreFixture):
    """One test per defect found in review; each states what must survive."""

    def written_path(self, out):
        return out.split("written to:\n", 1)[1].split("\n", 1)[0]

    def brain(self, cid):
        return os.path.join(self.env["SESSION_READER_ANTIGRAVITY_DIR"], "brain", cid, ".system_generated", "logs", "transcript_full.jsonl")

    @unittest.skipIf(os.name == "nt", "POSIX permissions")
    def test_default_output_files_do_not_collide_and_are_private(self):
        # Same file name, and ids that share their first eight characters.
        for first, second in ((self.brain(AGY_ID), self.brain(AGY_MIX_ID)), (CODEX_TWIN_A, CODEX_TWIN_B)):
            paths = []
            for ref in (first, second):
                code, out, err = self.run_cli(ref, "--inline-limit", "10")
                self.assertEqual(code, 0, err)
                paths.append(self.written_path(out))
            self.assertNotEqual(paths[0], paths[1])
            for path in paths:
                self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
                self.assertEqual(os.stat(os.path.dirname(path)).st_mode & 0o777, 0o700)
        with open(paths[0], encoding="utf-8") as handle:
            self.assertIn("first twin", handle.read())

    def conversation(self, cid, texts):
        steps = []
        for number, text in enumerate(texts):
            steps.append({"step_index": 2 * number, "type": "USER_INPUT", "created_at": "2026-01-04T00:00:00Z", "content": text})
            steps.append({"step_index": 2 * number + 1, "type": "PLANNER_RESPONSE", "created_at": "2026-01-04T00:00:01Z",
                          "content": "answer to " + text})
        write_jsonl(self.brain(cid), steps)
        return self.brain(cid)

    def test_same_relative_path_from_two_folders_does_not_collide(self):
        first = self.conversation("aaaa0000-0000-4000-8000-000000000001", ["first conversation"])
        second = self.conversation("aaaa0000-0000-4000-8000-000000000002", ["second conversation"])
        paths = []
        for path in (first, second):
            code, out, err = self.run_cli("transcript_full.jsonl", "--inline-limit", "10", cwd=os.path.dirname(path))
            self.assertEqual(code, 0, err)
            paths.append(self.written_path(out))
        self.assertNotEqual(paths[0], paths[1])
        with open(paths[0], encoding="utf-8") as handle:
            self.assertIn("first conversation", handle.read())

    def test_earlier_output_survives_a_reread_of_a_growing_session(self):
        cid = "aaaa0000-0000-4000-8000-000000000003"
        self.conversation(cid, ["turn one"])
        _, out, _ = self.run_cli(cid, "--tail", "1", "--inline-limit", "10")
        earlier = self.written_path(out)
        self.conversation(cid, ["turn one", "turn two"])
        _, out, _ = self.run_cli(cid, "--tail", "1", "--inline-limit", "10")
        self.assertNotEqual(earlier, self.written_path(out))
        with open(earlier, encoding="utf-8") as handle:
            self.assertIn("answer to turn one", handle.read())
        _, again, _ = self.run_cli(cid, "--tail", "1", "--inline-limit", "10")
        self.assertEqual(self.written_path(out), self.written_path(again))  # same content, same file

    @unittest.skipIf(os.name == "nt", "hard links")
    def test_out_must_not_be_a_hard_link_to_the_transcript(self):
        cid = "aaaa0000-0000-4000-8000-000000000004"
        path = self.conversation(cid, ["linked"])
        alias = os.path.join(self.root, "alias.md")
        os.link(path, alias)
        with open(path, "rb") as handle:
            before = handle.read()
        code, _, err = self.run_cli(cid, "--out", alias)
        self.assertEqual(code, sr.EXIT_ERROR)
        self.assertIn("--out points at the transcript being read", err)
        with open(path, "rb") as handle:
            self.assertEqual(handle.read(), before)

    def test_id_prefix_counts_threads_the_index_lacks(self):
        code, out, _ = self.run_cli("resolve", "0bbb0000", "--json")
        self.assertEqual(code, sr.EXIT_AMBIGUOUS)
        self.assertEqual({s["id"] for s in json.loads(out)["sessions"]}, {CODEX_PAIR_INDEXED, CODEX_PAIR_UNINDEXED})
        code, _, err = self.run_cli("0bbb0000")
        self.assertEqual(code, sr.EXIT_AMBIGUOUS)
        self.assertIn(CODEX_PAIR_UNINDEXED, err)

    def test_thread_id_comes_from_the_rollout_not_the_last_id_in_its_name(self):
        code, out, _ = self.run_cli("resolve", CODEX_REPLACED_THREAD, "--json")
        self.assertEqual(code, 0)
        self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [CODEX_REPLACED_THREAD])
        code, _, _ = self.run_cli("resolve", CODEX_REPLACED_LOG)
        self.assertEqual(code, sr.EXIT_NOT_FOUND)

    def test_tag_that_only_starts_like_an_injected_one_is_kept(self):
        code, out, err = self.run_cli(CODEX_REPLACED_THREAD)
        self.assertEqual(code, 0, err)
        self.assertIn("<heartbeat-monitor> の使い方を教えて", out)
        self.assertIn("### User", out)

    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_truncated_compressed_rollout_is_an_error(self):
        sid = "0eee0000-0000-7000-8000-000000000001"
        path = os.path.join(self.env["CODEX_HOME"], "sessions", "2026", "01", "02", "rollout-2026-01-03T03-00-00-%s.jsonl" % sid)
        records = [{"type": "response_item", "payload": {"type": "message", "role": role,
                                                         "content": [{"type": "input_text", "text": "%s %d " % (role, n) + os.urandom(400).hex()}]}}
                   for n in range(40) for role in ("user", "assistant")]
        write_jsonl(path, records)
        compress_zst(path)
        with open(path + ".zst", "rb") as handle:
            whole = handle.read()
        with open(path + ".zst", "wb") as handle:
            handle.write(whole[: len(whole) // 2])
        try:
            code, out, err = self.run_cli(sid, "--stdout")
        finally:
            os.remove(path + ".zst")
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot decompress", err)

    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_compressed_rollout_frames_and_damage(self):
        with tempfile.TemporaryDirectory() as folder:
            packed = os.path.join(folder, "sample.jsonl.zst")
            target = os.path.join(folder, "out.md")

            # The tool is known in the first frame; one record spans the rest.
            first = zstd_frame(b'{"type":"session_meta","payload":{}}\n'
                               b'{"type":"response_item","payload":{"type":"message","role":"user","content":"')
            last = zstd_frame(b'hello"}}\n')
            whole = first + zstd_frame(b"") + last
            with open(packed, "wb") as handle:
                handle.write(whole)
            code, out, err = self.run_cli(packed, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertEqual(self.user_texts(out), ["hello"])

            expected = (sr.EXIT_ERROR, "", "cannot decompress %s; the file may be damaged\n" % packed)
            for label, data in [("empty", b""), ("invalid", b"broken"), ("truncated", first[:len(first) // 2]),
                                ("bad later frame", whole + b"broken"), ("short second frame", first + last[:-1]),
                                ("reserved bit", first[:4] + bytes([first[4] | 8]) + first[5:] + last)]:
                with self.subTest(damage=label):
                    with open(packed, "wb") as handle:
                        handle.write(data)
                    self.assertEqual(self.run_cli("resolve", packed), expected)
                    self.assertEqual(self.run_cli(packed, "--out", target), expected)
                    self.assertEqual(self.run_cli(packed, "--tool", "codex", "--out", target), expected)
                    self.assertFalse(os.path.exists(target))

            with open(target, "wb") as handle:
                handle.write(b"keep")
            self.assertEqual(self.run_cli(packed, "--tool", "codex", "--out", target), expected)
            with open(target, "rb") as handle:
                self.assertEqual(handle.read(), b"keep")

    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_compressed_rollout_checksums_and_skippable_frames(self):
        first = zstd_frame(b'{"type":"session_meta","payload":{}}\n', checksum=True)
        last = zstd_frame(b'{"type":"response_item","payload":{"type":"message","role":"user","content":"hello"}}\n',
                          checksum=True)
        # Both ends of the skippable magic range, with empty and nonempty payloads.
        empty = bytes.fromhex("50 2a 4d 18 00 00 00 00")
        skip = bytes.fromhex("5f 2a 4d 18 03 00 00 00") + b"abc"
        with tempfile.TemporaryDirectory() as folder:
            packed = os.path.join(folder, "sample.jsonl.zst")
            target = os.path.join(folder, "out.md")

            def store(data):
                with open(packed, "wb") as handle:
                    handle.write(data)

            store(skip + empty + first + skip + last + skip)
            code, out, err = self.run_cli(packed, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertEqual(self.user_texts(out), ["hello"])

            store(skip + empty)
            self.assertEqual(self.run_cli("resolve", packed), (sr.EXIT_ERROR, "",
                             "%s does not look like a Claude, Codex or Antigravity transcript\n" % packed))
            code, out, err = self.run_cli(packed, "--tool", "codex", "--stdout")
            self.assertEqual(code, 0, err)
            self.assertIn("- turns: all 0", out)

            def corrupt_checksum(frame):
                return frame[:-1] + bytes([frame[-1] ^ 1])

            expected = (sr.EXIT_ERROR, "", "cannot decompress %s; the file may be damaged\n" % packed)
            for label, data in [("first checksum", corrupt_checksum(first) + last),
                                ("last checksum", first + corrupt_checksum(last)),
                                ("short skip header", skip[:6]), ("short skip payload", first + skip[:-1])]:
                with self.subTest(damage=label):
                    store(data)
                    self.assertEqual(self.run_cli("resolve", packed), expected)
                    self.assertEqual(self.run_cli(packed, "--out", target), expected)
                    self.assertEqual(self.run_cli(packed, "--tool", "codex", "--out", target), expected)
                    self.assertFalse(os.path.exists(target))

            store(first + corrupt_checksum(last))
            with open(target, "wb") as handle:
                handle.write(b"keep")
            self.assertEqual(self.run_cli(packed, "--tool", "codex", "--out", target), expected)
            with open(target, "rb") as handle:
                self.assertEqual(handle.read(), b"keep")

    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_compressed_parent_is_checked_past_the_shared_records(self):
        parent = self.chain_bases[1]
        size = os.path.getsize(parent)
        with open(parent, "ab") as handle:
            handle.write(b"broken")
        try:
            self.assertEqual(self.run_cli(CODEX_CHAIN, "--stdout"),
                             (sr.EXIT_ERROR, "", "cannot decompress %s; the file may be damaged\n" % parent))
        finally:
            os.truncate(parent, size)

    def test_subagent_transcript_with_a_stray_main_record(self):
        path = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID, "subagents", "agent-def.jsonl")
        code, out, err = self.run_cli(path)
        self.assertEqual(code, 0, err)
        self.assertIn("子への別の依頼", out)
        self.assertIn("子の別の回答", out)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_unreadable_folder_is_an_error_not_a_miss(self):
        hidden = "99999999-9999-4999-8999-999999999999"
        folder = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-locked")
        write_jsonl(os.path.join(folder, hidden + ".jsonl"), [{"type": "user", "sessionId": hidden, "message": {"role": "user", "content": "x"}}])
        os.chmod(folder, 0)
        try:
            results = [self.run_cli(hidden), self.run_cli("resolve", hidden)]
            listed = self.run_cli("list", "--query", "Tokenizer", "--json")
        finally:
            os.chmod(folder, 0o700)
            shutil.rmtree(folder)
        for code, out, err in results:
            self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
            self.assertIn("cannot read " + folder, err)
        # What can be read is still listed, and the folder that cannot is named.
        self.assertEqual(listed[0], 0)
        self.assertEqual([s["id"] for s in json.loads(listed[1])], [CLAUDE_ID])
        self.assertEqual(listed[2], "session-reader: cannot read %s; the list may be incomplete\n" % folder)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_log_that_cannot_be_opened_is_listed_without_its_name(self):
        hidden = "99999999-9999-4999-8999-99999999999a"
        folder = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-closed")
        log = os.path.join(folder, hidden + ".jsonl")
        write_jsonl(log, [
            {"type": "user", "sessionId": hidden, "message": {"role": "user", "content": "x"}},
            {"type": "custom-title", "sessionId": hidden, "customTitle": "Closed title"},
        ])
        self.addCleanup(shutil.rmtree, folder)
        # The file itself is closed, then the folder lets its names be read and no more.
        for target, mode, named in ((log, 0, log), (folder, 0o400, folder)):
            with self.subTest(named=named):
                os.chmod(target, mode)
                try:
                    listed = self.run_cli("list", "--query", "Closed title", "--json")
                    after = self.run_cli("list", "--tool", "claude", "--since", "9999-12-31", "--json")
                    by_name = self.run_cli("resolve", "Closed title")
                    by_id = self.run_cli("resolve", hidden, "--json")
                finally:
                    os.chmod(target, 0o700)
                warning = "session-reader: cannot read %s; the list may be incomplete\n" % named
                self.assertEqual(listed, (0, "[]\n", warning))
                self.assertEqual(after, (0, "[]\n", warning))
                self.assertEqual((by_name[0], by_name[1]), (sr.EXIT_ERROR, ""))
                self.assertIn("cannot read " + named, by_name[2])
                if named == log:  # found by its file name, which is all that is known of it
                    self.assertEqual([s["id"] for s in json.loads(by_id[1])["sessions"]], [hidden])
                else:
                    self.assertEqual((by_id[0], by_id[1]), (sr.EXIT_ERROR, ""))

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_claude_id_miss_reports_an_unreadable_desktop_folder(self):
        folder = os.path.join(self.env["SESSION_READER_CLAUDE_DESKTOP_DIR"], "claude-code-sessions", "acct")
        os.chmod(folder, 0)
        try:
            code, out, err = self.run_cli("resolve", "99999999-9999-4999-8999-99999999999b", "--tool", "claude")
        finally:
            os.chmod(folder, 0o700)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot read " + folder, err)

    def test_out_must_not_be_the_transcript(self):
        path = self.brain(AGY_ID)
        with open(path, "rb") as handle:
            before = handle.read()
        code, out, err = self.run_cli(AGY_ID, "--out", path)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("--out points at the transcript being read", err)
        with open(path, "rb") as handle:
            self.assertEqual(handle.read(), before)

    def test_failed_write_is_an_error(self):
        code, out, err = self.run_cli(AGY_ID, "--out", self.root)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot write the transcript", err)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_unreadable_transcript_is_an_error_not_a_miss(self):
        locked = "88888888-8888-4888-8888-888888888888"
        path = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", locked + ".jsonl")
        write_jsonl(path, [{"type": "user", "sessionId": locked, "message": {"role": "user", "content": "x"}}])
        os.chmod(path, 0)
        try:
            code, out, err = self.run_cli(locked)
        finally:
            os.remove(path)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot read " + path, err)

    def test_user_message_starting_with_a_tag_is_kept(self):
        code, out, err = self.run_cli(CODEX_UNINDEXED_ID)
        self.assertEqual(code, 0, err)  # found by id although the index has no row for it
        self.assertIn("<div>この要素を中央に寄せたい</div>", out)
        self.assertNotIn("environment_context", out)
        self.assertNotIn("heartbeat", out)
        self.assertIn("turns: all 2", out)
        self.assertLess(out.index("<div>"), out.index("flex を使います。"))

    def test_failed_command_is_visible(self):
        _, out, _ = self.run_cli(CODEX_UNINDEXED_ID)
        self.assertIn("- → shell: npm test  (exit 1, output 0 chars, not shown)", out)
        _, out, _ = self.run_cli(CODEX_UNINDEXED_ID, "--detail", "tools")
        self.assertIn("- → shell: npm test\n  [exit code 1]", out)
        _, out, _ = self.run_cli(CODEX_UNINDEXED_ID, "--detail", "full")
        self.assertIn("  [exit code 1]\n\n失敗しました。", out)
        _, out, _ = self.run_cli(CODEX_TWIN_A, "--detail", "tools")
        self.assertIn("  [exit code 0]", out)
        _, out, _ = self.run_cli(CODEX_TWIN_A)
        self.assertIn("- → shell: cargo test  (output 300 chars, not shown)", out)

    def test_turn_numbers_do_not_depend_on_detail(self):
        for detail in ("dialogue", "tools", "full"):
            code, out, _ = self.run_cli(CLAUDE_THINK_ID, "--detail", detail)
            self.assertEqual(code, 0)
            self.assertIn("turns: all 2", out, detail)
            _, second, _ = self.run_cli(CLAUDE_THINK_ID, "--detail", detail, "--turns", "2")
            self.assertIn("質問B", second, detail)
            self.assertIn("回答B", second, detail)
            self.assertNotIn("### User\n\n質問A", second, detail)

    def test_subagent_transcript_by_path(self):
        path = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID, "subagents", "agent-abc.jsonl")
        code, out, err = self.run_cli(path)
        self.assertEqual(code, 0, err)
        self.assertIn("子への依頼", out)
        self.assertIn("子の回答", out)
        self.assertIn("turns: all 1", out)
        _, parent, _ = self.run_cli(CLAUDE_ID)
        self.assertNotIn("sidechain chatter", parent)

    def test_moved_session_is_found_by_current_and_original_folder(self):
        for folder in ("moved", "alpha"):
            _, out, _ = self.run_cli("list", "--query", "Tokenizer", "--cwd", folder, "--json")
            self.assertEqual([(s["id"], s["cwd"]) for s in json.loads(out)], [(CLAUDE_ID, "/work/moved")], folder)

    def test_names_match_across_case_folding(self):
        for spelling in ("STRASSE PLAN", "STRAẞE plan", "straße Plan"):
            code, out, err = self.run_cli("resolve", spelling, "--json")
            self.assertEqual(code, 0, spelling + err)
            self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [AGY_MIX_ID])

    def assert_out_refused(self, ref, target, message, file=None):
        file = file or target  # what must stay, when `target` spells it oddly
        with open(file, "rb") as handle:
            before = handle.read()
        try:
            code, out, err = self.run_cli(ref, "--out", target)
            with open(file, "rb") as handle:
                after = handle.read()
        finally:
            with open(file, "wb") as handle:  # the store is shared by the other tests
                handle.write(before)
        self.assertEqual(after, before, target)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""), target)
        self.assertIn(message, err)

    def test_out_must_not_be_a_log_the_conversation_continues(self):
        for path in self.chain_bases:
            self.assert_out_refused(CODEX_CHAIN, path, "--out points at")
        # Outside the stores too, when a log was read by path.
        copied = os.path.join(self.root, os.path.basename(self.chain_path))
        shutil.copyfile(self.chain_path, copied)
        self.assert_out_refused(copied, copied, "--out points at the transcript being read")

    @unittest.skipIf(os.name == "nt", "hard links")
    def test_out_must_not_be_a_hard_link_to_a_log_the_conversation_continues(self):
        alias = os.path.join(self.root, "parent-alias.md")
        os.link(self.chain_bases[0], alias)
        self.assert_out_refused(CODEX_CHAIN, alias, "--out points at the transcript being read")

    def test_out_never_replaces_a_file_of_the_stores(self):
        other = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID + ".jsonl")
        index = os.path.join(self.env["CODEX_HOME"], "state_5.sqlite")
        summaries = os.path.join(self.env["SESSION_READER_ANTIGRAVITY_DIR"], "conversation_summaries.db")
        for target in (other, index, summaries):
            self.assert_out_refused(CODEX_TWIN_A, target, "--out points at a file of the session stores")
        if os.name != "nt":
            link = os.path.join(self.root, "to-index")
            os.symlink(index, link)
            self.assert_out_refused(CODEX_TWIN_A, link, "--out points at a file of the session stores")
        upper = os.path.join(os.path.dirname(index).replace("codex", "CODEX"), os.path.basename(index))
        if os.path.exists(upper):  # a case-insensitive file system
            self.assert_out_refused(CODEX_TWIN_A, upper, "--out points at a file of the session stores")
        # A new file there replaces nothing.
        new = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "copy.md")
        code, _, err = self.run_cli(CODEX_TWIN_A, "--out", new)
        os.remove(new)
        self.assertEqual(code, 0, err)

    @contextlib.contextmanager
    def empty_stores(self):
        """Stores of their own, for tests that change how they are laid out."""
        place = tempfile.mkdtemp(prefix="session-reader-links-")
        try:
            with mock.patch.dict(os.environ, {
                key: os.path.join(place, os.path.basename(root)) for key, root in self.env.items() if key not in ("TMPDIR", "TEMP", "TMP")
            }):
                log = os.path.join(place, "rollout-2026-11-29T09-00-00-%s.jsonl" % CODEX_TWIN_A)
                write_jsonl(log, [{"type": "response_item", "payload": {
                    "type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]}}])
                yield place, log
        finally:
            shutil.rmtree(place)

    def test_sqlite_warnings_and_file_fallback_for_list_resolve_and_show(self):
        with self.empty_stores() as (root, log):
            codex = os.path.join(root, "codex")
            rollout = os.path.join(codex, "archived_sessions", os.path.basename(log))
            os.makedirs(os.path.dirname(rollout))
            shutil.copyfile(log, rollout)
            ag = os.path.join(root, "antigravity")
            transcript = os.path.join(ag, "brain", AGY_ID, ".system_generated", "logs", "transcript_full.jsonl")
            write_jsonl(transcript, [{"type": "USER_INPUT", "content": "hello"}])
            index = os.path.join(codex, "state_5.sqlite")
            summaries = os.path.join(ag, "conversation_summaries.db")
            for tool, sid, db_path, schema, warning in [
                ("codex", CODEX_TWIN_A, index, None,
                 "cannot open %s (file is not a database); falling back to file scan" % index),
                ("codex", CODEX_TWIN_A, index, "create table threads (id text)",
                 "Codex index query failed (threads table has no id/rollout_path); falling back to file scan"),
                ("antigravity", AGY_ID, summaries, "create table conversation_summaries (conversation_id text)",
                 "Antigravity summaries query failed (no such column: title)"),
            ]:
                if schema is None:
                    with open(db_path, "wb") as handle:
                        handle.write(b"invalid database")
                else:
                    with contextlib.closing(sqlite3.connect(db_path)) as db, db:
                        db.execute(schema)
                path = rollout if tool == "codex" else transcript
                for args in [("list", "--json"), ("resolve", sid, "--json"), ("show", sid, "--stdout")]:
                    with self.subTest(tool=tool, schema=schema, command=args[0]):
                        code, out, err = self.run_cli(*args, "--tool", tool)
                        self.assertEqual((code, err), (0, "session-reader: " + warning + "\n"))
                        if args[0] == "show":
                            self.assertIn("- source: " + path + "\n", out)
                            self.assertIn("### User\n\nhello", out)
                        else:
                            result = json.loads(out)
                            rows = result if args[0] == "list" else result["sessions"]
                            self.assertEqual([(row["id"], row["path"]) for row in rows], [(sid, path)])
                os.remove(db_path)

    @unittest.skipIf(os.name == "nt" or os.geteuid() == 0, "needs enforced directory permissions")
    def test_search_warning_order_across_stores_at_the_limit(self):
        with self.empty_stores() as (root, log):
            codex = os.path.join(root, "codex")
            rollout = os.path.join(codex, "archived_sessions", os.path.basename(log))
            write_jsonl(rollout, [{"type": "session_meta", "ordinal": 5, "payload": {"id": CODEX_TWIN_A,
                        "history_base": {"thread_id": CODEX_PARENT, "end_ordinal_exclusive": 5, "end_byte_offset": 1}}}])
            with contextlib.closing(sqlite3.connect(os.path.join(codex, "state_5.sqlite"))) as db, db:
                db.execute("create table threads (id text)")
            ag = os.path.join(root, "antigravity")
            transcript = os.path.join(ag, "brain", AGY_ID, ".system_generated", "logs", "transcript_full.jsonl")
            write_jsonl(transcript, [{"type": "USER_INPUT", "content": "needle"}])
            with contextlib.closing(sqlite3.connect(os.path.join(ag, "conversation_summaries.db"))) as db, db:
                db.execute("create table conversation_summaries (conversation_id text)")
            projects = os.path.join(root, "claude", "projects")
            winner = os.path.join(projects, "winner", CLAUDE_ID + ".jsonl")
            write_jsonl(winner, [{"type": "user", "message": {"content": "needle"}}])
            blocked = os.path.join(projects, "blocked")
            os.mkdir(blocked)
            os.utime(rollout, (1900000000, 1900000000))
            os.utime(transcript, (1800000000, 1800000000))
            os.chmod(blocked, 0)
            try:
                for stamp, hit in [(1700000000, AGY_ID), (1850000000, CLAUDE_ID)]:
                    with self.subTest(hit=hit):
                        os.utime(winner, (stamp, stamp))
                        code, out, err = self.run_cli("search", "needle", "--limit", "1")
                        warnings = [
                            "Codex index query failed (threads table has no id/rollout_path); falling back to file scan",
                            "earlier history is incomplete: log %s (records before 5) was not found" % CODEX_PARENT,
                        ]
                        if hit == AGY_ID:
                            warnings.append("Antigravity summaries query failed (no such column: title)")
                        warnings.append("cannot read %s; the search may be incomplete" % blocked)
                        self.assertEqual((code, err), (0, "".join("session-reader: " + w + "\n" for w in warnings)))
                        self.assertIn(hit, out)
                        self.assertEqual(out.splitlines()[2], "1 session matched (2 of 3 sessions examined; "
                                         "stopped at --limit 1; 1 could not be read; some locations could not be searched).")
            finally:
                os.chmod(blocked, 0o700)

    @unittest.skipIf(os.name == "nt", "symlinks; Windows itself collapses ..")
    def test_out_is_reported_as_the_path_that_was_written(self):
        with self.empty_stores() as (place, log):
            place = os.path.realpath(place)
            cwd = os.path.join(place, "cwd")
            for folder in (cwd, os.path.join(place, "elsewhere", "inner")):
                os.makedirs(folder)
            os.symlink(os.path.join(place, "elsewhere", "inner"), os.path.join(cwd, "link"))
            for given, reported in (
                ("a.md", cwd + "/a.md"),
                ("./new//./b.md", cwd + "/new/b.md"),
                ("../c.md", cwd + "/../c.md"),
                # Not cwd/d.md: the parent of what the link leads to.
                ("link/../d.md", cwd + "/link/../d.md"),
                (place + "/./e//../cwd/f.md", place + "/e/../cwd/f.md"),
                ("/" + cwd + "/g.md", "/" + cwd + "/g.md"),
                ("//" + cwd + "/h.md", cwd + "/h.md"),
            ):
                with self.subTest(out=given):
                    os.makedirs(os.path.join(place, "e"), exist_ok=True)
                    code, out, err = self.run_cli(log, "--out", given, cwd=cwd)
                    self.assertEqual(code, 0, err)
                    self.assertIn("written to:\n%s\n" % reported, out)
                    self.assertTrue(os.path.isfile(reported), reported)

    def test_out_never_replaces_a_log_however_its_path_is_spelled(self):
        with self.empty_stores() as (place, log):
            name = os.path.basename(log)
            folder = os.path.join(place, "codex", "archived_sessions")
            os.makedirs(folder)
            logs = [os.path.join(folder, name), os.path.join(folder, name.replace(CODEX_TWIN_A, CODEX_TWIN_B))]
            for path in logs:
                shutil.copyfile(log, path)
            for path in logs:
                for suffix in ("/", "//", "/.", "/./", "/../" + os.path.basename(path)):
                    with self.subTest(suffix=suffix, read=path == logs[0]):
                        self.assert_out_refused(logs[0], path + suffix, "", file=path)
                # Were the folder made, the path would lead back to the log.
                # Windows drops the .. first, so there the path is the log.
                with self.subTest(suffix="new/..", read=path == logs[0]):
                    target = os.path.join(folder, "new", "..", os.path.basename(path))
                    message = "" if os.name == "nt" else "cannot write the transcript"
                    self.assert_out_refused(logs[0], target, message, file=path)
                    self.assertFalse(os.path.exists(os.path.join(folder, "new")))

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_a_log_through_a_link_to_a_folder_of_the_stores(self):
        with self.empty_stores() as (place, log):
            folder = os.path.join(place, "codex", "sessions", "2026", "11", "29")
            os.makedirs(folder)
            other = os.path.join(folder, "rollout-x.jsonl")
            shutil.copyfile(log, other)
            os.symlink(os.path.dirname(folder), os.path.join(place, "month"))
            target = os.path.join(place, "month", "29", "rollout-x.jsonl")
            self.assert_out_refused(log, target, "--out points at a file of the session stores")

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_a_log_through_a_link_with_an_odd_target(self):
        with self.empty_stores() as (place, log):
            alias = os.path.join(place, "alias.md")
            name = os.path.basename(log)
            for text in (name, name + "/", name + "/.", name + "/../" + name, "new/../" + name):
                with self.subTest(text=text):
                    os.symlink(text, alias)
                    try:
                        self.assert_out_refused(log, alias, "", file=log)
                    finally:
                        os.remove(alias)

    def test_out_refused_for_its_path_leaves_no_folder_behind(self):
        with self.empty_stores() as (place, log):
            os.mkdir(os.path.join(place, "folder"))
            with open(os.path.join(place, "file.md"), "w") as handle:
                handle.write("old")
            before = sorted(os.walk(place))
            for target in (
                "new/", "new/.", "new/..", ".", "..", "folder", "file.md/", "file.md/x",
                "new/a/", "new/a/.", "new/a/..",
            ) + (() if os.name == "nt" else (  # Windows drops the .. first
                "file.md/../x",
                # The system would not open these either: there is no `new`.
                "new/../x.md", "new/../folder", "new/../file.md", "new/a/../x.md", "new/a/../../file.md",
                "a/b/../../file.md/x", "folder/new/../../file.md",
            )):
                with self.subTest(out=target):
                    code, out, err = self.run_cli(log, "--out", target, cwd=place)
                    self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
                    self.assertIn("cannot write the transcript to %s;" % target, err)
                    self.assertEqual(sorted(os.walk(place)), before)
                    with open(os.path.join(place, "file.md")) as handle:
                        self.assertEqual(handle.read(), "old")

    def test_out_whose_writing_fails_leaves_no_folder_behind(self):
        long = "x" * 256  # longer than any file system here allows
        for target in (
            long, "new/" + long, "new/a/" + long, "new/%s/o.md" % long, "new/a/%s/b/o.md" % long,
            "folder/" + long, "folder/new/" + long, "full/new/" + long,
        ) + (() if os.name == "nt" else (  # Windows allows paths this long
            "/".join(["p" * 200] * 30) + "/o.md",  # each name is fine, the path is not
        )):
            with self.subTest(out=target[:30]), self.empty_stores() as (place, log):
                for folder in ("folder", "full"):
                    os.mkdir(os.path.join(place, folder))
                with open(os.path.join(place, "full", "file.md"), "w") as handle:
                    handle.write("old")
                before = sorted(os.walk(place))
                code, out, err = self.run_cli(log, "--out", target, cwd=place)
                self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
                self.assertIn("cannot write the transcript to %s;" % target, err)
                self.assertEqual(sorted(os.walk(place)), before)

    def run_process(self, argv, cwd, prepare):
        """The command as a process of its own, with limits a test run must not have."""
        command = [BIN] if BIN else [sys.executable, SCRIPT]
        done = subprocess.run(command + argv, capture_output=True, encoding="utf-8", cwd=cwd, preexec_fn=prepare)
        return done.returncode, done.stdout, done.stderr

    @unittest.skipIf(os.name == "nt", "needs a file descriptor limit")
    def test_claude_titles_under_a_low_file_descriptor_limit(self):
        try:
            import resource
        except ImportError:
            self.skipTest("needs resource limits")
        if not hasattr(resource, "RLIMIT_NOFILE"):
            self.skipTest("needs RLIMIT_NOFILE")

        def limit():
            resource.setrlimit(resource.RLIMIT_NOFILE, (8, 8))

        projects = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects")
        with tempfile.TemporaryDirectory(dir=projects) as folder:
            titles = {}
            padding = b'{"type":"ignored","text":"' + b'x' * (1 << 20) + b'"}\n'
            for n in range(48):
                sid = "88888888-0000-4000-8000-%012d" % n
                title = "Limited descriptors %02d" % n
                titles[sid] = title
                path = os.path.join(folder, sid + ".jsonl")
                write_jsonl(path, [{"type": "custom-title", "customTitle": title if n % 2 else "Earlier title"}])
                with open(path, "ab") as handle:
                    handle.write(padding)
                if n % 2 == 0:
                    write_jsonl(os.path.join(folder, sid, "custom-title.json"), [{"customTitle": title}])

            try:
                code, out, err = self.run_process(
                    ["list", "--tool", "claude", "--query", "Limited descriptors", "--limit", "0", "--json"],
                    folder, limit)
            except subprocess.SubprocessError as exc:
                self.skipTest("cannot set the child file descriptor limit: %s" % exc)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual({s["id"]: s["title"] for s in json.loads(out)}, titles)

            sid = "88888888-0000-4000-8000-000000000024"
            code, out, err = self.run_process(["resolve", titles[sid], "--tool", "claude", "--json"], folder, limit)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [sid])

    @unittest.skipIf(os.name == "nt", "needs resource limits")
    def test_out_that_runs_out_of_space_leaves_nothing_behind(self):
        import resource

        def limit():  # as `ulimit -f` does, so the signal it sends keeps its default
            resource.setrlimit(resource.RLIMIT_FSIZE, (100, 100))

        for target in ("new/o.md", "new/a/b/o.md", "o.md", "file.md"):
            with self.subTest(out=target), self.empty_stores() as (place, log):
                with open(os.path.join(place, "file.md"), "w") as handle:
                    handle.write("old")
                before = sorted(os.walk(place))
                code, out, err = self.run_process([log, "--out", target], place, limit)
                self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
                self.assertIn("cannot write the transcript to %s;" % target, err)
                self.assertEqual(sorted(os.walk(place)), before)
                with open(os.path.join(place, "file.md")) as handle:
                    self.assertEqual(handle.read(), "old")

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_out_in_folders_that_cannot_be_used_once_made_leaves_none(self):
        for target in ("new/o.md", "new/a/o.md"):
            for mask in (0o777, 0o300):
                with self.subTest(out=target, mask=mask), self.empty_stores() as (place, log):
                    new = os.path.join(place, "new")
                    code, _, err = self.run_process([log, "--out", target], place, lambda: os.umask(mask))
                    left = os.path.lexists(new)
                    if left:
                        os.chmod(new, 0o700)  # so that it can be removed
                    self.assertEqual((code, left), (sr.EXIT_ERROR, False), err)

    @unittest.skipIf(os.name == "nt", "POSIX modes")
    def test_every_folder_made_for_out_is_private(self):
        with self.empty_stores() as (place, log):
            os.mkdir(os.path.join(place, "folder"))
            os.chmod(os.path.join(place, "folder"), 0o755)
            code, _, err = self.run_process([log, "--out", "folder/a/b/c/o.md"], place, lambda: os.umask(0o022))
            self.assertEqual(code, 0, err)
            modes = {
                name: os.stat(os.path.join(place, name)).st_mode & 0o777
                for name in ("folder", "folder/a", "folder/a/b", "folder/a/b/c", "folder/a/b/c/o.md")
            }
            self.assertEqual(modes, {
                "folder": 0o755, "folder/a": 0o700, "folder/a/b": 0o700, "folder/a/b/c": 0o700,
                "folder/a/b/c/o.md": 0o600,
            })

    def test_out_makes_missing_folders_only_once_it_may_write(self):
        with self.empty_stores() as (place, log):
            code, _, err = self.run_cli(log, "--out", os.path.join(place, "new", "deep", "a.md"))
            self.assertEqual(code, 0, err)
            self.assertTrue(os.path.isfile(os.path.join(place, "new", "deep", "a.md")))

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_a_file_behind_a_link_in_the_stores(self):
        cases = [  # store, what is a link in it, a file in or behind that link
            ("codex", "sessions", "2026/11/29/rollout-x.jsonl"),
            ("codex", "sessions/2026", "11/29/rollout-x.jsonl"),
            ("codex", "sessions/2026/11/29/rollout-x.jsonl", ""),
            ("codex", "archived_sessions", "rollout-x.jsonl"),
            ("codex", "state_5.sqlite", ""),
            ("codex", "session_index.jsonl", ""),
            ("claude", "projects", "-work/a.jsonl"),
            ("claude", "projects/-work", "a/subagents/agent-1.jsonl"),
            ("claude", "projects/-work/a/subagents", "agent-1.jsonl"),
            ("claude-desktop", "claude-code-sessions", "x/y/local_1.json"),
            ("antigravity", "brain", "c/.system_generated/logs/transcript.jsonl"),
            ("antigravity", "brain/c", ".system_generated/logs/transcript_full.jsonl"),
            ("antigravity", "brain/c/.system_generated", "logs/transcript_full.jsonl"),
            ("antigravity", "annotations", "c.pbtxt"),
            ("antigravity", "conversation_summaries.db", ""),
            # A single file.
            ("codex", "archived_sessions/rollout-x.jsonl.zst", ""),
            ("claude", "projects/-work/a.jsonl", ""),
            ("claude", "projects/-work/a/subagents/agent-1.jsonl", ""),
            ("claude-desktop", "claude-code-sessions/x/y/local_1.json", ""),
            ("antigravity", "brain/c/.system_generated/logs/transcript_full.jsonl", ""),
            ("antigravity", "brain/c/.system_generated/logs/transcript.jsonl", ""),
            ("antigravity", "annotations/c.pbtxt", ""),
        ]
        for store, linked, inside in cases:
            with self.subTest(link=store + "/" + linked), self.empty_stores() as (place, log):
                link = os.path.join(place, store, linked)
                disk = os.path.join(place, "disk", "moved")
                real = os.path.join(disk, inside) if inside else disk
                os.makedirs(os.path.dirname(real))
                with open(real, "w") as handle:
                    handle.write("irreplaceable")
                os.makedirs(os.path.dirname(link), exist_ok=True)
                os.symlink(disk, link)
                alias = os.path.join(place, "alias.md")
                os.symlink(real, alias)
                for target in (os.path.join(link, inside) if inside else link, real, alias):
                    self.assert_out_refused(log, target, "--out points at a file of the session stores")

    @unittest.skipIf(os.name == "nt", "hard links")
    def test_out_may_replace_another_name_of_a_log_and_leave_the_log_alone(self):
        with self.empty_stores() as (place, log):
            other = os.path.join(place, "codex", "archived_sessions", os.path.basename(log))
            os.makedirs(os.path.dirname(other))
            shutil.copyfile(log, other)
            with open(other) as handle:
                before = handle.read()
            alias = os.path.join(place, "alias.md")
            os.link(other, alias)
            code, _, err = self.run_cli(log, "--out", alias)
            self.assertEqual(code, 0, err)
            with open(other) as handle:
                self.assertEqual(handle.read(), before)

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_a_linked_title_that_is_read(self):
        with self.empty_stores() as (place, log):
            project = os.path.join(place, "claude", "projects", "-work")
            write_jsonl(os.path.join(project, CLAUDE_ID + ".jsonl"), [
                {"type": "user", "message": {"role": "user", "content": "hello"}}])
            real = os.path.join(place, "disk", "title.json")
            write_jsonl(real, [{"customTitle": "Title on another disk"}])
            title = os.path.join(project, CLAUDE_ID, "custom-title.json")
            os.makedirs(os.path.dirname(title))
            os.symlink(real, title)
            code, _, err = self.run_cli("resolve", "Title on another disk")
            self.assertEqual(code, 0, err)
            for target in (title, real):
                self.assert_out_refused(log, target, "--out points at a file of the session stores")

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_what_is_kept_beside_a_log(self):
        with self.empty_stores() as (place, log):
            project = os.path.join(place, "claude", "projects", "-work")
            write_jsonl(os.path.join(project, CLAUDE_ID + ".jsonl"), [{"type": "user"}])
            kept = os.path.join(place, "disk", "moved", "tool-results", "1.txt")
            write_jsonl(kept, [{}])
            os.symlink(os.path.join(place, "disk", "moved"), os.path.join(project, CLAUDE_ID))
            self.assert_out_refused(log, kept, "--out points at a file of the session stores")

    def index_codex(self, path, rollout):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        con = sqlite3.connect(path)
        self.addCleanup(con.close)
        con.execute("pragma journal_mode=wal")
        con.execute("create table threads (id text, rollout_path text, name text)")
        con.execute("insert into threads values (?, ?, 'Indexed name')", (CODEX_TWIN_B, rollout))
        con.commit()
        return con

    def test_out_never_replaces_a_log_the_index_names_outside_the_stores(self):
        for suffix in ("", ".zst"):  # the index keeps the name a log had before it was compressed
            with self.subTest(suffix=suffix), self.empty_stores() as (place, log):
                outside = os.path.join(place, "old-home", "rollout-2026-11-29T09-00-00-%s.jsonl" % CODEX_TWIN_B)
                os.makedirs(os.path.dirname(outside))
                shutil.copyfile(log, outside + suffix)
                self.index_codex(os.path.join(place, "codex", "state_5.sqlite"), outside).close()
                code, out, err = self.run_cli("resolve", "Indexed name", "--json")
                self.assertEqual([s["path"] for s in json.loads(out)["sessions"]], [outside + suffix], err)
                self.assert_out_refused(log, outside + suffix, "--out points at a file of the session stores")
                # Only the log: the folder around it is not a store.
                beside = os.path.join(os.path.dirname(outside), "notes.md")
                with open(beside, "w") as handle:
                    handle.write("old")
                code, _, err = self.run_cli(log, "--out", beside)
                self.assertEqual(code, 0, err)

    def test_an_index_row_without_a_path_protects_nothing(self):
        for recorded in (None, ""):
            with self.subTest(recorded=recorded), self.empty_stores() as (place, log):
                self.index_codex(os.path.join(place, "codex", "state_5.sqlite"), recorded).close()
                with open(os.path.join(place, ".zst"), "w") as handle:
                    handle.write("old")
                code, _, err = self.run_cli(log, "--out", ".zst", cwd=place)
                self.assertEqual(code, 0, err)

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_a_session_whose_transcript_is_a_link_to_nothing_is_missing(self):
        with self.empty_stores() as (place, _):
            gone = os.path.join(place, "gone.jsonl")
            for sid, link in (
                (CLAUDE_ID, os.path.join(place, "claude", "projects", "-work", CLAUDE_ID + ".jsonl")),
                (CODEX_TWIN_B, os.path.join(
                    place, "codex", "sessions", "2026", "01", "02", "rollout-2026-01-02T00-00-00-%s.jsonl" % CODEX_TWIN_B)),
            ):
                with self.subTest(sid=sid):
                    os.makedirs(os.path.dirname(link))
                    os.symlink(gone, link)
                    code, out, err = self.run_cli(sid, "--stdout")
                    self.assertEqual((code, out), (sr.EXIT_NOT_FOUND, ""))
                    self.assertIn("its transcript file is missing", err)
                    code, out, err = self.run_cli("resolve", sid, "--json")
                    self.assertEqual(code, sr.EXIT_NOT_FOUND, err)
                    self.assertEqual([(s["path"], s["note"]) for s in json.loads(out)["sessions"]], [("", "missing")])

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_a_log_the_index_names_behind_a_link(self):
        with self.empty_stores() as (place, log):
            disk = os.path.join(place, "disk")
            os.makedirs(disk)
            os.makedirs(os.path.join(place, "codex"))
            os.symlink(disk, os.path.join(place, "codex", "old"))
            name = "rollout-2026-11-29T09-00-00-%s.jsonl" % CODEX_TWIN_B
            shutil.copyfile(log, os.path.join(disk, name))
            self.index_codex(
                os.path.join(place, "codex", "state_5.sqlite"), os.path.join(place, "codex", "old", name)).close()
            self.assertEqual(self.run_cli("resolve", "Indexed name")[0], 0)
            self.assert_out_refused(
                log, os.path.join(disk, name), "--out points at a file of the session stores")

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_the_companions_of_a_linked_index(self):
        for store, name in (("codex", "state_5.sqlite"), ("antigravity", "conversation_summaries.db")):
            with self.subTest(store=store), self.empty_stores() as (place, log):
                real = os.path.join(place, "disk", "moved.db")
                con = self.index_codex(real, "")
                os.makedirs(os.path.join(place, store))
                os.symlink(real, os.path.join(place, store, name))
                for suffix in ("", "-wal"):
                    self.assert_out_refused(log, real + suffix, "--out points at a file of the session stores")
                # SQLite notes in this one that the index is being read.
                before = os.stat(real + "-shm")
                code, _, err = self.run_cli(log, "--out", real + "-shm")
                self.assertEqual(code, sr.EXIT_ERROR)
                self.assertIn("--out points at a file of the session stores", err)
                self.assertTrue(os.path.samestat(before, os.stat(real + "-shm")))
                con.close()
                with open(real + "-journal", "w") as handle:
                    handle.write("journal")
                self.assert_out_refused(log, real + "-journal", "--out points at a file of the session stores")

    def test_out_is_protected_when_the_index_cannot_be_read(self):
        with self.empty_stores() as (place, log):
            index = os.path.join(place, "codex", "state_5.sqlite")
            os.makedirs(os.path.dirname(index))
            with open(index, "w") as handle:
                handle.write("not a database")
            self.assert_out_refused(log, index, "--out points at a file of the session stores")
            # Looking up what to protect is silent about what cannot be read.
            free = os.path.join(place, "free.md")
            shutil.copyfile(log, free)
            code, _, err = self.run_cli(log, "--out", free)
            self.assertEqual((code, err), (0, ""))

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_may_replace_a_file_behind_a_link_that_leads_to_no_log(self):
        for linked in (
            "codex/sessions/notes", "codex/sessions/2026/notes", "codex/sessions/2026/11/notes",
            "codex/sessions/2026/11/29/notes", "codex/archived_sessions/notes", "codex/notes",
            "claude/projects/notes", "claude/projects/-work/notes",
            "claude/projects/-work/%s/notes" % CLAUDE_ID, "claude/projects/-work/%s/subagents/notes" % CLAUDE_ID,
            "claude-desktop/claude-code-sessions/notes", "claude-desktop/claude-code-sessions/x/notes",
            "claude-desktop/claude-code-sessions/x/y/notes", "antigravity/brain/notes",
            "antigravity/brain/c/.system_generated/notes", "antigravity/brain/c/.system_generated/logs/notes",
            "antigravity/annotations/notes",
        ):
            with self.subTest(link=linked), self.empty_stores() as (place, log):
                # Real logs around it do not make the link one.
                write_jsonl(os.path.join(place, "claude", "projects", "-work", CLAUDE_ID + ".jsonl"), [{}])
                for folder in ("sessions/2026/11/29", "archived_sessions"):
                    os.makedirs(os.path.join(place, "codex", folder))
                    shutil.copy(log, os.path.join(place, "codex", folder))
                write_jsonl(os.path.join(
                    place, "antigravity/brain/c/.system_generated/logs/transcript_full.jsonl"), [{}])
                project = os.path.join(place, "project")
                os.makedirs(project)
                summary = os.path.join(project, "summary.md")
                with open(summary, "w") as handle:
                    handle.write("old")
                link = os.path.join(place, linked)
                os.makedirs(os.path.dirname(link), exist_ok=True)
                os.symlink(project, link)
                code, _, err = self.run_cli(log, "--out", summary)
                self.assertEqual(code, 0, err)

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_never_replaces_other_files_given_by_a_path_through_the_stores(self):
        with self.empty_stores() as (place, log):
            notes = os.path.join(place, "dotfiles", "notes.md")
            os.makedirs(os.path.dirname(notes))
            with open(notes, "w") as handle:
                handle.write("irreplaceable")
            os.makedirs(os.path.join(place, "claude"))
            os.symlink(os.path.dirname(notes), os.path.join(place, "claude", "rules"))
            through = os.path.join(place, "claude", "rules", "notes.md")
            self.assert_out_refused(log, through, "--out points at a file of the session stores")

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_out_may_replace_files_that_are_not_of_the_stores(self):
        with self.empty_stores() as (place, log):
            project = os.path.join(place, "project")
            scratch = os.path.join(place, "antigravity", "brain", "c", "scratch")
            for folder in (project, os.path.dirname(scratch), os.path.join(place, "codex")):
                os.makedirs(folder)
            # A conversation's own files link to a project; that makes it no store.
            os.symlink(project, scratch)
            for target in (
                os.path.join(project, "notes.md"),
                # Passing through a store is not being in it.
                os.path.join(place, "codex", "..", "notes.md"),
                os.path.join(place, "codex", "..", "project", "notes.md"),
                os.path.join(scratch, "..", "other.md"),
            ):
                real = os.path.realpath(target)
                with open(real, "w") as handle:
                    handle.write("old")
                code, _, err = self.run_cli(log, "--out", target)
                self.assertEqual(code, 0, target + err)
                with open(real) as handle:
                    self.assertIn("hello", handle.read())

    def codex_log(self, number, records):
        sid = "0fa00000-0000-7000-8000-%012d" % number
        path = os.path.join(self.env["CODEX_HOME"], "sessions", "2026", "01", "02", "rollout-2026-01-06T00-00-00-%s.jsonl" % sid)
        write_jsonl(path, records)
        self.addCleanup(os.remove, path)
        return sid

    def question(self, text, **fields):
        return dict({"type": "response_item", "payload": {
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}}, **fields)

    def test_unreadable_history_base_is_stated(self):
        for number, base in enumerate((
            {"thread_id": CODEX_PARENT}, {"thread_id": "not-an-id", "end_ordinal_exclusive": 3},
            {"log_id": CODEX_PARENT, "end_ordinal_exclusive": 3}, "x", 3, [], {}, False,
            {"thread_id": CODEX_PARENT, "end_ordinal_exclusive": "3"},
            {"thread_id": CODEX_PARENT, "end_ordinal_exclusive": -1},
        )):
            sid = self.codex_log(number, [
                {"type": "session_meta", "ordinal": 3, "payload": {"id": "x", "history_base": base}}, self.question("本文", ordinal=4)])
            code, out, err = self.run_cli(sid, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertIn("本文", out)
            self.assertIn("a history_base this version cannot read", out, base)
            self.assertIn("(earlier history missing)", out, base)
        sid = self.codex_log(50, [{"type": "session_meta", "ordinal": 0, "payload": {"history_base": None}}, self.question("本文", ordinal=1)])
        self.assertNotIn("missing", self.run_cli(sid, "--stdout")[1])

    def test_gap_between_logs_is_stated(self):
        base = {"thread_id": CODEX_PARENT, "end_ordinal_exclusive": 3}
        for number, (start, payload, expected) in enumerate(((9, {"history_base": base}, 3), (2, {"history_base": base}, 3), (9, {}, 0))):
            sid = self.codex_log(number, [{"type": "session_meta", "ordinal": start, "payload": payload}, self.question("本文", ordinal=start + 1)])
            code, out, err = self.run_cli(sid, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertIn("starts at record %d, not %d" % (start, expected), out)
            self.assertIn("(earlier history missing)", out)
            self.assertEqual("親の質問" in out, bool(payload))
        # A gap later than the branch point loses nothing.
        middle = self.codex_log(60, [{"type": "session_meta", "ordinal": 9, "payload": {"history_base": base}}])
        sid = self.codex_log(61, [
            {"type": "session_meta", "ordinal": 2, "payload": {"history_base": {"thread_id": middle, "end_ordinal_exclusive": 2}}},
            self.question("本文", ordinal=3)])
        _, out, _ = self.run_cli(sid, "--stdout")
        self.assertIn("親の質問", out)
        self.assertNotIn("missing", out)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_unrelated_unreadable_folder_does_not_hide_a_codex_thread(self):
        locked = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-locked")
        os.mkdir(locked)
        os.chmod(locked, 0)
        try:
            partial = self.run_cli(CODEX_BASE_GONE, "--stdout")
            lost = self.run_cli(CODEX_LOST)
            resolved = self.run_cli("resolve", CODEX_LOST)
        finally:
            os.rmdir(locked)
        self.assertEqual(partial[0], 0, partial[2])
        self.assertIn("前半のない質問", partial[1])
        self.assertEqual(lost[0], sr.EXIT_NOT_FOUND, lost[2])
        self.assertEqual(resolved[0], sr.EXIT_NOT_FOUND, resolved[2])

    def test_resolve_says_when_a_log_is_missing(self):
        code, out, _ = self.run_cli("resolve", CODEX_LOST, "--json")
        self.assertEqual(code, sr.EXIT_NOT_FOUND)
        self.assertEqual([(s["id"], s["path"], s["note"]) for s in json.loads(out)["sessions"]], [(CODEX_LOST, "", "missing")])
        code, out, _ = self.run_cli("resolve", CODEX_LOST)
        self.assertEqual(code, sr.EXIT_NOT_FOUND)
        self.assertIn("[missing]", out)
        self.assertNotIn("path:", out)
        code, out, _ = self.run_cli("resolve", "Linked", "--json")  # several matches: each says for itself
        self.assertEqual(code, sr.EXIT_AMBIGUOUS)
        self.assertEqual({s["id"]: s["note"] for s in json.loads(out)["sessions"]},
                         {CODEX_PARENT: "", CODEX_CHAIN: "", CODEX_MOVED: "", CODEX_LOST: "missing"})

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_resolve_does_not_call_an_unreadable_log_missing(self):
        archive = os.path.join(self.env["CODEX_HOME"], "archived_sessions")
        os.chmod(archive, 0)
        try:
            one = self.run_cli("resolve", CODEX_MOVED)
            several = self.run_cli("resolve", "Linked", "--json")
        finally:
            os.chmod(archive, 0o700)
        self.assertEqual((one[0], one[1]), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot read " + archive, one[2])
        self.assertNotIn("missing", several[1])

    def test_values_of_the_wrong_type_do_not_stop_the_reading(self):
        for tool in KNOWN_RECORDS:
            path = write_wrong_types(self.root, tool)
            for detail in ("dialogue", "full"):
                code, out, err = self.run_cli(path, "--tool", tool, "--detail", detail, "--stdout")
                self.assertEqual(code, 0, err)
                self.assertTrue(out.endswith("残る本文\n"), tool)

    def test_only_the_final_top_level_type_selects_transcript_messages(self):
        for tool, kind, body in [
            ("claude", b'"type":"user"', b'"message":{"content":"text"}'),
            ("codex", b'"type":"response_item"', b'"payload":{"type":"message","role":"user","content":"text"}'),
        ]:
            # Write the bytes directly so duplicate keys and invalid UTF-8 reach the reader.
            message = b'{' + kind + b',' + body + b'}'
            quoted = json.dumps(message.decode("ascii")).encode("ascii")
            cases = [
                (b'{"type":"unused","quoted":' + quoted + b',"nested":' + message + b',' + body + b'}', []),
                (b'{"type":"unused",' + body + b',' + kind + b'}', ["text"]),
                (b'{' + kind + b',' + body + b',"type":"unused"}', []),
                (b'{' + body.replace(b"text", b"before\xffafter") + b',' + kind + b'}', ["before\ufffdafter"]),
            ]
            for line, expected in cases:
                with self.subTest(tool=tool, line=line):
                    path = os.path.join(self.root, "record-%s.jsonl" % tool)
                    with open(path, "wb") as handle:
                        handle.write(line + b"\n")
                    code, out, err = self.run_cli(path, "--tool", tool, "--detail", "full", "--stdout")
                    self.assertEqual(code, 0, err)
                    self.assertEqual(self.user_texts(out), expected)

    def test_payload_of_the_wrong_type_is_skipped(self):
        sid = self.codex_log(70, [{"type": kind, "payload": payload} for kind in ("session_meta", "response_item", "event_msg")
                                  for payload in (["x"], "x", 3, True)] + [self.question("残る本文")])
        code, out, err = self.run_cli(sid, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.user_texts(out), ["残る本文"])

    def user_texts(self, out):
        return [block.split("\n\n")[1].strip() for block in out.split("### User")[1:]]

    def test_log_that_continues_another_includes_the_shared_history(self):
        code, out, err = self.run_cli(CODEX_CHAIN, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.user_texts(out), ["親の質問", "子の質問", "書き直した質問"])
        self.assertIn("turns: all 3 ·", out)
        self.assertIn("親の質問 への回答", out)
        continued = [line for line in out.split("\n") if line.startswith("- continues: ")]
        self.assertEqual(len(continued), 2)  # oldest first
        self.assertIn(CODEX_PARENT, continued[0])
        self.assertTrue(continued[0].endswith("(records before 3)"), continued[0])
        self.assertTrue(continued[1].endswith("(records before 6)"), continued[1])
        _, last, _ = self.run_cli(CODEX_CHAIN, "--turns", "3")
        self.assertEqual(self.user_texts(last), ["書き直した質問"])

    def test_shared_history_ends_at_the_earliest_branch_point(self):
        code, out, err = self.run_cli(CODEX_REBRANCH, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertIn("### User\n\n親の質問\n\nさらに前から分岐\n", out)  # cut before the parent's answer: one turn
        self.assertNotIn("親の質問 への回答", out)
        self.assertNotIn("子の質問", out)
        self.assertNotIn("missing", out)

    def test_missing_shared_history_is_stated(self):
        for sid, text in ((CODEX_BASE_GONE, "前半のない質問"), (CODEX_BASE_SHORT, "前半が短い質問"), (CODEX_BASE_LOOP, "自分を指す質問")):
            code, out, err = self.run_cli(sid, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertIn(text, out)
            self.assertIn("- warning: earlier history is incomplete", out, sid)
            self.assertIn("(earlier history missing)", out, sid)
        self.assertIn("(records before 5) was not found", self.run_cli(CODEX_BASE_GONE, "--stdout")[1])
        self.assertIn("ends at record 5", self.run_cli(CODEX_BASE_SHORT, "--stdout")[1])
        self.assertIn("(records before 3) was not found", self.run_cli(CODEX_BASE_LOOP, "--stdout")[1])
        _, out, _ = self.run_cli(CODEX_CHAIN, "--stdout")
        self.assertNotIn("missing", out)

    def test_replacement_log_moved_since_it_was_indexed(self):
        code, out, err = self.run_cli(CODEX_MOVED, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.user_texts(out), ["置換後の本文"])
        _, out, _ = self.run_cli("resolve", CODEX_MOVED, "--json")
        self.assertEqual([s["path"] for s in json.loads(out)["sessions"]], [self.moved_path])

    def test_old_log_never_stands_in_for_a_lost_replacement(self):
        code, out, err = self.run_cli(CODEX_LOST, "--stdout")
        self.assertEqual((code, out), (sr.EXIT_NOT_FOUND, ""))
        self.assertIn("its transcript file is missing", err)

    @unittest.skipIf(os.name == "nt", "symlinks")
    def test_newest_log_is_missing_when_the_index_has_no_path(self):
        with self.empty_stores() as (place, log):
            archive = os.path.join(place, "codex", "archived_sessions")
            os.makedirs(archive)
            shutil.copyfile(log, os.path.join(archive, "rollout-2026-01-01-%s.jsonl" % CODEX_TWIN_B))
            newest = "rollout-2026-01-02-%s_%s.jsonl" % (CODEX_TWIN_B, CODEX_CHAIN_LOG)
            os.symlink(os.path.join(place, "gone"), os.path.join(archive, newest))
            self.index_codex(os.path.join(place, "codex", "state_5.sqlite"), "").close()

            code, out, err = self.run_cli("Indexed name", "--stdout")
            self.assertEqual((code, out), (sr.EXIT_NOT_FOUND, ""))
            self.assertIn("its transcript file is missing", err)
            code, out, err = self.run_cli("resolve", CODEX_TWIN_B, "--json")
            self.assertEqual(code, sr.EXIT_NOT_FOUND, err)
            self.assertEqual([(s["path"], s["note"]) for s in json.loads(out)["sessions"]], [("", "missing")])

    @unittest.skipIf(os.name == "nt" or not can_zst(), "needs symlinks and zstd")
    def test_moved_compressed_log_with_a_dangling_uncompressed_name(self):
        with self.empty_stores() as (place, log):
            archive = os.path.join(place, "codex", "archived_sessions")
            os.makedirs(archive)
            name = "rollout-2026-01-02-%s.jsonl" % CODEX_TWIN_B
            moved = os.path.join(archive, name)
            shutil.copyfile(log, moved)
            compress_zst(moved)
            os.symlink(os.path.join(place, "gone"), moved)
            recorded = os.path.join(place, "old", name)
            self.index_codex(os.path.join(place, "codex", "state_5.sqlite"), recorded).close()

            code, out, err = self.run_cli(CODEX_TWIN_B, "--stdout")
            self.assertEqual(code, 0, err)
            self.assertEqual(self.user_texts(out), ["hello"])
            self.assertIn("- source: " + moved + ".zst", out)

    @unittest.skipIf(os.name == "nt" or not can_zst(), "needs symlinks and zstd")
    def test_compressed_parent_with_a_dangling_uncompressed_name(self):
        plain = self.chain_bases[1][:-4]
        os.symlink(os.path.join(self.root, "gone"), plain)
        self.addCleanup(os.unlink, plain)
        code, out, err = self.run_cli(CODEX_CHAIN, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.user_texts(out), ["親の質問", "子の質問", "書き直した質問"])
        self.assertNotIn("earlier history missing", out)

    def test_unindexed_thread_with_two_logs_is_one_session(self):
        code, out, err = self.run_cli(CODEX_TWO_LOGS, "--stdout")
        self.assertEqual(code, 0, err)
        self.assertEqual(self.user_texts(out), ["置換後の本文"])

    def test_rollout_read_by_path_has_its_thread_id(self):
        code, out, _ = self.run_cli("resolve", self.chain_path, "--json")
        self.assertEqual(code, 0)
        self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [CODEX_CHAIN])
        _, out, _ = self.run_cli(self.chain_path, "--stdout")
        self.assertEqual(self.user_texts(out), ["親の質問", "子の質問", "書き直した質問"])

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_unreadable_codex_folder_is_not_a_lost_log(self):
        archive = os.path.join(self.env["CODEX_HOME"], "archived_sessions")
        os.chmod(archive, 0)
        try:
            code, out, err = self.run_cli(CODEX_CHAIN, "--stdout")
        finally:
            os.chmod(archive, 0o700)
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("cannot read " + archive, err)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_unreadable_log_folder_is_an_error_not_a_miss(self):
        path = self.conversation("aaaa0000-0000-4000-8000-000000000005", ["locked"])
        folder = os.path.dirname(path)
        os.chmod(folder, 0)
        try:
            results = [self.run_cli(ref) for ref in ("aaaa0000-0000-4000-8000-000000000005", path)]
        finally:
            os.chmod(folder, 0o700)
        for code, out, err in results:
            self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
            self.assertIn("cannot read " + folder, err)

    def test_rereading_leaves_the_written_file_alone(self):
        cid = "aaaa0000-0000-4000-8000-000000000006"
        self.conversation(cid, ["unchanged"])
        _, out, _ = self.run_cli(cid, "--inline-limit", "10")
        path = self.written_path(out)
        os.utime(path, ns=(1, 1))
        before = os.stat(path)
        _, again, _ = self.run_cli(cid, "--inline-limit", "10")
        after = os.stat(self.written_path(again))
        self.assertEqual((before.st_ino, before.st_mtime_ns), (after.st_ino, after.st_mtime_ns))

    @unittest.skipIf(os.name == "nt", "an open file cannot be replaced")
    def test_out_replaces_a_file_in_one_step(self):
        cid = "aaaa0000-0000-4000-8000-000000000007"
        self.conversation(cid, ["first"])
        folder = os.path.join(self.root, "out-folder")
        target = os.path.join(folder, "copy.md")
        self.run_cli(cid, "--out", target)
        with open(target, encoding="utf-8") as reader:  # opened before, read after
            self.conversation(cid, ["second"])
            code, _, err = self.run_cli(cid, "--out", target)
            self.assertEqual(code, 0, err)
            self.assertIn("answer to first", reader.read())
        with open(target, encoding="utf-8") as handle:
            self.assertIn("answer to second", handle.read())
        self.assertEqual(os.listdir(folder), ["copy.md"])
        self.assertEqual(os.stat(target).st_mode & 0o777, 0o600)
        link = os.path.join(folder, "link.md")
        os.symlink("copy.md", link)
        self.conversation(cid, ["third"])
        self.run_cli(cid, "--out", link)
        self.assertTrue(os.path.islink(link))
        with open(target, encoding="utf-8") as handle:
            self.assertIn("answer to third", handle.read())
        code, _, err = self.run_cli(cid, "--out", os.devnull)
        self.assertEqual(code, 0, err)

    def test_dotless_i_is_not_i(self):
        dotless, dotted = "aaaa0000-0000-4000-8000-000000000008", "aaaa0000-0000-4000-8000-000000000009"
        notes = os.path.join(self.env["SESSION_READER_ANTIGRAVITY_DIR"], "annotations")
        for cid, title in ((dotless, "Isı notu ΟΔΟΣ"), (dotted, "Isi notu ΟΔΟΣ1")):
            self.conversation(cid, ["x"])
            with open(os.path.join(notes, cid + ".pbtxt"), "w", encoding="utf-8") as handle:
                handle.write('title:"%s"' % title)
        for query, expected in (("Isı notu", {dotless}), ("ISI NOTU", {dotted}), ("οδος", {dotless, dotted})):
            _, out, _ = self.run_cli("resolve", query, "--json")
            self.assertEqual({s["id"] for s in json.loads(out)["sessions"]}, expected, query)

    def test_version(self):
        for flag in ("--version", "-V"):
            self.assertEqual(self.run_cli(flag), (0, "session-reader %s\n" % sr.VERSION, ""))


class ScriptOnlyTests(unittest.TestCase):
    """Paths only the Python script has; the binary's are covered by its unit tests."""

    def setUp(self):
        self.folder = tempfile.mkdtemp(prefix="session-reader-test-")
        self.addCleanup(shutil.rmtree, self.folder)

    @unittest.skipUnless(can_zst(), "needs zstd support to build the fixture")
    def test_zstandard_module_reads_every_frame_and_reports_damage(self):
        # Stands in for the third-party module: same objects, same attributes.
        try:
            from compression import zstd
        except ImportError:
            self.skipTest("needs compression.zstd")
        module = types.ModuleType("zstandard")
        module.ZstdError = zstd.ZstdError
        module.ZstdDecompressor = type("ZstdDecompressor", (), {"decompressobj": lambda self: zstd.ZstdDecompressor()})
        frames = [zstd.compress(json.dumps({"n": n}).encode() + b"\n") for n in range(3)]
        whole = b"".join(frames)
        path = os.path.join(self.folder, "x.jsonl.zst")
        cases = [(whole, 3), (whole[:-5], None), (frames[0] + frames[1][:4], None), (b"", None), (whole + b"garbage!", None)]
        with mock.patch.dict(sys.modules, {"compression": None, "compression.zstd": None, "zstandard": module}):
            for data, count in cases:
                with open(path, "wb") as handle:
                    handle.write(data)
                if count:
                    self.assertEqual([record["n"] for record in sr.iter_json_lines(path)], list(range(count)))
                else:
                    with self.assertRaisesRegex(sr.ReaderError, "cannot decompress"):
                        list(sr.iter_json_lines(path))

    def test_read_error_names_the_file(self):
        class Failing(io.StringIO):
            def __next__(self):
                raise OSError(5, "Input/output error")

        with mock.patch.object(sr, "open_text", lambda path: Failing()):
            with self.assertRaises(OSError) as caught:
                list(sr.iter_json_lines("some.jsonl"))
        self.assertEqual(caught.exception.filename, "some.jsonl")

    def test_a_failed_write_removes_only_empty_folders_of_its_own(self):
        existing = os.path.join(self.folder, "existing")
        os.mkdir(existing)
        for other in (None, "new", os.path.join("new", "a")):  # where another process puts a file meanwhile
            def fail(draft, path):
                if other:
                    with open(os.path.join(existing, other, "theirs.md"), "w") as handle:
                        handle.write("theirs")
                raise OSError(28, "No space left on device")

            with self.subTest(other=other), mock.patch.object(sr.os, "replace", fail):
                with self.assertRaises(OSError):
                    sr.write_private(os.path.join(existing, "new", "a", "o.md"), "text", shared_folder=False)
                left = {os.path.relpath(os.path.join(at, name), existing)
                        for at, folders, files in os.walk(existing) for name in folders + files}
                shutil.rmtree(existing)
                os.mkdir(existing)
                self.assertEqual(left, {os.path.join(other, "theirs.md"), other, "new"} if other else set())

    def test_a_folder_another_process_makes_first_is_used_and_kept(self):
        make = os.mkdir

        def beaten(folder, mode=0o777):
            if os.path.basename(folder) == "theirs":
                make(folder)
            make(folder, mode)

        place = os.path.join(self.folder, "race")
        make(place)
        path = os.path.join(place, "theirs", "ours", "o.md")
        with mock.patch.object(sr.os, "mkdir", beaten):
            with mock.patch.object(sr.os, "replace", side_effect=OSError(28, "No space left on device")):
                with self.assertRaises(OSError):
                    sr.write_private(path, "text", shared_folder=False)
            self.assertEqual([names for _, names, _ in os.walk(place)], [["theirs"], []])
            os.rmdir(os.path.join(place, "theirs"))
            sr.write_private(path, "text", shared_folder=False)
        self.assertTrue(os.path.isfile(path))

    def test_writing_over_a_hard_link_leaves_the_other_name_alone(self):
        original, alias = os.path.join(self.folder, "original"), os.path.join(self.folder, "alias")
        with open(original, "w") as handle:
            handle.write("transcript")
        os.link(original, alias)
        sr.write_private(alias, "copy", shared_folder=False)
        with open(original) as handle:
            self.assertEqual(handle.read(), "transcript")
        with open(alias) as handle:
            self.assertEqual(handle.read(), "copy")


class ValueTests(StoreFixture):
    """Values that are missing, of another type, or not what they claim to be."""

    def transcript(self, name, records):
        path = os.path.join(self.env["TMPDIR"], name)
        write_jsonl(path, records)
        return path

    def test_a_turn_is_dated_by_its_first_readable_time(self):
        def said(kind, text, stamp):
            return {"type": kind, "sessionId": "s", "timestamp": stamp, "message": {"role": kind, "content": text}}

        path = self.transcript("times.jsonl", [
            said("user", "first", "soon"), said("assistant", "second", "2026-13-40T00:00:00Z"),
            said("assistant", "third", "2026-01-02T03:04:05Z"), said("assistant", "fourth", "2026-05-06T07:08:09Z"),
        ])
        code, out, err = self.run_cli(path, "--tool", "claude")
        self.assertEqual(code, 0, err)
        self.assertIn("## Turn 1 — " + sr.local_time("2026-01-02T03:04:05Z") + "\n", out)

    def test_turns_are_checked_before_anything_is_read(self):
        for ref in (CLAUDE_ID, "nothing is called this"):
            with self.subTest(ref=ref):
                code, out, err = self.run_cli(ref, "--turns", "x")
                self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
                self.assertIn("--turns expects", err)

    def test_missing_names_and_other_types_are_not_spelled_as_python_does(self):
        def item(**payload):
            return {"timestamp": "2026-01-02T03:04:05Z", "type": "response_item", "payload": payload}

        path = self.transcript("rollout-values.jsonl", [
            item(type="message", role="user", content=[{"type": "input_text", "text": "question"}]),
            item(type="message", role=None, content=[{"type": "input_text", "text": "no role"}]),
            item(type="message", content=[{"type": "input_text", "text": "role left out"}]),
            item(type="function_call", name=None, call_id="a", arguments={"command": True}),
            item(type="function_call", call_id="b", arguments={"command": ["run", None, False, 2]}),
            item(type="function_call_output", call_id="b", output=True),
            {"timestamp": "t", "type": "event_msg", "payload": {"type": "turn_aborted", "reason": None}},
        ])
        code, out, err = self.run_cli(path, "--detail", "full")
        self.assertEqual(code, 0, err)
        for expected in ("> [note] [?] no role", "> [note] [?] role left out", "- → ?: true", "- → ?: run null false 2",
                         "turn aborted (interrupted)", "  ```\n  true\n  ```"):
            self.assertIn(expected, out)
        for python in ("None", "True", "False"):
            self.assertNotIn(python, out)

    def test_sessions_a_moment_apart_are_listed_in_order(self):
        projects = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-moment")
        ids = ["aaaaaaaa-0000-4000-8000-00000000000%d" % number for number in (1, 2, 3)]
        moment = 1_900_000_000_000_000_000
        for sid, later in zip(ids, (0, 200, 100)):
            path = os.path.join(projects, sid + ".jsonl")
            write_jsonl(path, [{"type": "user", "sessionId": sid, "cwd": "/work/moment", "message": {"content": "hello"}}])
            os.utime(path, ns=(moment + later, moment + later))
            if os.stat(path).st_mtime_ns != moment + later:
                self.skipTest("this file system does not keep nanoseconds")
        code, out, err = self.run_cli("list", "--cwd", "/work/moment", "--json")
        self.assertEqual(code, 0, err)
        self.assertEqual([s["id"] for s in json.loads(out)], [ids[1], ids[2], ids[0]])

    def test_codex_threads_updated_in_one_second_are_ordered_by_the_millisecond(self):
        ids = ["01a2025a-0000-7000-8000-0000000005%02d" % number for number in range(4)]
        index = os.path.join(self.env["TMPDIR"], "codex-ms", "state_5.sqlite")
        os.makedirs(os.path.dirname(index))
        con = sqlite3.connect(index)
        con.execute("create table threads (id text, rollout_path text, cwd text, updated_at integer, updated_at_ms integer)")
        # The last two have no milliseconds: an index row written by an older Codex.
        for sid, ms in zip(ids, (1767400000100, 1767400000900, None, 0)):
            con.execute("insert into threads values (?, '', '/work/ms', ?, ?)", (sid, 1767400001 if not ms else 1767400000, ms))
        con.commit()
        con.close()
        with mock.patch.dict(os.environ, {"CODEX_HOME": os.path.dirname(index)}):
            code, out, err = self.run_cli("list", "--tool", "codex", "--json")
        self.assertEqual(code, 0, err)
        self.assertEqual([s["id"] for s in json.loads(out)], [ids[2], ids[3], ids[1], ids[0]])

    def test_a_column_named_rowid_does_not_change_which_thread_an_id_finds(self):
        ids = ["01a2025a-0000-7000-8000-00000000060%d" % number for number in range(2)]
        for column in ("rowid integer default 7", "RowID integer",
                       "rowid integer generated always as (length(id)) virtual",
                       "RowID integer generated always as (null) stored"):
            with self.subTest(column=column), tempfile.TemporaryDirectory(dir=self.root) as home:
                con = sqlite3.connect(os.path.join(home, "state_5.sqlite"))
                con.execute("create table threads (id text primary key, rollout_path text, %s)" % column)
                con.executemany("insert into threads (id, rollout_path) values (?, '')", [(sid,) for sid in ids])
                con.commit()
                con.close()
                with mock.patch.dict(os.environ, {"CODEX_HOME": home}):
                    code, out, err = self.run_cli("resolve", ids[0], "--tool", "codex", "--json")
                self.assertEqual([s["id"] for s in json.loads(out)["sessions"]], [ids[0]], err)

    def test_a_saved_slice_is_named_by_its_turns_not_their_spelling(self):
        names = set()
        for spelling in ("1-2", "01-002"):
            code, out, err = self.run_cli(CLAUDE_ID, "--turns", spelling, "--inline-limit", "0")
            self.assertEqual(code, 0, err)
            names.add(re.search(r"written to:\n(.*)", out).group(1))
        self.assertEqual(len(names), 1)
        self.assertIn("-turns1-2-", names.pop())
        for digits in ("9" * 30, "9" * 5000):  # Python's int refuses to read more than 4,300
            code, out, err = self.run_cli(CLAUDE_ID, "--turns", "-" + digits, "--inline-limit", "0")
            self.assertEqual(code, 0, err)
            self.assertIn("-turns-%d-" % (2**64 - 1), out)
            self.assertEqual(self.run_cli(CLAUDE_ID, "--turns", digits + "-"), (
                sr.EXIT_ERROR, "", "--turns %s- selects no turn (the session has 2 turns)\n" % digits))

    def test_turns_that_select_no_turn_are_an_error(self):
        target = os.path.join(self.root, "none.md")
        folder = os.path.join(self.env["TMPDIR"], "session-reader")
        saved = os.listdir(folder) if os.path.isdir(folder) else None
        for spelling in ("999", "0", "5-3", "03-"):
            for extra in ((), ("--index",), ("--stdout",), ("--inline-limit", "0"), ("--out", target)):
                with self.subTest(spelling=spelling, extra=extra):
                    self.assertEqual(
                        self.run_cli(CLAUDE_ID, "--turns", spelling, *extra),
                        (sr.EXIT_ERROR, "", "--turns %s selects no turn (the session has 2 turns)\n" % spelling))
        self.assertFalse(os.path.exists(target))
        self.assertEqual(os.listdir(folder) if os.path.isdir(folder) else None, saved)
        subagent = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID, "subagents", "agent-abc.jsonl")
        self.assertEqual(self.run_cli(subagent, "--turns", "2"),
                         (sr.EXIT_ERROR, "", "--turns 2 selects no turn (the session has 1 turn)\n"))
        # --turns counts before --tail, and a reference that matches nothing comes first.
        code, out, err = self.run_cli(CLAUDE_ID, "--turns", "3", "--tail", "1")
        self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
        self.assertIn("selects no turn", err)
        code, out, err = self.run_cli("nothing is called this", "--turns", "999")
        self.assertEqual((code, out), (sr.EXIT_NOT_FOUND, ""))

    def test_turns_partly_outside_the_session_show_the_rest(self):
        for spelling, shown in (("2-999", "2-2"), ("0-1", "1-1"), ("-999", "1-2"), ("2-", "2-2")):
            for extra in (("--stdout",), ("--index",)):
                with self.subTest(spelling=spelling, extra=extra):
                    code, out, err = self.run_cli(CLAUDE_ID, "--turns", spelling, *extra)
                    self.assertEqual((code, err), (0, ""))
                    self.assertIn("- turns: %s of 2 · detail: dialogue" % shown, out)
        code, out, err = self.run_cli(CLAUDE_ID, "--tail", "999", "--stdout")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("- turns: 1-2 of 2 · detail: dialogue", out)
        self.assertIn("## Turn 2", out)

    def test_only_ascii_digits_are_numbers(self):
        for spelling in ("２", "-２", "1-２", "١"):
            with self.subTest(spelling=spelling):
                code, out, err = self.run_cli(CLAUDE_ID, "--turns", spelling)
                self.assertEqual((code, out), (sr.EXIT_ERROR, ""))
                self.assertIn("--turns expects", err)
        path = self.transcript("wide.jsonl", [
            {"type": "user", "sessionId": "s", "timestamp": "2026-01-02T０３:04:05Z", "message": {"role": "user", "content": "hi"}},
        ])
        code, out, err = self.run_cli(path, "--tool", "claude")
        self.assertEqual(code, 0, err)
        self.assertIn("## Turn 1\n", out)


class ArgumentTests(StoreFixture):
    def test_option_names_must_be_complete_and_given_once(self):
        target = os.path.join(self.root, "report.md")
        for args in (
            (CLAUDE_ID, "--index", "--out", target, "--out", ""),
            (CLAUDE_ID, "--index", "--index"), (CLAUDE_ID, "--stdout", "--stdout"),
            (CLAUDE_ID, "--out", target, "--out=" + target),
            (CLAUDE_ID, "--i", "99999"), (CLAUDE_ID, "--in", "99999"), (CLAUDE_ID, "--det", "full"),
            ("resolve", CLAUDE_ID, "--js"), ("resolve", CLAUDE_ID, "--json", "--json"),
            ("list", "--que=token"), ("list", "--query=", "--query", "token"),
        ):
            with self.subTest(args=args):
                self.assertEqual(self.run_cli(*args)[:2], (2, ""))
        self.assertFalse(os.path.exists(target))

    def test_numeric_options_take_unsigned_decimal_integers(self):
        maximum = str(2 * sys.maxsize + 1)
        for args, option in [((CLAUDE_ID, "--index"), "--inline-limit"), ((CLAUDE_ID,), "--tail"), (("list",), "--limit")]:
            for value in ("-1", "-0", "1_0", "１２", " 1", str(int(maximum) + 1)):
                with self.subTest(option=option, value=value):
                    self.assertEqual(self.run_cli(*args, option + "=" + value)[:2], (2, ""))
            for value in ("0", "+01", maximum):
                with self.subTest(option=option, value=value):
                    self.assertEqual(self.run_cli(*args, option, value)[0], 0)

    def test_arguments_that_are_not_utf8_are_refused(self):
        bad = "\udcff"  # how the byte 0xFF is passed on to a process
        here = os.path.join(self.env["TMPDIR"], "arguments")
        os.mkdir(here)
        run = run_binary if BIN else run_script
        for argv in (
            [bad], ["show", bad], ["a" + bad + "b"], [bad, "--help"], ["--help", bad],
            [CLAUDE_ID, "--out", bad + ".md"], [CLAUDE_ID, "--out", "new/%s/o.md" % bad], [CLAUDE_ID, "--out=" + bad],
            [CLAUDE_ID, "--turns", bad], [CLAUDE_ID, "--tail", bad], [CLAUDE_ID, "--detail", bad],
            ["list", "--query", bad], ["list", "--cwd", bad], ["list", "--since", bad],
            ["resolve", bad], ["resolve", "--json", bad], ["resolve", CLAUDE_ID, bad],
        ):
            with self.subTest(argv=argv):
                self.assertEqual(run(argv, here), (sr.EXIT_ERROR, "", "arguments must be valid UTF-8\n"))
                self.assertEqual(os.listdir(here), [])
        self.assertEqual(run(["--no-such-option"], here)[0], 2)
        # Anything that is UTF-8 is not affected.
        for text in ("日本語", "🦀", "\ufffd", "e\u0301"):
            with self.subTest(text=text):
                self.assertEqual(run(["resolve", text], here)[0], sr.EXIT_NOT_FOUND)


class OutputTests(StoreFixture):
    """What becomes of the result when stdout does not take it."""

    COMMANDS = (
        [CLAUDE_ID], [CLAUDE_ID, "--stdout"], [CLAUDE_ID, "--out", "o.md"], ["list"], ["list", "--json"],
        ["resolve", CLAUDE_ID], ["resolve", "nothing is called this"], ["--version"], ["--help"],
    )

    def run_with(self, argv, **options):
        command = [BIN] if BIN else [sys.executable, SCRIPT]
        with tempfile.TemporaryDirectory() as here:
            options.setdefault("stderr", subprocess.PIPE)
            done = subprocess.run(command + argv, cwd=here, **options)
            return done.returncode, done.stderr, os.listdir(here)

    @unittest.skipIf(os.name == "nt", "needs resource limits")
    def test_output_that_cannot_be_written_is_an_error(self):
        import resource

        size = 1 << 20  # more than --out writes, so that only stdout meets the limit
        for argv in self.COMMANDS:
            for room in (0, 10):  # bytes that can still be written
                for both in (False, True):
                    with self.subTest(argv=argv, room=room, both=both), tempfile.TemporaryFile() as full:
                        full.seek(size - room)
                        code, err, files = self.run_with(
                            argv, stdout=full, stderr=full if both else subprocess.PIPE,  # > file 2>&1
                            preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_FSIZE, (size, size)))
                        self.assertEqual(code, sr.EXIT_ERROR)
                        self.assertEqual(err, None if both else b"cannot write to stdout\n")
                        self.assertEqual(files, ["o.md"] if "--out" in argv else [])

    @unittest.skipIf(os.name == "nt", "needs resource limits")
    def test_an_error_that_cannot_be_written_keeps_its_exit_code(self):
        import resource

        for argv, expected in (
            (["list", "--no-such-option"], 2), (["show"], 2),
            ([CLAUDE_ID, "--turns", "x"], sr.EXIT_ERROR), (["nothing is called this"], sr.EXIT_NOT_FOUND),
        ):
            for room in (0, 10):
                with self.subTest(argv=argv, room=room), tempfile.TemporaryFile() as full:
                    full.seek(1000 - room)
                    code, _, _ = self.run_with(
                        argv, stdout=subprocess.PIPE, stderr=full,
                        preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_FSIZE, (1000, 1000)))
                    self.assertEqual(code, expected)

    def test_a_closed_pipe_is_not_an_error(self):
        for argv in self.COMMANDS:
            with self.subTest(argv=argv):
                reader, writer = os.pipe()
                os.close(reader)
                try:
                    code, err, _ = self.run_with(argv, stdout=writer)
                finally:
                    os.close(writer)
                self.assertEqual((code, err), (sr.EXIT_NOT_FOUND if "nothing is called this" in argv else 0, b""))

    @unittest.skipIf(os.name == "nt", "POSIX descriptors")
    def test_a_closed_stdout_is_not_an_error(self):
        for argv in self.COMMANDS:
            with self.subTest(argv=argv):
                code, err, _ = self.run_with(argv, preexec_fn=lambda: os.close(1))
                self.assertEqual((code, err), (sr.EXIT_NOT_FOUND if "nothing is called this" in argv else 0, b""))

    def test_output_is_utf8_with_plain_line_ends_everywhere(self):
        command = [BIN] if BIN else [sys.executable, SCRIPT]
        for encoding in ("cp932", "cp1252"):  # what Windows would use
            with self.subTest(encoding=encoding):
                env = dict(os.environ, PYTHONIOENCODING=encoding)
                # Nor does the default come from the locale.
                locale = dict(env, LC_ALL="en_US.ISO8859-1", PYTHONUTF8="0")
                done = subprocess.run(command + [CLAUDE_MIX_ID], capture_output=True, env=locale)
                self.assertEqual((done.returncode, done.stderr), (0, b""))
                self.assertEqual(done.stdout.decode("utf-8"), run_python([CLAUDE_MIX_ID])[1])
                done = subprocess.run(command + [CLAUDE_ID, "--turns", "日本語🦀"], capture_output=True, env=env)
                self.assertEqual((done.returncode, done.stdout), (sr.EXIT_ERROR, b""))
                self.assertEqual(
                    done.stderr.decode("utf-8"), '--turns expects N, A-B, A- or -B (got "日本語🦀")\n')


@unittest.skipIf(BIN, "an option of Python")
class UnbufferedOutputTests(OutputTests):
    """The same under `python -u`."""

    def setUp(self):
        unbuffered = mock.patch.dict(os.environ, PYTHONUNBUFFERED="1")
        unbuffered.start()
        self.addCleanup(unbuffered.stop)


class ListTests(StoreFixture):
    def test_since_refuses_non_ascii_digits(self):
        for date in ("２０２６-01-02", "2026-０1-02", "2026-01-0２"):
            with self.subTest(date=date):
                code, out, err = self.run_cli("list", "--since", date)
                self.assertEqual((code, out, err), (sr.EXIT_ERROR, "", "--since expects YYYY-MM-DD\n"))

    def test_since_starts_at_local_midnight_however_the_date_is_written(self):
        before, on = "88888888-8888-4888-8888-888888888881", "88888888-8888-4888-8888-888888888882"
        folder = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-midnight")
        self.addCleanup(shutil.rmtree, folder)
        midnight = int(time.mktime((2031, 5, 7, 0, 0, 0, 0, 0, -1)))
        # Transcript timestamps fall on the other side of the cutoff from the file mtimes.
        for sid, moment, stamp in [(before, midnight - 1, "2032-01-01T00:00:00Z"), (on, midnight, "2030-01-01T00:00:00Z")]:
            path = os.path.join(folder, sid + ".jsonl")
            write_jsonl(path, [{"type": "user", "sessionId": sid, "timestamp": stamp, "message": {"role": "user", "content": "x"}}])
            os.utime(path, ns=(moment * 10**9, moment * 10**9))

        def listed(*since):
            code, out, err = self.run_cli("list", "--all", "--json", "--limit", "0", *since)
            self.assertEqual((code, err), (0, ""))
            return [session["id"] for session in json.loads(out)]

        def of_the_two(*since):  # whatever else the stores hold, and whenever this runs
            return [sid for sid in listed(*since) if sid in (before, on)]

        everything = listed()
        self.assertGreater(len(everything), 2)
        self.assertEqual(of_the_two(), [on, before])
        self.assertEqual(of_the_two("--since", "2031-05-06"), [on, before])
        self.assertEqual(of_the_two("--since", "2031-05-08"), [])
        for date in ("2031-05-07", "2031-5-7", "2031-05-7", "2031-5-07", "2031-05- 7", " 2031-05-07", "2031-05-07 ",
                     "\t2031-05-07\n"):
            with self.subTest(date=date):
                self.assertEqual(of_the_two("--since", date), [on])
        for date in ("0001-01-01", "1601-01-01", "1969-12-31", "1970-01-01"):
            with self.subTest(date=date):
                self.assertEqual(listed("--since", date), everything)
        for date in ("9999-12-30", "9999-12-31"):
            with self.subTest(date=date):
                self.assertEqual(self.run_cli("list", "--all", "--since", date), (0, "no sessions match\n", ""))

    def test_since_refuses_what_is_not_one_date(self):
        for date in ("+2026-01-03", "26-01-03", "0000-01-01", "02026-01-03", "2026-01-003", "2026-001-03", "2026-02-30",
                     "2026-00-10", "2026-13-01", "2026-01-03x", "2026 -01-03", "2026/01/03", "20260103", "2026-01-03T00",
                     "2026-01- 03", "2026-01-  3", "2026- 1-03", " "):
            with self.subTest(date=date):
                code, out, err = self.run_cli("list", "--since", date)
                self.assertEqual((code, out, err), (sr.EXIT_ERROR, "", "--since expects YYYY-MM-DD\n"))

    def test_list_filters_and_orders_across_tools(self):
        code, out, _ = self.run_cli("list", "--json")
        self.assertEqual(code, 0)
        listed = json.loads(out)
        self.assertEqual({s["tool"] for s in listed}, set(sr.TOOLS))
        self.assertEqual(listed, sorted(listed, key=lambda s: s["updated"], reverse=True))
        _, out, _ = self.run_cli("list", "--query", "parser", "--json")
        self.assertEqual({s["id"] for s in json.loads(out)}, {CODEX_TWIN_A, CODEX_TWIN_B})
        _, out, _ = self.run_cli("list", "--cwd", "gamma", "--json")
        self.assertEqual([s["id"] for s in json.loads(out)], [AGY_ID])


class SearchTests(StoreFixture):
    def log(self, folder, sid, records):
        project = os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", folder)
        self.addCleanup(shutil.rmtree, project)
        path = os.path.join(project, sid + ".jsonl")
        write_jsonl(path, [dict(r, sessionId=sid, cwd="/work/" + folder) for r in records])
        return path

    def test_search_usage(self):
        for args in [(), ("",), ("　\t",), ("two", "phrases"), ("one", "--json"), ("one", "--limit", "-1"), ("-1",), ("-1", "--")]:
            code, out, _ = self.run_cli("search", *args)
            self.assertEqual((code, out), (2, ""), args)
        self.assertEqual(self.run_cli("search", "--tool", "claude", "--", "-1")[0], 3)

    def test_show_resolves_a_session_named_search(self):
        self.log("named", "aaaa0000-0000-4000-8000-000000000001", [
            {"type": "custom-title", "customTitle": "search"}, {"type": "user", "message": {"content": "hello"}}])
        self.assertIn("### User\n\nhello", self.run_cli("show", "search")[1])

    def test_search_turns_use_show_boundaries_and_only_spoken_text(self):
        code, out, err = self.run_cli("search", "質問B", "--tool", "claude")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("- Turn 2, user: 質問B\n", out)
        for phrase in ("Preamble before", "考え中", "Mixed records", "orphan output", "src/lib.rs",
                       "Summary of everything", "hidden", "Tests Tests added"):
            self.assertEqual(self.run_cli("search", phrase, "--tool", "claude")[0], 3, phrase)

    def test_search_ascii_unicode_and_excerpt_edges(self):
        sid = "aaaa0000-0000-4000-8000-000000000002"
        self.log("excerpt", sid, [
            {"type": "user", "message": {"content": "😀" * 30 + "Straße\n ＬＴＯ " + "終" * 100}},
            {"type": "assistant", "message": {"content": "STRASSE LTO repeated"}},
            {"type": "user", "message": {"content": "表記 ｶﾞ  END"}},
        ])
        code, out, err = self.run_cli("search", "STRASSE lto", "--cwd", "excerpt")
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(out.splitlines()[-1], "- Turn 1, user: …" + "😀" * 24 + "Straße ＬＴＯ " + "終" * 61 + "…")
        self.assertIn("- Turn 2, user: 表記 ガ end\n", self.run_cli("search", "ガ", "--cwd", "excerpt")[1])

    def test_search_excerpt_uses_character_offsets_in_normalized_text(self):
        self.log("normalized", "aaaa0000-0000-4000-8000-000000000010", [
            {"type": "user", "message": {"content": "前" * 30 + " ｶﾞ " + "終" * 100}}])
        code, out, err = self.run_cli("search", "ガ", "--tool", "claude", "--cwd", "normalized")
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(out.splitlines()[-1], "- Turn 1, user: …" + "前" * 23 + " ガ " + "終" * 70 + "…")

    def test_search_retains_final_matching_turns_and_caps_numbers(self):
        sid = "aaaa0000-0000-4000-8000-000000000003"
        records = []
        for _ in range(15):
            records.extend([{"type": "user", "message": {"content": "find me"}},
                            {"type": "assistant", "message": {"content": "find me again"}}])
        path = self.log("many", sid, records)
        with open(path, "a", encoding="utf-8") as handle:
            handle.write('{"type":"user"')
        code, out, err = self.run_cli("search", "find me", "--cwd", "many", "--limit", "1")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("1 session matched (1 session examined).", out)
        self.assertEqual(out.count("- Turn "), 3)
        self.assertTrue(out.endswith("- 12 more turns: 4, 5, 6, 7, 8, …, 11, 12, 13, 14, 15\n"))

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_search_distinguishes_unreadable_cwd_index_from_a_miss(self):
        args = ("search", "Run the test suite", "--tool", "codex", "--cwd", "/work/beta")
        self.assertEqual(self.run_cli(*args)[0], 0)
        index = os.path.join(self.env["CODEX_HOME"], "state_5.sqlite")
        os.chmod(index, 0)
        try:
            code, out, err = self.run_cli(*args)
        finally:
            os.chmod(index, 0o600)
        self.assertEqual(code, 1)
        self.assertIn("No session matched (0 sessions examined; some locations could not be searched).", out)
        self.assertEqual(err, "session-reader: cannot open %s (unable to open database file); falling back to file scan\n" % index)

    @unittest.skipIf(os.name == "nt" or os.geteuid() == 0, "needs enforced directory permissions and symlinks")
    def test_search_with_an_inaccessible_linked_index(self):
        with tempfile.TemporaryDirectory() as root:
            store, target = (os.path.join(root, part) for part in ("codex", "disk"))
            os.mkdir(store)
            os.mkdir(target)
            index = os.path.join(store, "state_5.sqlite")
            real = os.path.join(target, "state.sqlite")
            os.symlink(real, index)
            args = ("search", "置換後の本文", "--tool", "codex", "--cwd", "/work")
            with mock.patch.dict(os.environ, CODEX_HOME=store):
                code, out, err = self.run_cli(*args)
                self.assertEqual((code, err), (3, ""))
                self.assertIn("No session matched (0 sessions examined).", out)
                with contextlib.closing(sqlite3.connect(real)) as db, db:
                    db.execute("create table threads (id text, rollout_path text, cwd text)")
                    db.execute("insert into threads values (?,?,?)", (CODEX_MOVED, self.moved_path, "/work"))
                code, _, err = self.run_cli(*args)
                self.assertEqual((code, err), (0, ""))
                os.chmod(target, 0)
                try:
                    code, out, err = self.run_cli(*args)
                finally:
                    os.chmod(target, 0o700)
                self.assertEqual(code, 1)
                self.assertIn("No session matched (0 sessions examined; some locations could not be searched).", out)
                self.assertIn("cannot open " + index, err)

    def test_failed_index_can_hide_a_rollout_even_with_zero_candidates(self):
        for outside in (True, False):
            with self.subTest(outside=outside), tempfile.TemporaryDirectory() as root:
                store = os.path.join(root, "codex")
                os.mkdir(store)
                folder = root if outside else os.path.join(store, "sessions", "2000", "01", "01")
                path = os.path.join(folder, "rollout-2000-01-01T00-00-00-%s.jsonl" % CODEX_ID)
                write_jsonl(path, [{"type": "response_item", "payload": {"type": "message", "role": "user",
                                    "content": [{"type": "input_text", "text": "needle"}]}}])
                os.utime(path, (1000000000, 1000000000))
                args = ["search", "needle", "--tool", "codex"]
                if not outside:
                    args.extend(["--since", "2026-01-01"])
                index = os.path.join(store, "state_5.sqlite")
                with mock.patch.dict(os.environ, CODEX_HOME=store):
                    code, _, err = self.run_cli(*args)
                    self.assertEqual((code, err), (3, ""))
                    with contextlib.closing(sqlite3.connect(index)) as db, db:
                        db.execute("create table threads (id text, rollout_path text, updated_at integer)")
                        db.execute("insert into threads values (?,?,?)", (CODEX_ID, path, 1800000000))
                    code, _, err = self.run_cli(*args)
                    self.assertEqual((code, err), (0, ""))
                    if outside:
                        with open(index, "wb") as handle:
                            handle.write(b"invalid database")
                    else:
                        with contextlib.closing(sqlite3.connect(index)) as db, db:
                            db.execute("alter table threads rename to old_threads")
                    code, out, err = self.run_cli(*args)
                    self.assertEqual(code, 1)
                    self.assertIn("0 sessions examined; some locations could not be searched", out)
                    self.assertIn("falling back to file scan", err)
                    if not outside:
                        code, out, _ = self.run_cli("search", "needle", "--tool", "codex")
                        self.assertEqual(code, 0)
                        self.assertIn("1 session matched (1 session examined; some locations could not be searched)", out)

    def test_indexed_row_with_unknown_cwd_only_affects_a_cwd_filter(self):
        index = os.path.join(self.env["CODEX_HOME"], "state_99.sqlite")
        self.addCleanup(os.remove, index)
        args = ("search", "置換後の本文", "--tool", "codex")
        with contextlib.closing(sqlite3.connect(index)) as db:
            db.execute("create table threads (id text, rollout_path text, cwd text)")
            db.execute("insert into threads values (?,?,?)", (CODEX_MOVED, self.moved_path, "/elsewhere"))
            db.commit()
            code, _, err = self.run_cli(*args, "--cwd", "beta")
            self.assertEqual((code, err), (3, ""))
            for cwd in (None, ""):
                with self.subTest(cwd=cwd):
                    db.execute("update threads set cwd=?", (cwd,))
                    db.commit()
                    code, out, err = self.run_cli(*args, "--cwd", "beta")
                    self.assertEqual((code, err), (1, ""))
                    self.assertIn("0 sessions examined; some locations could not be searched", out)
                    code, _, err = self.run_cli(*args)
                    self.assertEqual((code, err), (0, ""))

    def test_summaries_warning_respects_date_cwd_and_limit(self):
        winner = self.log("winner", "aaaa0000-0000-4000-8000-000000000009",
                          [{"type": "user", "message": {"content": "needle"}}])
        os.utime(winner, (1800000000, 1800000000))
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, SESSION_READER_ANTIGRAVITY_DIR=root):
            path = os.path.join(root, "brain", AGY_ID, ".system_generated", "logs", "transcript_full.jsonl")
            write_jsonl(path, [{"type": "USER_INPUT", "content": "needle"}])
            os.utime(path, (0, 0))
            with contextlib.closing(sqlite3.connect(os.path.join(root, "conversation_summaries.db"))) as db, db:
                db.execute("create table conversation_summaries (conversation_id text)")
            args = ("search", "needle", "--limit", "1")
            code, _, err = self.run_cli(*args, "--tool", "antigravity", "--since", "2026-01-01")
            self.assertEqual((code, err), (3, ""))
            for cwd in ([], ["--cwd", "winner"]):
                code, out, err = self.run_cli(*args, *cwd)
                self.assertEqual((code, err), (0, ""))
                self.assertNotIn("some locations could not be searched", out)
            os.utime(path, (1900000000, 1900000000))
            for cwd in ([], ["--cwd", "winner"]):
                code, out, err = self.run_cli(*args, *cwd)
                self.assertEqual(code, 0)
                self.assertEqual("some locations could not be searched" in out, bool(cwd))
                self.assertEqual(err, "session-reader: Antigravity summaries query failed (no such column: title)\n")

    def test_search_with_an_unusable_index_schema_reports_incomplete_coverage(self):
        index = os.path.join(self.env["CODEX_HOME"], "state_99.sqlite")
        with contextlib.closing(sqlite3.connect(index)) as db, db:
            db.execute("create table threads (id text)")
        self.addCleanup(os.remove, index)
        code, out, err = self.run_cli("search", "Run the test suite", "--tool", "codex", "--cwd", "beta")
        self.assertEqual(code, 1)
        self.assertIn("some locations could not be searched", out)
        self.assertEqual(err, "session-reader: Codex index query failed (threads table has no id/rollout_path); "
                         "falling back to file scan\n")

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_search_cwd_from_an_unreadable_claude_desktop_record(self):
        args = ("search", "Refactor the tokenizer", "--tool", "claude", "--cwd", "/work/moved")
        self.assertEqual(self.run_cli(*args)[0], 0)
        desktop = sr.claude_desktop_records()[0]
        os.chmod(desktop, 0)
        try:
            code, out, _ = self.run_cli(*args)
            self.assertEqual(code, 1)
            self.assertIn("0 sessions examined; some locations could not be searched", out)
            self.assertEqual(self.run_cli("search", "Refactor the tokenizer", "--tool", "claude")[0], 0)
        finally:
            os.chmod(desktop, 0o600)

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_search_reports_only_relevant_blocked_paths_in_string_order(self):
        records = [{"type": "user", "message": {"content": "needle"}}]
        winner = self.log("winner", "aaaa0000-0000-4000-8000-000000000006", records)
        older = self.log("a", "aaaa0000-0000-4000-8000-000000000007", records)
        folder = os.path.dirname(self.log("a-b", "aaaa0000-0000-4000-8000-000000000008", records))
        os.utime(older, (1700000000, 1700000000))
        os.utime(winner, (1800000000, 1800000000))
        args = ("--tool", "claude", "--cwd", "winner", "--limit", "1")
        os.chmod(older, 0)
        self.addCleanup(os.chmod, older, 0o600)
        code, out, err = self.run_cli("search", "needle", *args)
        self.assertEqual((code, err), (0, ""))
        self.assertIn("1 session matched (1 session examined).", out)
        os.chmod(folder, 0)
        self.addCleanup(os.chmod, folder, 0o700)
        warning = "session-reader: cannot read %s; the search may be incomplete\n"
        self.assertEqual(self.run_cli("search", "needle", *args)[2], warning % folder)
        code, out, err = self.run_cli("search", "absent", *args)
        self.assertEqual((code, err), (1, warning % folder + warning % older))
        os.utime(older, (1900000000, 1900000000))
        self.assertEqual(self.run_cli("search", "needle", *args)[2], warning % folder + warning % older)

    @unittest.skipIf(os.name == "nt", "needs a file descriptor limit")
    def test_search_keeps_all_matches_under_a_low_descriptor_limit(self):
        import resource
        with tempfile.TemporaryDirectory(dir=os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects")) as folder:
            for i in range(8):
                path = os.path.join(folder, "aaaa0000-0000-4000-8000-%012d.jsonl" % i)
                write_jsonl(path, [{"cwd": "/work/limited", "type": "user", "message": {"content": "limited needle"}}])
                with open(path, "ab") as handle:
                    handle.write((b'{"type":"ignored","text":"' + b'x' * 400 + b'"}\n') * 2000)
            command = [BIN] if BIN else [sys.executable, SCRIPT]
            args = ["search", "limited needle", "--cwd", "limited", "--tool", "claude", "--limit", "0"]
            done = subprocess.run(command + args, capture_output=True, encoding="utf-8",
                                  preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (6, 6)))
            self.assertEqual((done.returncode, done.stderr), (0, ""))
            self.assertIn("8 sessions matched (8 sessions examined).", done.stdout)
            self.assertEqual(done.stdout.count("- Turn 1, user: limited needle"), 8)

    def test_search_names_source_even_when_other_copy_is_filtered(self):
        sid = "aaaa0000-0000-4000-8000-000000000004"
        records = [{"type": "user", "message": {"content": "copied question"}}]
        a = self.log("copy-a", sid, records)
        b = self.log("copy-b", sid, records)
        os.utime(a, (1_700_000_000, 1_700_000_000))
        os.utime(b, (1_800_000_000, 1_800_000_000))
        for args in [("--cwd", "copy-b"), ("--since", "2026-01-01")]:
            code, out, err = self.run_cli("search", "copied question", "--tool", "claude", *args)
            self.assertEqual((code, err), (0, ""))
            self.assertIn("- source: " + b + "\n", out)
            self.assertNotIn(a, out)

    def test_search_linked_sessions_and_missing_logs(self):
        args = ("--tool", "codex", "--cwd", "linked", "--limit", "0")
        code, out, err = self.run_cli("search", "親の質問", *args)
        self.assertEqual(code, 0)
        self.assertIn("2 sessions matched (4 sessions examined; 1 could not be read).", out)
        self.assertIn(CODEX_LOST, err)
        self.assertEqual(out.count("- Turn 1, user: 親の質問"), 2)
        self.assertLess(out.index(CODEX_CHAIN), out.index(CODEX_PARENT))
        code, out, err = self.run_cli("search", "書き直した質問", *args)
        self.assertIn("- Turn 3, user: 書き直した質問", out)
        code, out, err = self.run_cli("search", "unmatched", *args)
        self.assertEqual(code, 1)
        self.assertIn("No session matched (4 sessions examined; 1 could not be read).", out)

    def test_search_subagents_and_zero_candidates(self):
        args = ("--tool", "codex", "--cwd", "BETA")
        self.assertEqual(self.run_cli("search", "in the subagent", *args)[0], 3)
        self.assertIn(CODEX_SUB_ID, self.run_cli("search", "in the subagent", *args, "--all")[1])
        self.assertEqual(self.run_cli("search", "never", *args, "--since", "2099-01-01"),
                         (3, "# Search: never\n\nNo session matched (0 sessions examined).\n", ""))

    def test_search_antigravity_attached_context_and_role(self):
        code, out, err = self.run_cli("search", "引用された一節", "--cwd", "gamma")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("- Turn 2, user:", out)
        self.assertIn("引用された一節", out)
        self.assertNotIn("- source:", out)
        code, out, err = self.run_cli("search", "回答 4", "--cwd", "gamma")
        self.assertIn("- Turn 4, assistant:", out)

    def test_search_uses_available_history_and_warns_when_the_parent_is_missing(self):
        path = sr.codex_locate(CODEX_BASE_GONE)
        db = os.path.join(self.env["CODEX_HOME"], "state_5.sqlite")
        with contextlib.closing(sqlite3.connect(db)) as con, con:
            con.execute("insert into threads (id, rollout_path, cwd) values (?, ?, ?)",
                        (CODEX_BASE_GONE, path, "/work/missing-start"))
        try:
            for phrase, status in [("前半のない質問", 0), ("unknown", 1)]:
                code, out, err = self.run_cli("search", phrase, "--cwd", "missing-start")
                self.assertEqual(code, status)
                self.assertIn("1 session examined; 1 could not be read", out)
                self.assertIn("earlier history is incomplete", err)
                if status == 0:
                    self.assertIn("- Turn 1, user: 前半のない質問", out)
        finally:
            with contextlib.closing(sqlite3.connect(db)) as con, con:
                con.execute("delete from threads where id=?", (CODEX_BASE_GONE,))

    @unittest.skipIf(os.name == "nt" or (hasattr(os, "geteuid") and os.geteuid() == 0), "needs enforced permissions")
    def test_search_reports_blocked_discovery_separately_from_examined_sessions(self):
        path = self.log("locked", "aaaa0000-0000-4000-8000-000000000005", [
            {"type": "user", "message": {"content": "private question"}}])
        folder = os.path.dirname(path)
        for blocked in (path, folder):
            with self.subTest(blocked=blocked):
                os.chmod(blocked, 0)
                try:
                    code, out, err = self.run_cli("search", "private question", "--tool", "claude", "--cwd", "locked")
                    self.assertEqual(code, 1)
                    self.assertIn("0 sessions examined; some locations could not be searched", out)
                    self.assertIn("cannot read " + blocked, err)
                finally:
                    os.chmod(blocked, 0o700)

    @unittest.skipUnless(can_zst(), "needs zstd")
    def test_search_discards_a_damaged_session_and_warnings_after_limit(self):
        # Four candidates in one batch. The first matches; the last is damaged.
        with contextlib.closing(sqlite3.connect(os.path.join(self.env["CODEX_HOME"], "state_5.sqlite"))) as con:
            path = con.execute("select rollout_path from threads where id=?", (CODEX_ID,)).fetchone()[0] + ".zst"
        size = os.path.getsize(path)
        self.addCleanup(os.truncate, path, size)
        with open(path, "ab") as handle:
            handle.write(b"broken")
        args = ("--tool", "codex", "--cwd", "beta")
        code, out, err = self.run_cli("search", "All tests pass", *args, "--limit", "1")
        self.assertEqual((code, err), (0, ""))
        self.assertIn("1 of 4 sessions examined; stopped at --limit 1", out)
        self.assertIn(CODEX_PAIR_INDEXED, out)
        code, out, err = self.run_cli("search", "All tests pass", *args)
        self.assertEqual(code, 0)
        self.assertIn("3 sessions matched (4 sessions examined; 1 could not be read).", out)
        self.assertNotIn(CODEX_ID, out)
        self.assertIn("cannot decompress " + path, err)


@unittest.skipUnless(BIN, "set SESSION_READER_BIN to compare the binary with the Python script")
class ParityTests(StoreFixture):
    """The binary and the script must print the same bytes and exit the same way."""

    def same(self, *argv):
        expected, actual = run_script(argv), run_binary(argv)
        self.assertEqual(expected, actual, " ".join(argv))
        return expected

    def test_transcripts_at_every_detail_level(self):
        refs = [CLAUDE_ID, CLAUDE_MIX_ID, CODEX_TWIN_A, CODEX_MIX_ID, "codex://threads/" + CODEX_SUB_ID,
                AGY_ID, AGY_MIX_ID, AGY_NO_DB_ID, CLAUDE_LOCAL, "Tokenizer refactor", "55555555",
                CLAUDE_THINK_ID, CODEX_UNINDEXED_ID, "STRASSE plan", CODEX_REPLACED_THREAD, CODEX_PAIR_UNINDEXED,
                CODEX_PARENT, CODEX_CHAIN, CODEX_REBRANCH, CODEX_BASE_GONE, CODEX_BASE_SHORT, CODEX_BASE_LOOP,
                CODEX_MOVED, CODEX_TWO_LOGS, self.chain_path,
                os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID, "subagents", "agent-def.jsonl"),
                os.path.join(self.env["CLAUDE_CONFIG_DIR"], "projects", "-work-alpha", CLAUDE_ID, "subagents", "agent-abc.jsonl")]
        if can_zst():
            refs.append("codex://threads/" + CODEX_ID)
        for ref in refs:
            for detail in ("final", "messages", "dialogue", "tools", "full"):
                code, out, _ = self.same(ref, "--detail", detail, "--stdout")
                self.assertEqual(code, 0, ref)
                self.assertTrue(out.startswith("# "), ref)

    def test_values_of_the_wrong_type(self):
        for tool in KNOWN_RECORDS:
            for detail in ("final", "messages", "dialogue", "tools", "full"):
                self.same(write_wrong_types(self.root, tool), "--tool", tool, "--detail", detail, "--stdout")

    def test_slices(self):
        for extra in (["--turns", "2"], ["--turns", "2-3"], ["--turns", "-2"], ["--turns", "7-"], ["--turns", "99"],
                      ["--turns", "0"], ["--turns", "5-3"], ["--turns", "2-99"],
                      ["--tail", "1"], ["--tail", "50"], ["--turns", "x"]):
            for ref in (AGY_ID, CLAUDE_MIX_ID, CODEX_MIX_ID):
                self.same(ref, "--stdout", *extra)
                self.same(ref, "--index", "--detail", "messages", *extra)

    def test_file_output_and_index(self):
        for ref in (AGY_ID, CLAUDE_MIX_ID):
            written = []
            for run in (run_script, run_binary):
                target = os.path.join(self.root, "parity", run.__name__ + ".md")
                code, out, err = run([ref, "--detail", "tools", "--inline-limit", "300", "--out", target])
                with open(target, encoding="utf-8") as handle:
                    written.append((code, out.replace(target, "<target>"), err, handle.read()))
            self.assertEqual(written[0], written[1], ref)

    def test_search(self):
        for args in [
            ("親の質問", "--limit", "0"), ("Ｑ", "--tool", "claude"), ("回答", "--tool", "antigravity"),
            ("first twin", "--cwd", "beta", "--limit", "1"), ("All tests pass", "--cwd", "beta", "--all"),
            ("absent", "--cwd", "linked"), ("　",),
        ]:
            self.same("search", *args)

    def test_resolve_and_list(self):
        for argv in (
            ["resolve", CLAUDE_ID], ["resolve", CLAUDE_ID, "--json"], ["resolve", "Fix parser", "--json"],
            ["resolve", "Fix parser"], ["resolve", "fix PARSER", "--tool", "codex", "--all"], ["resolve", "nothing"],
            ["resolve", "01a2025a"], ["resolve", "01a2025a", "--json"], ["resolve", "注釈の題名", "--json"],
            ["resolve", "antigravity://conversation/" + AGY_ID], ["resolve", "codex://threads/none"],
            ["resolve", "local_99999999-9999-4999-8999-999999999999"], ["resolve", "  `Tokenizer refactor`  "],
            ["list"], ["list", "--json"], ["list", "--limit", "2"], ["list", "--all", "--json"],
            ["list", "--tool", "codex"], ["list", "--query", "ｐａｒｓｅｒ"], ["list", "--cwd", "ALPHA", "--json"],
            ["list", "--since", "2026-06-01"], ["list", "--since", "nope"], ["list", "--query", "zzz"],
            ["list", "--cwd", "moved"], ["resolve", CODEX_UNINDEXED_ID, "--json"], ["--version"], ["-V"],
            ["resolve", "0bbb0000"], ["resolve", "0bbb0000", "--json"], ["resolve", CODEX_REPLACED_LOG], ["0bbb0000"],
            ["resolve", CODEX_CHAIN, "--json"], ["resolve", CODEX_LOST], ["resolve", CODEX_TWO_LOGS, "--json"],
            ["resolve", self.chain_path, "--json"], ["resolve", "0f100000"], [CODEX_LOST], ["resolve", CODEX_CHAIN_LOG],
            [AGY_ID, "--inline-limit", "10"], [CODEX_TWIN_B, "--inline-limit", "10", "--detail", "tools", "--tail", "1"],
        ):
            self.same(*argv)

    def test_errors(self):
        own = os.path.join(self.env["SESSION_READER_ANTIGRAVITY_DIR"], "brain", AGY_ID, ".system_generated", "logs", "transcript.jsonl")
        shutil.copyfile(own.replace("transcript.jsonl", "transcript_full.jsonl"), own)
        for argv in (["Fix parser"], ["no such session"], [""], ["codex://threads/none"], [os.path.join(self.root, "missing.jsonl")],
                     [AGY_ID, "--out", self.root], [own, "--out", own]):
            code, _, _ = self.same(*argv)
            self.assertNotEqual(code, 0, argv)


if __name__ == "__main__":
    unittest.main()
