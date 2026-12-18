"""Private helper for clio-healthcheck.sh. Only the backup job opens the source."""

import hashlib
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path


STAMP = "%Y%m%dT%H%M%SZ"
SNAPSHOT = re.compile(r"clio-v1-(\d{8}T\d{6}Z)-([a-f0-9]{64})\.db\.age")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def run(*command):
    # Neither provider errors nor the configured destination belong in alerts.
    result = subprocess.run(command, capture_output=True, stdin=subprocess.DEVNULL, timeout=1800)
    require(result.returncode == 0, f"{command[0]} {command[1]} failed")
    return result.stdout


def digest(path):
    with path.open("rb") as file:
        checksum = hashlib.sha256()
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def validate(snapshot):
    # Require a self-contained file, without access to a journal or WAL.
    uri = snapshot.as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        require(db.execute("PRAGMA integrity_check").fetchone() == ("ok",), "Integrity check failed")
        require(db.execute("PRAGMA foreign_key_check").fetchone() is None, "Broken references")
        require(db.execute("SELECT version FROM schema_migrations LIMIT 1").fetchone(), "Missing schema")
        require(db.execute("SELECT id FROM memories LIMIT 1").fetchone(), "Empty Clio store")


def download(remote, name, target):
    run("rclone", "copyto", "--immutable", remote + name, target)
    require(digest(target) == SNAPSHOT.fullmatch(name)[2], "Encrypted copy differs from upload")


def backup(remote, work):
    recipient = os.environ["CLIO_BACKUP_RECIPIENT"]
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    stamp = datetime.now(timezone.utc).strftime(STAMP)
    live = Path(os.environ["CLIO_DB_PATH"]).resolve(strict=True)
    snapshot = work / "memory.db"
    encrypted = work / "encrypted.age"
    deadline = time.monotonic() + 600

    def progress(*_):
        require(time.monotonic() < deadline, "Online backup timed out")

    with closing(sqlite3.connect(live.as_uri() + "?mode=ro", uri=True)) as source:
        with closing(sqlite3.connect(snapshot)) as destination:
            source.backup(destination, pages=256, progress=progress)
    validate(snapshot)
    run("age", "--encrypt", "-r", recipient, "-o", encrypted, snapshot)
    name = f"clio-v1-{stamp}-{digest(encrypted)}.db.age"
    run("rclone", "copyto", "--immutable", encrypted, remote + name)
    download(remote, name, work / "readback.age")
    print(f"Verified encrypted upload from {stamp}")


def generations(remote):
    listing = json.loads(run("rclone", "lsjson", "--files-only", "--max-depth", "1", remote))
    # A filename containing a newline is one unrelated object, never two keys.
    names = (item["Path"] for item in listing)
    snapshots = sorted((n for n in names if SNAPSHOT.fullmatch(n)), reverse=True)
    require(snapshots, "No off-host backup found")
    created = datetime.strptime(SNAPSHOT.fullmatch(snapshots[0])[1], STAMP).replace(tzinfo=timezone.utc)
    require(-300 <= time.time() - created.timestamp() <= 36 * 3600, "Backup stale or clock incorrect")
    return snapshots


def drill(remote, names, work, rotate):
    identity = Path(os.environ["CLIO_BACKUP_IDENTITY"])
    require(identity.is_file() and not identity.stat().st_mode & 0o077, "Private age identity required")
    keep = int(os.environ["CLIO_BACKUP_KEEP"]) if rotate else len(names)
    require(not rotate or keep >= 2, "Keep at least two generations")
    # Check both most recent generations before removing any older ones.
    for name in names[:2 if rotate else 1]:
        with tempfile.TemporaryDirectory(dir=work) as directory:
            encrypted = Path(directory) / "copy.age"
            snapshot = Path(directory) / "memory.db"
            download(remote, name, encrypted)
            run("age", "--decrypt", "-i", identity, "-o", snapshot, encrypted)
            validate(snapshot)
            print(f"Drill passed for {SNAPSHOT.fullmatch(name)[1]}")
    if rotate:
        for name in names[keep:]:
            run("rclone", "deletefile", remote + name)
        print(f"Expired {len(names[keep:])} old generation(s)")


def check_spool():
    root = Path(os.environ["CLIO_SPOOL"])
    now = time.time()
    waiting = 0
    for bucket in ("dead", "processing", "pending"):
        for file in (root / bucket).iterdir():
            if file.suffix != ".json":
                continue
            try:
                require(bucket != "dead", "Dead capture")
                if bucket == "processing":
                    require(now - file.stat().st_mtime <= 1800, "Expired processing lease")
                    continue
                job = json.loads(file.read_bytes())
            except FileNotFoundError:
                continue  # moved by a concurrent drain
            created = datetime.fromisoformat(job["created_at"].replace("Z", "+00:00"))
            # Transcript discovery jobs may wait a day. Never log the payload.
            discovery = job["digest"] is None
            waiting += int(not discovery)
            require(now - created.timestamp() <= (86400 if discovery else 3600), "Stalled capture")
    require(waiting < 25, "Capture backlog")


def main(mode):
    os.umask(0o077)
    if mode == "--check-spool":
        check_spool()
        return
    remote = os.environ["CLIO_BACKUP_REMOTE"]
    require(re.fullmatch(r"\w[\w.-]*:(?:[\w-][\w.-]*/)*[\w-][\w.-]*", remote),
            "Use a dedicated named rclone destination")
    remote += "/"
    if mode == "--check-backup":
        generations(remote)
        return
    scratch = Path(os.environ["TMPDIR"])
    require(scratch.is_absolute() and scratch.is_dir(), "Set an absolute private scratch directory")
    # An unavailable configured volume must not redirect plaintext to /tmp.
    with tempfile.TemporaryDirectory(prefix="clio-recovery-", dir=scratch) as temp:
        if mode == "--backup":
            backup(remote, Path(temp))
        elif mode in ("--drill", "--rotate-backups"):
            drill(remote, generations(remote), Path(temp), mode == "--rotate-backups")
        else:
            raise SystemExit("Unknown recovery operation")


if __name__ == "__main__":
    try:
        main(sys.argv[1])
    except Exception as exc:
        # Some exceptions contain arguments, file names or provider responses.
        sys.exit(f"Recovery operation failed ({type(exc).__name__})")
