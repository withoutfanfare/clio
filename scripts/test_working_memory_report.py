"""Only synthetic project titles and temporary output files are used here."""
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("report", Path(__file__).with_name("working-memory-report.py"))
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class WorkingMemoryReportTest(unittest.TestCase):
    def setUp(self):
        self.hostile = '</script><img src=x onerror="alert(1)"> & \u2028'
        self.project = dict(
            namespace="project:demo", working=1, long_term=1, protected=1,
            groups=[dict(topic=self.hostile, members=["item-2"], content="private body")],
            items=[
                dict(id=f"item-{i}", kind="note", tier=tier, rank=rank, title=self.hostile,
                     updated_at="2026-10-01T00:00:00Z", importance=3, reason="Example",
                     content="private body", metadata={"api_key": "private token"})
                for i, (tier, rank) in enumerate([("working", 1), ("long_term", 2), ("protected", None)], 1)
            ],
        )
        self.data = dict(preview_only=True, generated_at="2026-12-19T12:00:00Z", cap=1,
                         projects=[self.project], excluded_non_project=100, notes="private notes")

    def test_escaped_data_cannot_terminate_the_element_and_only_review_fields_are_included(self):
        html = report.page(self.data)
        self.assertNotIn("<img", html)
        self.assertNotIn("private body", html)
        self.assertNotIn("private token", html)
        self.assertNotIn("private notes", html)
        self.assertIn("default-src 'none'", html)
        self.assertIn(f"script-src 'sha256-{report.digest(report.SCRIPT)}'", html)
        encoded = html.split('<script id="data" type="application/json">')[1].split('</script>')[0]
        rows = json.loads(encoded)["projects"]["project:demo"]
        self.assertEqual(rows[1]["title"], self.hostile)
        self.assertEqual(rows[1]["topic"], self.hostile)
        self.assertEqual([row["rank"] for row in rows], [1, 2, None])

    def test_rejects_applied_or_inconsistent_previews(self):
        self.assertEqual(report.review_data(dict(self.data, projects=[]))["projects"], {})
        for data in [dict(self.data, excluded_non_project=-1),
                     dict(self.data, preview_only=False), dict(self.data, cap=2), dict(self.data, projects={}),
                     dict(self.data, projects=[dict(self.project, long_term=0)])]:
            with self.assertRaises(ValueError):
                report.page(data)
        self.project["items"][1]["id"] = "item-1"
        with self.assertRaises(ValueError):
            report.page(self.data)

    def test_refuse_pipe_and_oversized_input(self):
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "preview"
            target = source.with_suffix(".html")
            os.mkfifo(source)
            with self.assertRaisesRegex(ValueError, "regular"):
                report.publish(source, target)
            source.unlink()
            with source.open("wb") as stream:
                stream.truncate(report.MAX_WORKING_SET + 1)
            with self.assertRaisesRegex(ValueError, "regular"):
                report.publish(source, target)
            self.assertFalse(target.exists())

    def test_small_preview_reads_only_its_size_and_checks_for_growth(self):
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "preview.json"
            target = source.with_suffix(".html")
            source.write_text(json.dumps(self.data))
            original = source.stat()
            with source.open("rb") as stream, patch.object(stream, "read", wraps=stream.read) as read:
                self.assertEqual(report.read_preview(stream), self.data)
                read.assert_called_once_with(original.st_size + 1)
            with source.open("ab") as stream:
                stream.write(b" ")
            with patch.object(os, "fstat", return_value=original):
                with self.assertRaises(ValueError):
                    report.publish(source, target)
            self.assertFalse(target.exists())

    def test_output_is_private_and_does_not_overwrite_files_or_follow_a_link(self):
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "preview.json"
            target = Path(folder) / "preview.html"
            source.write_text(json.dumps(self.data))
            before = source.read_bytes()
            report.publish(source, target)
            self.assertEqual(target.stat().st_mode & 0o777, 0o600)
            self.assertEqual(target.read_text(), report.page(self.data))
            with self.assertRaises(FileExistsError):
                report.publish(source, target)
            target.unlink()
            os.symlink(source, target)
            with self.assertRaises(FileExistsError):
                report.publish(source, target)
            self.assertEqual(source.read_bytes(), before)
            self.assertEqual(set(Path(folder).iterdir()), {source, target})


if __name__ == "__main__":
    unittest.main()
