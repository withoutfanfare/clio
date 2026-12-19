"""Isolated scheduler tests. Never connect to the live recovery environment."""
import importlib.util
import io
import json
import os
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
        self.report = {"cadence": "quarterly", "generated_at": datetime.now(timezone.utc).isoformat(),
                       "scanned": 7, "namespaces": 2, "findings": [], "warnings": []}

    def run_job(self, *args):
        env = {"TMPDIR": str(self.home), "CLIO_SCRATCH_DEVICE": str(self.home.stat().st_dev)}
        with patch.object(scheduler, "REPORTS", self.home), patch.dict(os.environ, env), \
                patch.object(sys, "argv", ["preview", "--scheduled", *args]), \
                patch.object(scheduler, "snapshot") as snapshot, \
                patch.object(subprocess, "run") as run, patch("os.umask"), \
                patch("sys.stdout", io.StringIO()), patch("sys.stderr", io.StringIO()):
            run.return_value.stdout = json.dumps(self.report).encode()
            scheduler.main()
            return snapshot, run

    def test_replacement_scratch_device_stops_before_inventory_or_decryption(self):
        real_stat = Path.stat

        def stat(path, *args, **kwargs):
            if path.name.startswith("clio-health-"):
                return SimpleNamespace(st_dev=-1)
            return real_stat(path, *args, **kwargs)

        with patch.object(Path, "stat", stat), self.assertRaisesRegex(ValueError, "volume changed"):
            self.run_job()
        self.assertFalse(self.latest.exists())

    def test_scheduled_runs_cannot_use_paid_review(self):
        for flags in (["--review-limit", "1"], ["--terra"], ["--review-limit", "1", "--terra"]):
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
        prior = json.dumps({**self.report, "generated_at": "2020-01-01T00:00:00Z"})
        self.latest.write_text(prior)
        for field in ("findings", "warnings", "generated_at"):
            with self.subTest(field=field), patch.dict(self.report):
                del self.report[field]
                with self.assertRaises(ValueError):
                    self.run_job()
                self.assertEqual(self.latest.read_text(), prior)
                self.assertFalse((self.home / "quarterly.json").exists())
                self.assertFalse(list(self.home.glob("clio-health-*")))

    def test_failed_publication_keeps_last_good_file(self):
        self.latest.write_bytes(b"previous")
        with patch.object(scheduler, "REPORTS", self.home), patch("os.replace", side_effect=OSError):
            with self.assertRaises(OSError):
                scheduler.publish("latest.json", b"new")
        self.assertEqual(list(self.home.iterdir()), [self.latest])
        self.assertEqual(self.latest.read_bytes(), b"previous")


if __name__ == "__main__":
    unittest.main()
