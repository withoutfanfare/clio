"""Exercise the Mac hook adapter with fake CLIs, an empty home and no network."""
import fcntl
import json
import os
from datetime import datetime, timezone
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ADAPTER = Path(__file__).with_name("clio_subscription.py").resolve()
CHECKPOINT = ["checkpoint", "-", "--source", "codex-session", "--session-id", "example",
              "--cursor", "27", "--json", "--branch", "feature/example", "--ticket", "D-3"]
FAKE = r'''
import json, os, sys
from pathlib import Path
home = Path.home()
config = json.loads((home / "scenario.json").read_text())
command = Path(sys.argv[0]).name
args = sys.argv[1:]
data = sys.stdin.read()
with (home / "calls").open("a") as log:
    print(json.dumps(dict(command=command, args=args, data=data, cwd=os.getcwd(),
                          env=sorted(os.environ))), file=log)
print("private diagnostic" if command == "clio" else "", end="", file=sys.stderr)
if command == "clio":
    if "--prepare" in args:
        if config.get("preflight_fail"):
            sys.exit(1)
        if config.get("replayed"):
            print(json.dumps({"completed":{"checkpoint_id":"original","replayed":True}}))
        else:
            print(json.dumps({"namespace":config.get("namespace", "project:test"),
                              "prompt":"clio instructions\n" + data}))
    elif "--prepared" in args:
        if config.get("commit_fail"):
            sys.exit(config["commit_fail"])
        print(json.dumps({"checkpoint_id":"new"}))
    else:
        print("passed through")
elif "auth" in args or "login" in args:
    if command == "claude":
        assert os.environ["USER"]
        print(json.dumps(config.get("auth", dict(loggedIn=True, apiProvider="firstParty",
                                                  authMethod="claude.ai", subscriptionType="max"))))
    else:
        print(config.get("auth", "Logged in using ChatGPT"), file=sys.stderr)
    sys.exit(config.get("auth_rc", 0))
else:
    print("private diagnostic " + data, file=sys.stderr)
    if config.get("model_fail"):
        sys.exit(1)
    response = config.get("response", '{"memories":[{"kind":"fact","content":"test fact"}]}')
    if command == "claude":
        print(json.dumps({"is_error":config.get("error",False), "result":response}))
    else:
        print(response)
'''


class SubscriptionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.project = self.home / "private project"
        self.project.mkdir()
        self.state = self.home / "Library/Application Support/clio/subscription"
        self.env = dict(HOME=str(self.home), CLIO_CAPTURE_PROVIDER="claude",
                        OPENAI_API_KEY="private", ANTHROPIC_API_KEY="private",
                        OPENAI_BASE_URL="private", CODEX_HOME="private", CLIO_BIN=str(ADAPTER))
        for relative in (".local/bin/claude", ".local/bin/codex", ".cargo/bin/clio"):
            path = self.home / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"#!{sys.executable} -I\n" + FAKE)
            path.chmod(0o700)

    def invoke(self, args=CHECKPOINT, digest="private digest", **scenario):
        (self.home / "scenario.json").write_text(json.dumps(scenario))
        result = subprocess.run([ADAPTER, *args], input=digest, env=self.env,
                                text=True, cwd=self.project, capture_output=True, timeout=10)
        if "checkpoint" in args or args == ["--check-subscription"]:
            for marker in ("private digest", "private diagnostic", "private failure", "private project"):
                self.assertNotIn(marker, result.stderr + result.stdout)
        return result

    def calls(self, command=None):
        path = self.home / "calls"
        records = [json.loads(row) for row in path.read_text().splitlines()] if path.exists() else []
        return [r for r in records if not command or r["command"] == command]

    def assert_paused(self, result):
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("checkpoint invocation failed", result.stderr)
        self.assertEqual(result.stdout, "")

    def assert_isolated(self, records):
        for r in records:
            self.assertNotIn("private", json.dumps(r["args"]))
            self.assertTrue(self.home not in Path(r["cwd"]).parents)
            self.assertFalse(Path(r["cwd"]).exists())
            self.assertTrue(set(self.env).isdisjoint(set(r["env"]) - {"HOME"}))
        self.assertEqual(records[0]["data"], "")

    def test_claude_preserves_hook_identity_and_uses_stdin_only(self):
        args = CHECKPOINT + ["--recover-stale", "--namespace", "project:test"]
        result = self.invoke(args)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {"checkpoint_id":"new"})
        plan, auth, model, write = self.calls()
        self.assertEqual(plan["args"], [*args, "--prepare"])
        self.assertEqual(write["args"], [*args, "--prepared"])
        self.assertEqual(plan["data"], "private digest")
        for r in (plan, write):
            self.assertNotIn("OPENAI_API_KEY", r["env"])
            self.assertNotIn("ANTHROPIC_API_KEY", r["env"])
        self.assertEqual(plan["cwd"], str(self.project))
        self.assertEqual(write["cwd"], str(self.project))
        self.assertEqual(json.loads(write["data"]), [{"kind":"fact", "content":"test fact"}])
        self.assert_isolated([auth, model])
        self.assertEqual(model["data"], "clio instructions\nprivate digest")
        for flag in ("--safe-mode", "--restricted", "--strict-mcp-config", "--no-session-persistence",
                     "--disable-slash-commands", "--max-turns", "haiku"):
            self.assertIn(flag, model["args"])
        self.assertEqual(model["args"][model["args"].index("--tools")+1], "")
        self.assertFalse(list(self.state.glob("*.pending")))

    def test_codex_pins_detected_project_and_commits_an_intentionally_empty_result(self):
        self.env["CLIO_CAPTURE_PROVIDER"] = "codex"
        result = self.invoke(response="[]")
        self.assertEqual(result.returncode, 0, result.stderr)
        plan, auth, model, write = self.calls()
        self.assertEqual(auth["args"], ["login", "status"])
        self.assert_isolated([auth, model])
        self.assertEqual(model["args"][0], "exec")
        for flag in ("gpt-6-luna", "--ignore-user-config", "--ephemeral", "read-only",
                     'model_reasoning_effort="low"', 'forced_login_method="chatgpt"',
                     "mcp_servers={}", 'web_search="disabled"', "project_doc_max_bytes=0"):
            self.assertIn(flag, model["args"])
        disabled = {b for a, b in zip(model["args"], model["args"][1:]) if a == "--disable"}
        self.assertTrue({"hooks", "plugins", "shell_tool", "apps", "multi_agent"} <= disabled)
        self.assertEqual(write["data"], "[]")
        self.assertEqual(write["args"][-3:], ["--namespace", "project:test", "--prepared"])

    def test_credentials_must_indicate_subscription_with_successful_exit(self):
        for provider, auth in (("claude", {"loggedIn":True, "authMethod":"apiKey"}),
                               ("claude", {"loggedIn":True, "authMethod":"claude.ai", "apiProvider":"firstParty"}),
                               ("codex", "API key configured - private"), ("codex", "Not logged in")):
            self.env["CLIO_CAPTURE_PROVIDER"] = provider
            self.assert_paused(self.invoke(auth=auth))
        self.assert_paused(self.invoke(auth_rc=1))
        self.assertTrue(all("--prepare" in r["args"] for r in self.calls("clio")))
        self.assertFalse((self.state / "budget.json").exists())

    def test_replay_needs_no_provider_or_allowance(self):
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "0"
        result = self.invoke(replayed=True)
        self.assertTrue(json.loads(result.stdout)["replayed"])
        self.assertEqual(len(self.calls()), 1)

    def test_no_paid_fallback_on_missing_provider_scope_or_preflight_failure(self):
        self.env["CLIO_CAPTURE_PROVIDER"] = "api"
        self.assert_paused(self.invoke())
        self.env["CLIO_CAPTURE_PROVIDER"] = "claude"
        self.assert_paused(self.invoke(["checkpoint", "text"]))
        self.assert_paused(self.invoke([*CHECKPOINT, "--model", "other"]))
        self.assertFalse(self.calls())
        self.assert_paused(self.invoke(namespace="global"))
        self.assert_paused(self.invoke(preflight_fail=True))
        self.assertEqual(len(self.calls("clio")), 2)
        self.assertFalse(self.calls("claude"))

    def test_session_report_uses_original_queue_time_and_preserves_explicit_observations(self):
        self.env["CLIO_SESSION_REPORTED_AT"] = "2026-01-02T03:04:05Z"
        response = [{"evidence": e, "observed_at": "2026-01-01T01:02:03Z"} for e in ("session", "observation")]
        self.assertEqual(self.invoke(response=json.dumps(response)).returncode, 0)
        stored = json.loads(self.calls()[-1]["data"])
        self.assertEqual(stored[0]["observed_at"], self.env["CLIO_SESSION_REPORTED_AT"])
        self.assertEqual(stored[1], response[1])
        self.assertNotIn("CLIO_SESSION_REPORTED_AT", self.calls()[-2]["env"])

    def test_legacy_pending_gets_original_session_time_once_and_keeps_explicit_readings(self):
        original = "2026-01-02T03:04:05Z"
        items = [{"evidence": e, "observed_at": "2026-01-03T10:00:00Z"} for e in ("session", "observation")]
        self.assert_paused(self.invoke(response=json.dumps(items), commit_fail="private failure"))
        pending, = self.state.glob("*.pending")
        pending.write_text(json.dumps({"namespace": "project:test", "items": items}))
        self.env["CLIO_SESSION_REPORTED_AT"] = original
        self.assert_paused(self.invoke(commit_fail="private failure"))
        stored = json.loads(self.calls()[-1]["data"])
        self.assertEqual(stored[0]["observed_at"], original)
        self.assertEqual(stored[1], items[1])
        self.env["CLIO_SESSION_REPORTED_AT"] = "2026-02-22T12:00:00Z"
        self.assertEqual(self.invoke().returncode, 0)
        self.assertEqual(json.loads(self.calls()[-1]["data"]), stored)
        self.assertEqual(len(self.calls("claude")), 2)

    def test_retry_can_fill_a_missing_queue_time_without_replacing_a_saved_one(self):
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "1"
        items = [{"evidence": "session", "observed_at": "2026-01-04T10:00:00Z"},
                 {"evidence": "observation", "observed_at": "2026-01-01T10:00:00Z"}]
        self.assert_paused(self.invoke(response=json.dumps(items), commit_fail="private failure"))
        pending, = self.state.glob("*.pending")
        self.assertIsNone(json.loads(pending.read_text())["items"][0]["observed_at"])
        self.env["CLIO_SESSION_REPORTED_AT"] = "2026-01-02T03:04:05Z"
        self.assert_paused(self.invoke(commit_fail="private failure"))
        expected = json.loads(pending.read_text())["items"]
        self.assertEqual(expected[0]["observed_at"], self.env["CLIO_SESSION_REPORTED_AT"])
        self.assertEqual(expected[1], items[1])
        self.env["CLIO_SESSION_REPORTED_AT"] = "2026-01-05T12:00:00Z"
        self.assertEqual(self.invoke().returncode, 0)
        self.assertEqual(json.loads(self.calls()[-1]["data"]), expected)
        self.assertEqual(len(self.calls("claude")), 2)

    def test_non_regular_or_oversized_limit_pauses_before_contacting_a_provider(self):
        self.state.mkdir(mode=0o700, parents=True)
        config = self.state / "daily-limit"
        os.mkfifo(config)
        try:
            self.assert_paused(self.invoke())
        finally:
            config.unlink()
        config.write_text(" " * 2048 + "30")
        self.assert_paused(self.invoke())
        self.assertFalse(self.calls("claude"))

    def test_model_failure_uses_shared_budget_and_login_check_never_runs_a_model(self):
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "1"
        self.assert_paused(self.invoke(model_fail=True))
        self.env["CLIO_CAPTURE_PROVIDER"] = "codex"
        blocked = self.invoke()
        self.assert_paused(blocked)
        self.assertIn("Retry-After: 3600", blocked.stderr)
        check = self.invoke(["--check-subscription"])
        self.assertEqual(json.loads(check.stdout)["attempts"], 1)
        self.assertEqual(len(self.calls("codex")), 1)
        self.assertEqual(len(self.calls("claude")), 2)
        self.assertEqual(len(self.calls("clio")), 2)

    def test_unconfirmed_extraction_is_private_and_reused_even_at_the_limit(self):
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "1"
        self.assert_paused(self.invoke(commit_fail="private failure"))
        pending, = self.state.glob("*.pending")
        self.assertEqual(pending.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o700)
        self.assertNotIn("private digest", pending.read_text())
        self.assert_paused(self.invoke(namespace="project:other"))
        self.assert_paused(self.invoke(digest="different digest"))
        result = self.invoke([*CHECKPOINT, "--recover-stale"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(pending.exists())
        self.assertEqual(len(self.calls("claude")), 2)
        self.assertEqual(self.calls("clio")[1]["data"], self.calls("clio")[-1]["data"])

    def test_lost_commit_receipt_is_replayed_and_cached_result_removed(self):
        self.assert_paused(self.invoke(commit_fail="private failure"))
        self.assertTrue(list(self.state.glob("*.pending")))
        replay = self.invoke(replayed=True)
        self.assertTrue(json.loads(replay.stdout)["replayed"])
        self.assertFalse(list(self.state.glob("*.pending")))
        self.assertEqual(len(self.calls("claude")), 2)

    def test_oversized_inputs_never_reach_the_model(self):
        self.assertNotEqual(self.invoke(digest="x" * 131073).returncode, 0)
        self.assertFalse(self.calls())
        self.assertNotEqual(self.invoke(digest="x" * 48001).returncode, 0)
        self.assertFalse(self.calls("claude"))

    def test_malformed_output_is_never_treated_as_an_empty_extraction(self):
        for response in ("", "{}", "not JSON", '{"memories":null}', "[false]"):
            result = self.invoke(response=response)
            self.assertNotEqual(result.returncode, 0)
            reason = "valid JSON" if response in ("", "not JSON") else "a list of memories"
            self.assertIn(reason, result.stderr)
        self.assert_paused(self.invoke(error=True))
        self.assertTrue(all("--prepare" in r["args"] for r in self.calls("clio")))
        self.assertFalse(list(self.state.glob("*.pending")))

    def test_invalid_item_rejected_by_core_can_be_extracted_again(self):
        result = self.invoke(commit_fail="Validation error: private")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Clio refused the extracted memories", result.stderr)
        self.assertNotIn("private", result.stderr)
        self.assertFalse(list(self.state.glob("*.pending")))
        self.assertEqual(self.invoke().returncode, 0)
        self.assertEqual(len(self.calls("claude")), 4)

    def test_machine_limit_keeps_usage_across_changes_and_providers(self):
        def status():
            return json.loads(self.invoke(["--check-subscription"]).stdout)

        self.assertEqual(status()["limit"], 12)
        config = self.state / "daily-limit"
        config.write_text("110\n")
        record = self.state / "budget.json"
        record.write_text(json.dumps({"day": datetime.now(timezone.utc).date().isoformat(),
                                      "attempts": 109}))
        self.assertEqual(self.invoke().returncode, 0)
        self.env["CLIO_CAPTURE_PROVIDER"] = "codex"
        self.assert_paused(self.invoke())
        self.assertEqual(status()["attempts"], 110)
        config.write_text("30\n")
        self.assertEqual(status()["limit"], 30)
        self.assert_paused(self.invoke())
        self.assertEqual(status()["attempts"], 110)
        config.write_text("120\n")
        self.assertEqual(self.invoke().returncode, 0)
        self.assertEqual(status()["attempts"], 111)

    def test_local_limit_and_environment_use_the_lower_ceiling(self):
        self.state.mkdir(parents=True, mode=0o700)
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = " 110 "
        check = ["--check-subscription"]
        self.assertEqual(json.loads(self.invoke(check).stdout)["limit"], 110)
        (self.state / "daily-limit").write_text("30\n")
        self.assertEqual(json.loads(self.invoke(check).stdout)["limit"], 30)
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "0"
        self.assert_paused(self.invoke())
        self.assertEqual(json.loads(self.invoke(check).stdout)["limit"], 0)
        self.assertFalse((self.state / "budget.json").exists())

    def test_invalid_machine_limits_block_before_calling_a_provider(self):
        self.state.mkdir(parents=True, mode=0o700)
        config = self.state / "daily-limit"
        for value in ("", "-1", "121", "1_0", "20.5", "unlimited"):
            config.write_text(value)
            self.assert_paused(self.invoke())
        self.assertFalse(self.calls("claude"))

    def test_corrupt_budget_concurrency_or_excessive_limit_block_model(self):
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "121"
        self.assert_paused(self.invoke())
        self.env["CLIO_CAPTURE_DAILY_LIMIT"] = "1"
        (self.state / "budget.json").write_text("{")
        self.assert_paused(self.invoke())
        (self.state / "budget.json").unlink()
        with (self.state / "capture.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assert_paused(self.invoke())
        self.assertFalse(self.calls("claude"))

    def test_timeout_stops_a_hung_child_and_requests_a_pause(self):
        adapter = runpy.run_path(str(ADAPTER))
        with self.assertRaisesRegex(adapter["Pause"], "timed out"):
            adapter["run"]([sys.executable, "-I", "-c", "import time; time.sleep(5)"], timeout=0.05)

    def test_login_crossing_midnight_charges_the_new_day(self):
        self.state.mkdir(parents=True, mode=0o700)
        extract = runpy.run_path(str(ADAPTER))["extract"]
        days = iter([("2026-12-20", 1, 0), ("2026-12-21", 1, 0)])
        with patch.dict(extract.__globals__, {
            "budget": lambda root: next(days),
            "verify_login": lambda *args: None,
            "run": lambda *a, **kw: (0, b"[]", b""),
        }):
            self.assertEqual(extract(self.state, "codex", "test"), [])
        self.assertEqual(json.loads((self.state / "budget.json").read_text()),
                         {"day": "2026-12-21", "attempts": 1})

    def test_budget_refreshes_on_a_new_utc_day_and_rejects_invalid_dates(self):
        self.state.mkdir(parents=True, mode=0o700)
        budget = self.state / "budget.json"
        budget.write_text('{"attempts":12,"day":"broken"}')
        self.assert_paused(self.invoke())
        budget.write_text('{"attempts":12,"day":"2001-01-01"}')
        self.assertEqual(self.invoke().returncode, 0)
        self.assertEqual(json.loads(budget.read_text())["attempts"], 1)

    def test_skip_only_unattended_consolidation_and_pass_other_commands_through(self):
        self.env.pop("CLIO_CAPTURE_PROVIDER")
        skipped = self.invoke(["consolidate", "--if-due"])
        self.assertEqual(skipped.returncode, 0)
        self.assertIn("skipped", skipped.stderr)
        self.assertFalse(self.calls())
        self.assertEqual(self.invoke(["--json", "stats"]).stdout.strip(), "passed through")
        self.assertEqual(self.invoke(["consolidate"]).stdout.strip(), "passed through")
        self.assertEqual(len(self.calls("clio")), 2)
        self.assertFalse(self.state.exists())


if __name__ == "__main__":
    unittest.main()
