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
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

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

BIN = os.environ.get("SESSION_READER_BIN")
if BIN:
    BIN = os.path.abspath(BIN)


def run_python(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = sr.main(list(argv))
    return code, out.getvalue(), err.getvalue()


def run_binary(argv):
    done = subprocess.run([BIN] + list(argv), capture_output=True, encoding="utf-8")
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


def can_zst():
    try:
        from compression import zstd  # noqa: F401

        return True
    except ImportError:
        return shutil.which("zstd") is not None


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
        cls.saved = {key: os.environ.get(key) for key in cls.env}
        os.environ.update(cls.env)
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
            json.dump({"sessionId": CLAUDE_LOCAL, "cliSessionId": CLAUDE_ID, "title": "デスクトップ側の名前", "cwd": "/work/alpha"}, handle)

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
            (CODEX_SUB_ID, sub_rollout, "Fix parser helper", "x", "x", "/work/beta", 1767400001, 0,
             '{"subagent":{"other":"guardian"}}'),
        ]
        con.executemany("insert into threads values (?,?,?,?,?,?,?,?,?)", rows)
        con.commit()
        con.close()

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
        con.commit()
        con.close()

        transcript(AGY_NO_DB_ID, steps[:1])
        os.makedirs(os.path.join(root, "annotations"))
        escaped = "".join("\\%03o" % byte for byte in "注釈の題名".encode("utf-8"))
        with open(os.path.join(root, "annotations", AGY_NO_DB_ID + ".pbtxt"), "w", encoding="utf-8") as handle:
            handle.write('title:"%s"  last_user_view_time:{seconds:1}' % escaped)

    def run_cli(self, *argv):
        return run_binary(argv) if BIN else run_python(argv)


class ClaudeTests(StoreFixture):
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


class ListTests(StoreFixture):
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


@unittest.skipUnless(BIN, "set SESSION_READER_BIN to compare the binary with the Python script")
class ParityTests(StoreFixture):
    """The binary and the script must print the same bytes and exit the same way."""

    def same(self, *argv):
        expected, actual = run_python(argv), run_binary(argv)
        self.assertEqual(expected, actual, " ".join(argv))
        return expected

    def test_transcripts_at_every_detail_level(self):
        refs = [CLAUDE_ID, CLAUDE_MIX_ID, CODEX_TWIN_A, CODEX_MIX_ID, "codex://threads/" + CODEX_SUB_ID,
                AGY_ID, AGY_MIX_ID, AGY_NO_DB_ID, CLAUDE_LOCAL, "Tokenizer refactor", "55555555"]
        if can_zst():
            refs.append("codex://threads/" + CODEX_ID)
        for ref in refs:
            for detail in ("dialogue", "tools", "full"):
                code, out, _ = self.same(ref, "--detail", detail, "--stdout")
                self.assertEqual(code, 0, ref)
                self.assertTrue(out.startswith("# "), ref)

    def test_slices(self):
        for extra in (["--turns", "2"], ["--turns", "2-3"], ["--turns", "-2"], ["--turns", "7-"], ["--turns", "99"],
                      ["--tail", "1"], ["--tail", "50"], ["--turns", "x"]):
            for ref in (AGY_ID, CLAUDE_MIX_ID, CODEX_MIX_ID):
                self.same(ref, "--stdout", *extra)

    def test_file_output_and_index(self):
        for ref in (AGY_ID, CLAUDE_MIX_ID):
            written = []
            for run in (run_python, run_binary):
                target = os.path.join(self.root, "parity", run.__name__ + ".md")
                code, out, err = run([ref, "--detail", "tools", "--inline-limit", "300", "--out", target])
                with open(target, encoding="utf-8") as handle:
                    written.append((code, out.replace(target, "<target>"), err, handle.read()))
            self.assertEqual(written[0], written[1], ref)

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
        ):
            self.same(*argv)

    def test_errors(self):
        for argv in (["Fix parser"], ["no such session"], [""], ["codex://threads/none"], [os.path.join(self.root, "missing.jsonl")]):
            code, _, _ = self.same(*argv)
            self.assertNotEqual(code, 0, argv)


if __name__ == "__main__":
    unittest.main()
