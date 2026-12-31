"""Run with Python, age and rclone. No external hosts, credentials or real databases."""

import errno
import fcntl
import json
import os
from pathlib import Path
import runpy
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import closing
from datetime import datetime, timezone
from unittest.mock import patch


CHECK = Path(__file__).resolve().with_name("clio-healthcheck.sh")
CLI = Path(os.environ.get("CLIO_BIN", CHECK.parents[1] / "target/debug/clio")).resolve()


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
        config.write_text("[fixture]\ntype = local\n\n[wrapped]\ntype = alias\nremote = /\n")
        self.env = dict(
            HOME=str(self.root), PATH=os.environ["PATH"], TMPDIR=str(self.root),
            RCLONE_CONFIG=str(config), CLIO_DB_PATH=str(self.source),
            CLIO_SCRATCH_DEVICE=str(self.root.stat().st_dev), CLIO_RECOVERY_LOCAL_TEST="1",
            CLIO_CAPTURE_SPOOL=str(self.spool), CLIO_BACKUP_REMOTE="fixture:vault",
            CLIO_BACKUP_KEEP="2", CLIO_BACKUP_IDENTITY=str(self.identity),
        )

    def invoke(self, option, success=True, *args, **overrides):
        result = subprocess.run(
            ["bash", str(CHECK), option, *args], env={**self.env, **overrides}, cwd=self.root,
            text=True, capture_output=True, timeout=30,
        )
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode == 0, success, output)
        self.assertNotIn("private fixture", output)
        self.assertFalse(list(self.root.glob(".clio-recovery-scratch/clio-recovery-*")))
        return output

    def test_pending_upload_is_bound_to_route_and_replaced_after_damage_or_staleness(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        settings = self.root / "clio-settings.json"
        destination = "fixture:vault/"
        uploaded = {}
        routes = []

        def configure(path):
            settings.write_text(json.dumps({"remote": {"host": "atlas", "db_path": path}}))

        def prepare(stage, atlas):
            routes.append(atlas)
            item = stage / "encrypted.age"
            item.write_text(str(len(routes)))
            stamp = "20200101T000000Z" if len(routes) == 2 else datetime.now(timezone.utc).strftime(recovery["STAMP"])
            return item, f"clio-v1-{stamp}-{recovery['digest'](item)}.db.age"

        def rclone(tool, operation, *args):
            self.assertEqual(tool, "rclone")
            if operation == "lsjson":
                return json.dumps([{"Path": key[len(destination):]} for key in uploaded])
            self.assertEqual(operation, "copyto")
            if isinstance(args[-1], Path):
                args[-1].write_bytes(uploaded[args[-2]])
            else:
                uploaded[args[-1]] = args[-2].read_bytes()

        def interrupted(*args):
            raise TimeoutError

        backup = recovery["backup"]
        with patch.dict(os.environ, {**self.env, "CLIO_PULL_ATLAS": "1",
                                    "CLIO_BACKUP_RECIPIENT": "age1fixture"}, clear=True), \
                patch.dict(backup.__globals__, prepare_backup=prepare, run=rclone), patch("builtins.print"):
            configure("/one")
            with patch.dict(backup.__globals__, download=interrupted):
                with self.assertRaises(TimeoutError):
                    backup(destination, self.root)
            damaged = next(iter(uploaded))
            uploaded[damaged] = b"mismatch"
            configure("/two")
            with patch.dict(backup.__globals__, download=interrupted):
                with self.assertRaises(TimeoutError):
                    backup(destination, self.root)
            backup(destination, self.root)
            self.assertEqual(routes, [("atlas", "/one"), ("atlas", "/two"), ("atlas", "/two")])
            configure("/one")
            backup(destination, self.root)
            self.assertEqual(routes[-1], ("atlas", "/one"))
            self.assertEqual(len(uploaded), 4)
            self.assertEqual(uploaded[damaged], b"mismatch")
            self.assertEqual(len(list(self.root.glob(".clio-upload-*/*.quarantined"))), 1)
            self.assertFalse(list(self.root.glob(".clio-upload-*/*.age")))

            with patch.dict(backup.__globals__, download=interrupted), self.assertRaises(TimeoutError):
                backup(destination, self.root)
            pending, = self.root.glob(".clio-upload-*/*.age")
            pending.write_bytes(b"truncated")
            backup(destination, self.root)
            self.assertEqual(len(uploaded), 6)
            self.assertEqual(len(list(self.root.glob(".clio-upload-*/*.quarantined"))), 2)
            self.assertFalse(list(self.root.glob(".clio-upload-*/*.age")))

            with patch.dict(backup.__globals__, download=interrupted), self.assertRaises(TimeoutError):
                backup(destination, self.root)
            pending, = self.root.glob(".clio-upload-*/*.age")
            pending.unlink()
            pending.symlink_to(self.root / "missing")
            backup(destination, self.root)
            self.assertEqual(len(uploaded), 8)
            self.assertFalse(list(self.root.glob(".clio-upload-*/*.age")))
            self.assertEqual(len(list(self.root.glob(".clio-upload-*/*.quarantined"))), 2)

    def test_quarantine_keeps_only_the_newest_copies(self):
        prune = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["prune_quarantine"]
        for n in range(4):
            path = self.root / f"copy-{n}.quarantined"
            path.write_text(str(n))
            os.utime(path, ns=(n * 10**9, n * 10**9))
        (self.root / "pending.age").write_text("kept")
        prune(self.root)
        self.assertEqual(sorted(p.name for p in self.root.iterdir() if p.suffix in (".quarantined", ".age")),
                         ["copy-2.quarantined", "copy-3.quarantined", "pending.age"])

    def test_rotation_cannot_unlink_a_replacement_volumes_generation(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        original = self.root / "original"
        names = [f"clio-v1-2026120{day}T000000Z-{'a' * 64}.db.age" for day in (3, 2, 1)]

        def populate():
            self.remote.mkdir()
            marker = self.remote / ".clio-recovery-volume"
            marker.write_bytes(b"clio-recovery-v1\n")
            marker.chmod(0o600)
            (self.remote / names[-1]).touch()

        populate()
        unlink = os.unlink

        def swap(name, *, dir_fd):
            self.remote.rename(original)
            populate()
            unlink(name, dir_fd=dir_fd)

        drill = recovery["drill"]
        with patch.dict(os.environ, {**self.env, "CLIO_PULL_ATLAS": "1"}), \
                patch.dict(drill.__globals__, download=lambda *_: None, check_copy=lambda *_: None), \
                patch("os.unlink", swap), patch("builtins.print"), \
                self.assertRaisesRegex(SystemExit, "destination changed"):
            drill(f"fixture:{self.remote}/", names, self.root, True)
        self.assertTrue((self.remote / names[-1]).exists())
        self.assertFalse((original / names[-1]).exists())

    def test_snapshot_lock_waits_but_has_a_deadline(self):
        acquire = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["acquire_snapshot_lock"]
        with (self.root / "lock").open("a") as first, (self.root / "lock").open("a") as second:
            fcntl.flock(first, fcntl.LOCK_EX)
            with self.assertRaisesRegex(SystemExit, "lock timed out"):
                acquire(second, timeout=0)
            with patch("time.sleep", side_effect=lambda _: fcntl.flock(first, fcntl.LOCK_UN)) as wait:
                acquire(second)
            wait.assert_called_once()

    def test_duplicate_names_block_rotation_before_any_transfer(self):
        drill = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["drill"]
        with patch.dict(os.environ, self.env, clear=True), patch("subprocess.run") as run:
            with self.assertRaisesRegex(SystemExit, "Ambiguous recovery"):
                drill("fixture:", ["new", "new", "old"], self.root, rotate=True)
            run.assert_not_called()

    def test_encryptor_checks_effective_swap_limit_before_reading(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        with patch.object(sys, "platform", "linux"), patch("os.execlp") as start, \
                patch.object(Path, "read_text") as read:
            for limit in ("max", "1234"):
                read.side_effect = ["0::/user.slice/test.scope\n", limit]
                with self.assertRaisesRegex(SystemExit, "can swap"):
                    recovery["encrypt_locked"]("age1fixture")
            start.assert_not_called()
            read.side_effect = ["0::/user.slice/test.scope\n", "0\n"]
            recovery["encrypt_locked"]("age1fixture")
            start.assert_called_once_with("age", "age", "--encrypt", "-r", "age1fixture")

    def test_encryptor_never_retries_without_protection_on_scope_failure(self):
        encrypt = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["encrypt_snapshot"]
        with patch.object(Path, "read_text") as read, patch("subprocess.run") as run:
            read.return_value = "Filename Type Size Used Priority\n"
            encrypt("age1fixture", b"fixture")
            self.assertEqual(run.call_args.args[0][0], "age")
            read.return_value += "/dev/example partition 1 0 -2\n"
            run.reset_mock()
            run.side_effect = subprocess.CalledProcessError(1, [])
            with self.assertRaises(subprocess.CalledProcessError):
                encrypt("age1fixture", b"fixture")
            run.assert_called_once()
            self.assertIn("--property=MemorySwapMax=0", run.call_args.args[0])

    def test_lock_failure_and_insufficient_memory_do_not_allow_snapshot(self):
        lock = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["lock_snapshot_memory"]
        with patch.object(sys, "platform", "linux"), patch("resource.setrlimit"), \
                patch("resource.getrlimit") as limits, patch("ctypes.CDLL") as libc:
            limits.return_value = (1024, 1024)
            with self.assertRaisesRegex(SystemExit, "Insufficient locked memory"):
                lock()
            libc.assert_not_called()
            limits.return_value = (512 * 1024 ** 2, 512 * 1024 ** 2)
            libc.return_value.mlockall.return_value = -1
            with self.assertRaisesRegex(SystemExit, "Cannot lock"):
                lock()
            libc.return_value.mlockall.assert_called_once_with(3)

    def test_snapshot_checks_lock_before_reading_and_preserves_wal(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        with closing(sqlite3.connect(self.source)) as source, closing(sqlite3.connect(":memory:")) as snapshot:
            source.execute("PRAGMA page_size = 8192")
            self.assertEqual(source.execute("PRAGMA journal_mode = WAL").fetchone(), ("wal",))
            source.execute("CREATE TABLE fixture(value INTEGER)")
            source.execute("INSERT INTO fixture VALUES(77)")
            source.commit()
            with self.assertRaisesRegex(SystemExit, "locked memory budget"):
                recovery["online_copy"](self.source, snapshot, max_bytes=1)
            recovery["online_copy"](self.source, snapshot, max_bytes=1024 * 1024)
            output = self.root / "standalone.db"
            output.write_bytes(snapshot.serialize())
            with closing(sqlite3.connect(output.as_uri() + "?mode=ro&immutable=1", uri=True)) as check:
                self.assertEqual(check.execute("SELECT * FROM fixture").fetchall(), [(77,)])
            with patch.dict(os.environ, self.env, clear=True), \
                    patch.dict(recovery["stream_backup"].__globals__,
                               lock_snapshot_memory=lambda: sys.exit("Cannot lock snapshot memory")), \
                    patch("subprocess.run") as run:
                with self.assertRaisesRegex(SystemExit, "Cannot lock"):
                    recovery["stream_backup"]("age1test", self.source, self.root)
                run.assert_not_called()

    def test_replacement_recovery_marker_disallows_credit_for_transfer(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        self.remote.mkdir()
        marker = self.remote / ".clio-recovery-volume"
        marker.write_bytes(b"clio-recovery-v1\n")
        marker.chmod(0o600)

        def replace(*args, **kwargs):
            marker.rename(self.root / "previous")
            marker.write_bytes(b"clio-recovery-v1\n")
            marker.chmod(0o600)
            return subprocess.CompletedProcess(args, 0)

        with patch.dict(os.environ, CLIO_PULL_ATLAS="1", CLIO_BACKUP_REMOTE="fixture:" + str(self.remote)), \
                patch.object(subprocess, "run", side_effect=replace), \
                self.assertRaisesRegex(SystemExit, "destination changed"):
            recovery["run"]("rclone", "copyto")

    def test_legacy_and_subsecond_generation_order(self):
        recovery = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))
        timestamps = ["120000Z", "120000.123456Z", "120000.987654Z"]
        names = ["clio-v1-20261201T" + stamp + "-" + suffix * 64 + ".db.age"
                 for stamp, suffix in zip(timestamps, "fba")]
        listing = json.dumps([{"Path": name} for name in names])
        with patch.dict(recovery["remote_names"].__globals__, run=lambda *_: listing):
            self.assertEqual(recovery["remote_names"]("test:"), names[::-1])

    def test_recover_scratch_after_hard_stop_without_following_links(self):
        workspace = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["workspace"]
        private = self.root / ".clio-recovery-scratch"
        abandoned = private / "clio-recovery-abcdefgh"
        private.mkdir(mode=0o700)
        abandoned.mkdir(mode=0o700)
        (abandoned / "memory.db").write_bytes(b"fixture")
        with patch.dict(os.environ, self.env, clear=True):
            with workspace("recovery"):
                self.assertFalse(abandoned.exists())
            abandoned.symlink_to(self.root)
            with self.assertRaises(ValueError), workspace("recovery"):
                self.fail("Linked scratch accepted")
            self.assertTrue(abandoned.is_symlink())

    def test_spool_samples_only_after_alert_lock_is_released(self):
        state = self.root / ".local/state/clio"
        state.mkdir(parents=True)
        with (state / "check-spool-state.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with subprocess.Popen(["bash", str(CHECK), "--check-spool"], cwd=self.root,
                                  env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as check:
                try:
                    with self.assertRaises(subprocess.TimeoutExpired):
                        check.wait(timeout=0.5)
                    for bucket in ("dead", "processing", "pending"):
                        (self.spool / bucket).mkdir(parents=True)
                finally:
                    fcntl.flock(lock, fcntl.LOCK_UN)
                self.assertEqual(check.wait(timeout=10), 0)

    def test_pinned_destination_rejects_loopback_and_local_interfaces(self):
        config = Path(self.env["RCLONE_CONFIG"])
        with config.open("a") as file:
            file.write("[loop]\ntype = sftp\nhost = localhost\n"
                       "[localdav]\ntype = webdav\nurl = https://127.0.0.1/data\n"
                       "[provider]\ntype = s3\n"
                       "[pinned]\ntype = sftp\nhost = 192.0.2.123\n")
        for remote, host in (("loop", "localhost"), ("localdav", "127.0.0.1")):
            output = self.invoke("--backup", False, CLIO_BACKUP_REMOTE=remote + ":vault",
                                 CLIO_BACKUP_ENDPOINT=host)
            self.assertIn("not an independent host", output)
        check = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["check_endpoint"]
        with patch.dict(os.environ, self.env, clear=True):
            os.environ["CLIO_BACKUP_ENDPOINT"] = "service:s3"
            check("provider:", "s3")
            with self.assertRaisesRegex(SystemExit, "does not match"):
                check("pinned:", "sftp")
            os.environ["CLIO_BACKUP_ENDPOINT"] = "192.0.2.123"
            with patch("socket.socket") as sock:
                with self.assertRaisesRegex(SystemExit, "belongs to this host"):
                    check("pinned:", "sftp")
                sock.return_value.__enter__.return_value.bind.assert_called_once()
                sock.return_value.__enter__.return_value.bind.side_effect = OSError(errno.EADDRNOTAVAIL, "")
                os.environ["RCLONE_CONFIG_OTHER_HOST"] = "localhost"
                check("pinned:", "sftp")
            os.environ["RCLONE_CONFIG_PINNED_HOST"] = "localhost"
            with self.assertRaisesRegex(SystemExit, "Override"):
                check("pinned:", "sftp")

    def test_backup_on_wal_and_isolated_drill(self):
        subprocess.run(["age-keygen", "-o", self.identity], check=True, capture_output=True, env=self.env)
        self.env["CLIO_BACKUP_RECIPIENT"] = subprocess.check_output(
            ["age-keygen", "-y", self.identity], text=True, env=self.env).strip()
        self.invoke("--backup", False)
        self.assertFalse(self.source.exists())
        incomplete = self.root / "incomplete.db"
        with sqlite3.connect(incomplete) as broken:
            broken.execute("CREATE TABLE schema_migrations(version TEXT)")
            broken.execute("INSERT INTO schema_migrations VALUES ('test')")
            broken.execute("CREATE TABLE memories(id TEXT)")
            broken.execute("INSERT INTO memories VALUES ('private fixture')")
        broken.close()
        self.invoke("--backup", False, CLIO_DB_PATH=str(incomplete))
        self.assertFalse(self.remote.exists())
        (self.root / "clio-settings.json").write_text(json.dumps({
            "auto_embed": False, "embeddings": {"provider": "disabled"}, "remote": None,
        }))
        subprocess.run([CLI, "--local", "--db-path", self.source, "init"], cwd=self.root,
                       env=self.env, capture_output=True, check=True)
        db = sqlite3.connect(self.source)
        self.addCleanup(db.close)
        db.execute("PRAGMA journal_mode=WAL")
        db.commit()
        self.invoke("--backup", False)  # empty store
        db.execute("INSERT INTO memories(id, content, created_at, updated_at) "
                   "VALUES ('private fixture', 'clio fixture', datetime('now'), datetime('now'))")
        db.commit()
        self.invoke("--backup", False, CLIO_SCRATCH_DEVICE="-1")
        self.invoke("--backup", False, CLIO_RECOVERY_LOCAL_TEST="0")
        self.invoke("--backup", False, CLIO_BACKUP_REMOTE=str(self.root))
        self.assertIn("may not leave the host", self.invoke(
            "--backup", False, CLIO_BACKUP_REMOTE="wrapped:vault", CLIO_RECOVERY_LOCAL_TEST="0"))
        self.invoke("--backup", False, TMPDIR=str(self.root / "disconnected"))
        self.invoke("--backup", False, TMPDIR=".")
        scratch = self.env.pop("TMPDIR")
        self.invoke("--backup", False)
        self.env["TMPDIR"] = scratch
        db.execute("UPDATE memories SET archived_at = datetime('now')")
        db.commit()
        # Simulate loss of the readback after a successful upload.
        code = """
import runpy, sys
module = runpy.run_path(sys.argv[1])
def timeout(*args):
    raise TimeoutError
module['main'].__globals__['download'] = timeout
module['main']('--backup')
"""
        failed = subprocess.run([sys.executable, "-c", code, CHECK.with_name("clio-recovery.py")],
                                cwd=self.root, env=self.env, capture_output=True)
        self.assertIn(b"TimeoutError", failed.stderr)
        [pending] = self.remote.iterdir()
        self.invoke("--backup")
        self.assertEqual(len(list(self.remote.iterdir())), 2)
        self.invoke("--check-backup", False, CLIO_SCRATCH_DEVICE="-1")
        self.invoke("--check-backup")
        self.invoke("--drill")
        self.invoke("--drill", True, pending.name)
        pending.unlink()  # isolate the fresh generation for the staleness check
        [uploaded] = self.remote.iterdir()
        self.assertTrue(uploaded.read_bytes().startswith(b"age-encryption.org/"))
        self.assertNotIn(b"private fixture", uploaded.read_bytes())
        # Force an old generation, exercise staleness and retain unrelated files.
        old = uploaded.rename(self.remote / ("clio-v1-20200101T000000Z-" + uploaded.name.split("-")[-1]))
        self.invoke("--check-backup", False)
        self.invoke("--rotate-backups", False)
        self.assertIn("(stale)", self.invoke("--drill"))
        self.assertTrue(old.exists())
        future = self.remote / ("clio-v1-20990101T000000Z-" + old.name.split("-")[-1])
        future.write_bytes(old.read_bytes())
        self.invoke("--drill", False)
        self.invoke("--drill", False, future.name)
        self.invoke("--drill", True, old.name)
        self.invoke("--rotate-backups", False)
        future.unlink()
        unrelated = self.remote / "unrelated.db.age"
        unrelated.write_text("keep")
        malformed = self.remote / ("clio-v1-99991232T120000Z-" + old.name.split("-")[-1])
        malformed.write_text("keep")
        self.invoke("--backup")
        self.invoke("--backup")
        self.invoke("--check-backup")
        self.invoke("--drill")
        self.invoke("--rotate-backups", False, CLIO_BACKUP_KEEP="1")
        newest = max(p for p in self.remote.glob("clio-*.db.age") if p != malformed)
        original = newest.read_bytes()
        newest.write_bytes(b"bad data")
        self.invoke("--check-backup", False)
        self.invoke("--rotate-backups", False)
        self.invoke("--drill", False)
        self.assertIn("Drill passed for 20200101", self.invoke("--drill", True, old.name))
        self.invoke("--drill", False, "../" + old.name)
        self.invoke("--drill", False, malformed.name)
        self.invoke("--rotate-backups", False, old.name)
        self.assertTrue(old.exists())
        newest.write_bytes(original)
        wrong_key = self.root / "other-identity"
        subprocess.run(["age-keygen", "-o", wrong_key], check=True, capture_output=True, env=self.env)
        self.invoke("--rotate-backups", False, CLIO_BACKUP_IDENTITY=str(wrong_key))
        self.assertTrue(old.exists())
        self.invoke("--rotate-backups")
        self.assertFalse(old.exists())
        self.assertEqual("keep", malformed.read_text())
        self.assertEqual(3, len(list(self.remote.glob("clio-*.db.age"))))
        self.assertEqual("keep", unrelated.read_text())
        self.assertEqual(("private fixture",), db.execute("SELECT id FROM memories").fetchone())

    def test_pull_retries_only_before_the_first_byte_and_stops(self):
        pull = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["pull_snapshot"]
        offline = subprocess.CalledProcessError(255, "ssh")
        refused = subprocess.CalledProcessError(1, "ssh")
        with (self.root / "transfer").open("xb") as output, patch("subprocess.run") as ssh, \
                patch("time.sleep") as sleep, patch("builtins.print"):
            args = ("age1test", output, ("atlas", "/fixture.db"))
            ssh.side_effect = [offline, None]
            pull(*args)
            self.assertEqual(ssh.call_count, 2)
            sleep.assert_called_once_with(15)
            ssh.reset_mock()
            ssh.side_effect = offline
            with self.assertRaises(subprocess.CalledProcessError):
                pull(*args)
            self.assertEqual(ssh.call_count, 4)
            ssh.reset_mock()
            ssh.side_effect = refused
            with self.assertRaises(subprocess.CalledProcessError):
                pull(*args)
            self.assertEqual(ssh.call_count, 1)
            ssh.reset_mock()
            ssh.side_effect = offline
            output.write(b"partial")
            with self.assertRaises(subprocess.CalledProcessError):
                pull(*args)
            self.assertEqual(ssh.call_count, 1)

    def test_pull_retries_share_one_deadline(self):
        pull = runpy.run_path(str(CHECK.with_name("clio-recovery.py")))["pull_snapshot"]
        clock = [0]
        timeouts = []

        def late_disconnect(*_args, timeout, **_kwargs):
            timeouts.append(timeout)
            clock[0] += 1000 if len(timeouts) == 1 else timeout - 20
            raise subprocess.CalledProcessError(255, "ssh")

        def wait(seconds):
            clock[0] += seconds

        with (self.root / "transfer").open("xb") as output, \
                patch("subprocess.run", late_disconnect), patch("time.sleep", wait), \
                patch("time.monotonic", lambda: clock[0]), patch("builtins.print"):
            with self.assertRaises(subprocess.CalledProcessError):
                pull("age1test", output, ("atlas", "/fixture.db"))
        self.assertEqual(timeouts, [1800, 785])
        self.assertLessEqual(clock[0], 1800)

    @unittest.skipUnless(sys.platform == "darwin", "Mac recovery host")
    def test_pull_from_atlas_validates_before_publication(self):
        subprocess.run(["age-keygen", "-o", self.identity], check=True, capture_output=True, env=self.env)
        recipient = subprocess.check_output(["age-keygen", "-y", self.identity],
                                            text=True, env=self.env).strip()
        live = self.root / ".local/share/clio/memory.db"
        live.parent.mkdir(parents=True)
        (live.parent / "clio-settings.json").write_text(json.dumps({
            "auto_embed": False, "embeddings": {"provider": "disabled"}, "remote": None,
        }))
        subprocess.run([CLI, "--local", "--db-path", live, "remember", "--content", "private fixture"],
                       cwd=self.root, env=self.env, check=True, capture_output=True)
        ssh = self.root / "ssh"
        ssh.write_text("#!/bin/sh\nprintf 'partial transmission'\n")
        ssh.chmod(0o700)
        self.env.update(CLIO_PULL_ATLAS="1", CLIO_RECOVERY_LOCAL_TEST="0",
                        PATH=str(self.root) + os.pathsep + self.env["PATH"],
                        CLIO_BACKUP_RECIPIENT=recipient)
        self.env.pop("CLIO_DB_PATH")
        settings = self.root / "Library/Application Support/clio/clio-settings.json"
        settings.parent.mkdir(parents=True)
        settings.write_text(json.dumps({"remote": {"host": "atlas", "db_path": str(live)}}))
        self.assertIn("dedicated named", self.invoke("--backup", False))
        self.env.update(CLIO_BACKUP_REMOTE="fixture:" + str(self.remote))
        self.invoke("--backup", False)
        self.assertFalse(self.remote.exists())
        self.remote.mkdir()
        self.assertIn("failed", self.invoke("--backup", False))
        marker = self.remote / ".clio-recovery-volume"
        marker.write_text("clio-recovery-v1\n")
        marker.chmod(0o600)
        self.assertIn("age --decrypt failed", self.invoke("--backup", False))
        ssh.write_text(f"""#!/bin/sh
export CLIO_DB_PATH="$FAKE_ATLAS_DB"
exec "{sys.executable}" -c 'import runpy,sys,pathlib
assert sys.argv[-2]=="--stream-configured"
stream = runpy.run_path(sys.argv[1])["stream_backup"]
stream.__globals__["lock_snapshot_memory"] = lambda: 128 * 1024 ** 2
stream.__globals__["swap_active"] = lambda: False
acquire = stream.__globals__["acquire_snapshot_lock"]
stream.__globals__["acquire_snapshot_lock"] = lambda lock: acquire(lock, timeout=0)
stream(sys.argv[-1], pathlib.Path(sys.stdin.read()), "{self.root}")' "{CHECK.with_name("clio-recovery.py")}" "$@"
""")
        self.source.touch()
        self.invoke("--backup", False, FAKE_ATLAS_DB=str(self.source))  # disagreement
        self.env["FAKE_ATLAS_DB"] = str(live)
        self.invoke("--backup", False, CLIO_REMOTE_DB_PATH=str(self.source))
        self.assertFalse(list(self.remote.glob("*.age")))
        stream = self.root / f"clio-stream-{os.getuid()}"
        stream.mkdir(mode=0o700)
        snapshot = stream / "snapshot.db"
        snapshot.write_bytes(b"abandoned")
        with (stream / ".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.invoke("--backup", False)
            self.assertEqual(snapshot.read_bytes(), b"abandoned")
        self.invoke("--backup")
        self.assertFalse(snapshot.exists())
        self.invoke("--check-backup")
        self.invoke("--drill")

    def test_termination_unwinds_plaintext_scratch(self):
        script = CHECK.with_name("clio-recovery.py")
        code = """
import os, runpy, signal, sys
module = runpy.run_path(sys.argv[1])
signal.signal(signal.SIGTERM, module['terminate'])
def stop(remote, work):
    (work / 'memory.db').write_bytes(b'fixture')
    os.kill(os.getpid(), signal.SIGTERM)
module['main'].__globals__['backup'] = stop
module['main']('--backup')
"""
        result = subprocess.run([sys.executable, "-c", code, script], cwd=self.root, env=self.env)
        self.assertEqual(result.returncode, 143)
        self.assertFalse(list(self.root.glob(".clio-recovery-scratch/clio-recovery-*")))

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
        queued.write_text(json.dumps({"digest": "private fixture", "created_at": "2999-01-01T00:00:00Z"}))
        self.assertIn("dated in the future", self.invoke("--check-spool", False))
        claimed = queued.rename(self.spool / "processing" / queued.name)
        os.utime(claimed, (time.time() - 2000,) * 2)
        self.assertIn("Expired processing", self.invoke("--check-spool", False))
        claimed.rename(self.spool / "dead" / claimed.name)
        self.assertIn("Dead capture", self.invoke("--check-spool", False))
        os.mkfifo(queued)
        faults = self.invoke("--check-spool", False)
        self.assertIn("Unreadable capture", faults)
        self.assertIn("Dead capture", faults)
        queued.unlink()
        claimed.touch()
        os.utime(claimed, (time.time() - 2000,) * 2)
        queued.write_text(json.dumps({"digest": "private fixture", "created_at": "2020-01-01T00:00:00Z"}))
        damage = self.invoke("--check-spool", False)
        for label in ("Dead capture", "Expired processing lease", "Stalled capture"):
            self.assertIn(label, damage)


if __name__ == "__main__":
    unittest.main()
