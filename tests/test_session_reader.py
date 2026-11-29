"""Tests against synthetic stores shaped like the real ones.

Run from the repository root:  python3 -m unittest discover -s tests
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


def write_jsonl(path, records):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as handle:
        for record in records:
            handle.write(json.dumps(record, ensure_ascii=False) + "\n")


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
             "content": "<USER_REQUEST>\n計画を立てて\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nlocal time\n</ADDITIONAL_METADATA>"},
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
                          "created_at": "2026-01-02T04:00:00Z", "content": "<USER_REQUEST>\n質問 %d\n</USER_REQUEST>" % number})
            steps.append({"step_index": 4 + 2 * number, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
                          "created_at": "2026-01-02T04:00:01Z", "content": "回答 %d\n" % number + "本文の行\n" * 20})
        transcript(AGY_ID, steps)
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
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = sr.main(list(argv))
        return code, out.getvalue(), err.getvalue()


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


if __name__ == "__main__":
    unittest.main()
