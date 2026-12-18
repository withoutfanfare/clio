"""Run with Python, age and rclone. No external hosts, credentials or real databases."""

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
import unittest
from datetime import datetime, timezone


CHECK = Path(__file__).resolve().with_name("clio-healthcheck.sh")


class TestRecovery(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.spool = self.root / "spool"
        self.source = self.root / "source.db"
        self.remote = self.root / "vault"
        self.identity = self.root / "identity"
        config = self.root / "rclone.conf"
        config.write_text("[fixture]\ntype = local\n")
        self.env = dict(
            HOME=str(self.root), PATH=os.environ["PATH"], TMPDIR=str(self.root),
            RCLONE_CONFIG=str(config), CLIO_DB_PATH=str(self.source),
            CLIO_CAPTURE_SPOOL=str(self.spool), CLIO_BACKUP_REMOTE="fixture:vault",
            CLIO_BACKUP_KEEP="2", CLIO_BACKUP_IDENTITY=str(self.identity),
        )

    def invoke(self, option, success=True, **overrides):
        result = subprocess.run(
            ["bash", str(CHECK), option], env={**self.env, **overrides}, cwd=self.root,
            text=True, capture_output=True, timeout=30,
        )
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode == 0, success, output)
        self.assertNotIn("private fixture", output)
        self.assertFalse(list(self.root.glob("clio-recovery-*")))
        return output

    def test_backup_on_wal_and_isolated_drill(self):
        subprocess.run(["age-keygen", "-o", self.identity], check=True, capture_output=True, env=self.env)
        self.env["CLIO_BACKUP_RECIPIENT"] = subprocess.check_output(
            ["age-keygen", "-y", self.identity], text=True, env=self.env).strip()
        self.invoke("--backup", False)
        self.assertFalse(self.source.exists())
        db = sqlite3.connect(self.source)
        self.addCleanup(db.close)
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("CREATE TABLE schema_migrations(version TEXT)")
        db.execute("INSERT INTO schema_migrations VALUES ('test')")
        db.execute("CREATE TABLE memories(id TEXT)")
        db.commit()
        self.invoke("--backup", False)  # empty store
        db.execute("INSERT INTO memories VALUES ('private fixture')")
        db.commit()
        self.invoke("--backup", False, CLIO_BACKUP_REMOTE=str(self.root))
        self.invoke("--backup", False, TMPDIR=str(self.root / "disconnected"))
        self.invoke("--backup", False, TMPDIR=".")
        scratch = self.env.pop("TMPDIR")
        self.invoke("--backup", False)
        self.env["TMPDIR"] = scratch
        self.invoke("--backup")
        self.invoke("--check-backup")
        self.invoke("--drill")
        [uploaded] = self.remote.iterdir()
        self.assertTrue(uploaded.read_bytes().startswith(b"age-encryption.org/"))
        self.assertNotIn(b"private fixture", uploaded.read_bytes())
        # Force an old generation, exercise staleness and retain unrelated files.
        old = uploaded.rename(self.remote / ("clio-v1-20200101T000000Z-" + uploaded.name.split("-")[-1]))
        self.invoke("--check-backup", False)
        unrelated = self.remote / "unrelated.db.age"
        unrelated.write_text("keep")
        self.invoke("--backup")
        self.invoke("--backup")
        self.invoke("--rotate-backups", False, CLIO_BACKUP_KEEP="1")
        newest = max(self.remote.glob("clio-*.db.age"))
        original = newest.read_bytes()
        newest.write_bytes(b"bad data")
        self.invoke("--rotate-backups", False)
        self.assertTrue(old.exists())
        newest.write_bytes(original)
        wrong_key = self.root / "other-identity"
        subprocess.run(["age-keygen", "-o", wrong_key], check=True, capture_output=True, env=self.env)
        self.invoke("--rotate-backups", False, CLIO_BACKUP_IDENTITY=str(wrong_key))
        self.assertTrue(old.exists())
        self.invoke("--rotate-backups")
        self.assertFalse(old.exists())
        self.assertEqual(2, len(list(self.remote.glob("clio-*.db.age"))))
        self.assertEqual("keep", unrelated.read_text())
        self.assertEqual(("private fixture",), db.execute("SELECT id FROM memories").fetchone())

    def test_spool_health_without_a_session(self):
        self.invoke("--check-spool", False)
        for name in ("dead", "pending", "processing"):
            (self.spool / name).mkdir(parents=True)
        self.invoke("--check-spool")
        queued = self.spool / "pending" / "fixture.json"
        queued.write_text(json.dumps({"digest": None, "created_at": datetime.now(timezone.utc).isoformat()}))
        self.invoke("--check-spool")
        queued.write_text(json.dumps({"digest": "private fixture", "created_at": "2020-01-01T00:00:00Z"}))
        self.assertIn("Stalled capture", self.invoke("--check-spool", False))
        claimed = queued.rename(self.spool / "processing" / queued.name)
        os.utime(claimed, (time.time() - 2000,) * 2)
        self.assertIn("Expired processing", self.invoke("--check-spool", False))
        claimed.rename(self.spool / "dead" / claimed.name)
        self.assertIn("Dead capture", self.invoke("--check-spool", False))


if __name__ == "__main__":
    unittest.main()
