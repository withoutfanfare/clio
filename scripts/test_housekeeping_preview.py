"""Isolated scheduler tests. Never connect to the live recovery environment."""
import importlib.util
import io
import json
import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
from datetime import date, datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("scheduler", Path(__file__).with_name("housekeeping-preview.py"))
scheduler = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scheduler)


class PreviewScheduleTest(unittest.TestCase):
    def test_calendar_boundaries_catch_up_once_at_highest_due_cadence(self):
        self.assertEqual(scheduler.due(date(2026, 2, 1), None), "quarterly")
        self.assertIsNone(scheduler.due(date(2026, 2, 8), date(2026, 2, 2)))
        self.assertEqual(scheduler.due(date(2026, 2, 10), date(2026, 2, 8)), "weekly")
        self.assertEqual(scheduler.due(date(2026, 3, 1), date(2026, 2, 28)), "monthly")
        self.assertEqual(scheduler.due(date(2026, 4, 1), date(2026, 3, 31)), "quarterly")
        self.assertEqual(scheduler.due(date(2026, 1, 1), date(2025, 12, 31)), "quarterly")
        with self.assertRaises(ValueError):
            scheduler.due(date(2026, 1, 1), date(2026, 1, 2))

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name)
        self.latest = self.home / "latest.json"
        self.report = {"cadence_date": datetime.now(timezone.utc).date().isoformat(),
                       "cadence": "quarterly", "generated_at": datetime.now(timezone.utc).isoformat(),
                       "scanned": 7, "namespaces": 2, "findings": [], "warnings": []}

    def run_job(self, *args):
        env = {"TMPDIR": str(self.home), "CLIO_SCRATCH_DEVICE": str(self.home.stat().st_dev)}
        with patch.object(scheduler, "REPORTS", self.home), patch.dict(os.environ, env), \
                patch.object(sys, "argv", ["preview", "--scheduled", *args]), \
                patch.object(scheduler, "snapshot") as snapshot, \
                patch.object(subprocess, "run"), patch.object(scheduler, "read_report") as run, patch("os.umask"), \
                patch("sys.stdout", io.StringIO()), patch("sys.stderr", io.StringIO()):
            run.return_value = json.dumps(self.report).encode()
            scheduler.main()
            return snapshot, run

    def test_partial_review_keeps_completed_results_without_overwriting_latest(self):
        args = SimpleNamespace(working_set=False, scheduled=False, historical=True,
                               binary=Path("clio"), review_limit=5, terra=True,
                               review_namespace=["project:example"], approve_review="fixture",
                               resume_review="2", resume_from=self.home / "initial.json")
        prior = dict(pairs=[["first", "label"], ["second", None]], resume_review="2")
        args.resume_from.write_text(json.dumps(prior))
        args.resume_from.chmod(0o600)
        self.latest.write_text("unchanged")
        result = dict(self.report, cadence="historical", resume_review="3:terra")
        with patch.object(scheduler, "REPORTS", self.home), patch.object(scheduler, "snapshot"), \
                patch.dict(os.environ, {"CLIO_SCRATCH_DEVICE": str(self.home.stat().st_dev)}), \
                patch.object(subprocess, "run"), patch.object(scheduler, "read_report") as read:
            read.side_effect = subprocess.CalledProcessError(1, [], output=json.dumps(result).encode())
            with self.assertRaisesRegex(SystemExit, "incomplete"):
                scheduler.run_preview(args, self.home)
            self.assertEqual(read.call_args.args[0][-6:-4], ["--progress-dir", self.home])
            self.assertEqual(read.call_args.args[0][-4:], [
                "--resume-review", "2", "--resume-from", self.home / "resume.json",
            ])
            self.assertEqual((self.home / "resume.json").read_bytes(), args.resume_from.read_bytes())
        self.assertEqual(self.latest.read_text(), "unchanged")
        partial, = self.home.glob("*-partial.json")
        self.assertEqual(json.loads(partial.read_text())["resume_review"], "3:terra")

    def test_replacement_scratch_device_stops_before_inventory_or_decryption(self):
        real_stat = Path.stat

        def stat(path, *args, **kwargs):
            if path.name.startswith("clio-health-"):
                return SimpleNamespace(st_dev=-1)
            return real_stat(path, *args, **kwargs)

        with patch.object(Path, "stat", stat), self.assertRaisesRegex(ValueError, "volume changed"):
            self.run_job()
        self.assertFalse(self.latest.exists())

    def test_abandoned_snapshot_reclaimed_even_when_no_scan_due(self):
        self.run_job()
        workspace = self.home / ".clio-health-scratch/clio-health-abcdefgh"
        workspace.mkdir(mode=0o700)
        (workspace / "snapshot.db").write_bytes(b"private fixture")
        snapshot, _ = self.run_job()
        snapshot.assert_not_called()
        self.assertFalse(workspace.exists())

    def test_late_completion_cannot_skip_new_quarter(self):
        self.report["generated_at"] = "2027-01-01T00:01:00Z"
        self.report["cadence_date"] = "2026-12-31"
        self.latest.write_text(json.dumps(self.report))
        self.assertEqual(scheduler.scheduled_cadence(date(2027, 1, 1), self.latest), "quarterly")

    def test_launch_agent_leaves_linked_log_and_directory_untouched(self):
        plist = Path(__file__).with_name("com.clio.housekeeping.plist")
        command = plistlib.loads(plist.read_bytes())["ProgramArguments"]
        folder = self.home / "Library/Application Support/Clio/Housekeeping"
        folder.mkdir(mode=0o700, parents=True)
        target = self.home / "original"
        target.write_text("preserve")
        log = folder / "last-run.log"
        log.symlink_to(target)
        for linked in (log, folder):
            if linked == folder:
                log.unlink()
                log.write_text("preserve")
                folder.rename(self.home / "elsewhere")
                folder.symlink_to(self.home / "elsewhere")
            proc = subprocess.run(command, env={"HOME": str(self.home)}, capture_output=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertEqual(log.read_text(), "preserve")
        self.assertEqual(target.read_text(), "preserve")

    def test_invalid_prior_report_cannot_suppress_a_scan(self):
        for changes in ({"findings": [None]}, {"scanned": -1}, {"cadence": "unknown"},
                        {"namespaces": "bad"}, {"findings": [{"records": [{}]}]}):
            self.latest.write_text(json.dumps({**self.report, **changes}))
            self.assertEqual(scheduler.scheduled_cadence(date.today(), self.latest), "quarterly")
        self.latest.write_text(json.dumps({"generated_at": self.report["generated_at"], "warnings": []}))
        self.assertEqual(scheduler.scheduled_cadence(date.today(), self.latest), "quarterly")

    def test_changed_device_cannot_receive_inventory(self):
        with patch.dict(os.environ, CLIO_SCRATCH_DEVICE="-1"), patch("subprocess.run") as run:
            with self.assertRaisesRegex(ValueError, "volume changed before inventory"):
                scheduler.preview("monthly", Path("clio"), work=self.home)
            run.assert_not_called()
        self.assertFalse((self.home / "inventory.json").exists())

    def test_invalid_warnings_cannot_be_published_or_block_recovery(self):
        self.report["warnings"] = [None]
        with self.assertRaisesRegex(ValueError, "Invalid report"):
            self.run_job()
        self.assertFalse(self.latest.exists())
        self.latest.write_text(json.dumps(self.report))
        self.report["warnings"] = []
        snapshot, _ = self.run_job()
        snapshot.assert_called_once()
        self.assertEqual(json.loads(self.latest.read_text()), self.report)

    def test_unusable_previous_report_is_only_replaced_on_success(self):
        for previous in (b'{"generated_at":"unknown"}', b'{"generated_at":null}', b'[]', b'{'):
            self.latest.write_bytes(previous)
            with patch.dict(self.report, scanned=0), self.assertRaises(ValueError):
                self.run_job()
            self.assertEqual(previous, self.latest.read_bytes())
            _, run = self.run_job()
            self.assertIn("quarterly", run.call_args.args[0])
            self.assertEqual(json.loads(self.latest.read_bytes()), self.report)

    def test_report_size_and_timeout_stop_running_children(self):
        def run(code, timeout=5):
            return scheduler.read_report([sys.executable, "-c", code], timeout)
        with patch.object(scheduler, "MAX_REPORT", 10):
            self.assertEqual(run("import sys; sys.stderr.write('x'*100000); print('123456789')"), b'123456789\n')
            with self.assertRaisesRegex(ValueError, "too large"):
                run("import time; print('1234567890',flush=True); time.sleep(30)")
            with self.assertRaises(subprocess.TimeoutExpired):
                run("import time; time.sleep(30)", 0.1)
            with self.assertRaises(subprocess.CalledProcessError):
                run("raise SystemExit(1)")

    def test_launch_agent_replaces_previous_success_log_even_without_environment(self):
        plist = Path(__file__).with_name("com.clio.housekeeping.plist")
        command = plistlib.loads(plist.read_bytes())["ProgramArguments"]
        log = self.home / "Library/Application Support/Clio/Housekeeping/last-run.log"
        log.parent.mkdir(mode=0o700, parents=True)
        log.write_text("success")
        proc = subprocess.run(command, env={"HOME": str(self.home)}, capture_output=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("recovery.env", log.read_text())
        self.assertNotIn("success", log.read_text())

    def run_working_set(self):
        env = {"TMPDIR": str(self.home), "CLIO_SCRATCH_DEVICE": str(self.home.stat().st_dev)}
        with patch.object(scheduler, "REPORTS", self.home), patch.dict(os.environ, env), \
                patch.object(sys, "argv", ["preview", "--working-set"]), \
                patch.object(scheduler, "snapshot"), patch("os.umask"), \
                patch.object(scheduler, "read_report") as run, patch("sys.stdout", io.StringIO()):
            run.return_value = json.dumps(dict(preview_only=True, cap=50, projects=[],
                                               generated_at=self.report["generated_at"],
                                               excluded_non_project=0)).encode()
            scheduler.main()
            return run

    def test_working_set_preview_is_local_and_never_advances_schedule(self):
        self.latest.write_text("unchanged")
        run = self.run_working_set()
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0][-2:], ["housekeeping", "working-set"])
        self.assertNotIn("--review-limit", run.call_args.args[0])
        self.assertEqual(run.call_args.kwargs["limit"], scheduler.MAX_WORKING_SET)
        self.assertEqual(self.latest.read_text(), "unchanged")
        source, = self.home.glob("working-set-*.json")
        self.assertTrue(source.with_suffix(".html").is_file())
        self.assertEqual(source.stat().st_mode & 0o777, 0o600)
        with self.assertRaises(ValueError):
            scheduler.preview("working-set", Path("clio"), review_limit=1)

    def test_timestamp_collision_preserves_the_existing_pair(self):
        self.run_working_set()
        source, = self.home.glob("working-set-*.json")
        source.write_bytes(b"existing")
        page = source.with_suffix(".html")
        page.write_bytes(b"existing page")
        with patch.object(scheduler, "datetime", wraps=datetime) as clock:
            clock.now.return_value = datetime.strptime(source.stem, "working-set-%Y%m%dT%H%M%S%fZ")
            with self.assertRaises(FileExistsError):
                self.run_working_set()
        self.assertEqual(source.read_bytes(), b"existing")
        self.assertEqual(page.read_bytes(), b"existing page")

    def test_one_failed_link_leaves_no_orphaned_output(self):
        original = os.link
        for suffix in (".json", ".html"):
            def fail(source, output):
                if output.suffix == suffix:
                    raise OSError("Storage full")
                original(source, output)
            with patch.object(os, "link", fail), self.assertRaises(OSError):
                self.run_working_set()
            self.assertEqual(list(self.home.glob("working-set-*")), [])

    def test_resume_file_must_be_private_regular_and_match_the_cursor(self):
        path = self.home / "private.json"
        path.write_text(json.dumps(dict(self.report, cadence="historical", resume_review="2")))
        link = self.home / "link"
        link.symlink_to(path)
        pipe = self.home / "pipe"
        os.mkfifo(pipe)
        with patch.object(scheduler, "snapshot") as snapshot:
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                scheduler.stage_resume(path, "2", self.home)
            path.chmod(0o600)
            for source, cursor in ((link, "2"), (pipe, "2"), (path, "1")):
                with self.assertRaises((ValueError, OSError)):
                    scheduler.preview("historical", Path("clio"), 1, False, ["scope"],
                                      "approved", cursor, source, work=self.home)
            snapshot.assert_not_called()

    def test_rejected_working_set_publishes_nothing(self):
        env = {"TMPDIR": str(self.home), "CLIO_SCRATCH_DEVICE": str(self.home.stat().st_dev)}
        with patch.object(scheduler, "REPORTS", self.home), patch.dict(os.environ, env), \
                patch.object(sys, "argv", ["preview", "--working-set"]), \
                patch.object(scheduler, "snapshot"), patch("os.umask"), \
                patch.object(scheduler, "read_report") as run, \
                patch("sys.stdout", io.StringIO()), patch("sys.stderr", io.StringIO()):
            # The real renderer rejects this: excluded_non_project is missing.
            run.return_value = b'{"preview_only":true,"cap":50,"projects":[]}'
            with self.assertRaises(subprocess.CalledProcessError):
                scheduler.main()
        self.assertEqual(list(self.home.glob("working-set-*")), [])

    def test_empty_resume_value_cannot_start_a_fresh_paid_review(self):
        base = ["preview", "--historical", "--review-limit", "1",
                "--review-namespace", "project:a", "--approve-review", "abc"]
        for options in (["--resume-review", " ", "--resume-from", "prior.json"],
                        ["--resume-review", "2", "--resume-from", " "],
                        ["--resume-review", "2"], ["--resume-from", "prior.json"]):
            with patch.object(sys, "argv", base + options), patch.object(scheduler, "snapshot") as take, \
                    patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit) as error:
                scheduler.main()
            self.assertEqual(error.exception.code, 2)
            take.assert_not_called()

    def test_a_pipe_in_place_of_the_last_report_does_not_block(self):
        os.mkfifo(self.latest)
        self.assertEqual(scheduler.scheduled_cadence(date(2026, 2, 1), self.latest), "quarterly")

    def test_scheduled_runs_cannot_use_paid_review(self):
        for flags in (["--approve-review", "abc"], ["--review-limit", "1"], ["--terra"], ["--review-limit", "1", "--terra"]):
            with self.subTest(flags=flags), self.assertRaises(SystemExit) as error:
                self.run_job(*flags)
            self.assertEqual(error.exception.code, 2)
        self.assertFalse(self.latest.exists())

    def test_scheduled_run_publishes_privately_then_skips_repeat(self):
        snapshot, run = self.run_job()
        snapshot.assert_called_once()
        command = run.call_args.args[0]
        self.assertIn("preview", command)
        self.assertNotIn("--review-limit", command)
        self.assertNotIn("--terra", command)
        self.assertEqual(self.latest.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(self.latest.read_bytes()), self.report)
        snapshot, run = self.run_job()
        snapshot.assert_not_called()
        run.assert_not_called()

    def test_partial_inventory_is_retried_without_waiting_a_month(self):
        self.latest.write_text(json.dumps({**self.report, "warnings": ["Inventory incomplete."]}))
        self.report["cadence"] = "monthly"
        _, run = self.run_job()
        self.assertIn("--inventory", run.call_args.args[0])
        self.assertEqual(json.loads(self.latest.read_bytes()), self.report)

    def test_invalid_cli_output_preserves_the_previous_report_and_cleans_scratch(self):
        prior = json.dumps({**self.report, "cadence_date": "2020-01-01", "generated_at": "2020-01-01T00:00:00Z"})
        self.latest.write_text(prior)
        for field in ("findings", "warnings", "generated_at"):
            with self.subTest(field=field), patch.dict(self.report):
                del self.report[field]
                with self.assertRaises(ValueError):
                    self.run_job()
                self.assertEqual(self.latest.read_text(), prior)
                self.assertFalse((self.home / "quarterly.json").exists())
                self.assertFalse(list(self.home.glob(".clio-health-scratch/clio-health-*")))

    def test_failed_publication_keeps_last_good_file(self):
        self.latest.write_bytes(b"previous")
        with patch.object(scheduler, "REPORTS", self.home), patch("os.replace", side_effect=OSError):
            with self.assertRaises(OSError):
                scheduler.publish("latest.json", b"new")
        self.assertEqual(list(self.home.iterdir()), [self.latest])
        self.assertEqual(self.latest.read_bytes(), b"previous")


if __name__ == "__main__":
    unittest.main()
