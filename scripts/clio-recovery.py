"""Private helper for clio-healthcheck.sh. Only the backup job opens the source."""

import configparser
import errno
import hashlib
import ipaddress
import json
import os
import re
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit


STAMP = "%Y%m%dT%H%M%SZ"
# Direct backends only. Their actual endpoint is checked separately.
OFF_HOST = {"s3", "b2", "sftp", "azureblob", "drive", "dropbox", "onedrive", "webdav"}
DEAD_CAPTURE = 3  # exit status the healthcheck reports as its own fault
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
        validate_store(db)


def validate_store(db):
    db.execute("PRAGMA temp_store=MEMORY")
    require(db.execute("PRAGMA integrity_check").fetchone() == ("ok",), "Integrity check failed")
    require(db.execute("PRAGMA foreign_key_check").fetchone() is None, "Broken references")
    schema = db.execute("SELECT count(*), max(version) FROM schema_migrations").fetchone()
    require(schema in {(18, "018_canonical_attention_namespaces"), (19, "019_review_evidence_seek")},
            "Unsupported Clio schema")
    # Archived memories, reviews and checkpoints are all worth recovering.
    require(db.execute(
        "SELECT EXISTS(SELECT id, namespace, kind, content, updated_at FROM memories)"
        " OR EXISTS(SELECT 1 FROM review_queue) OR EXISTS(SELECT 1 FROM session_checkpoints)"
    ).fetchone() == (1,), "Empty Clio store")
    for query in (
        "SELECT id, content, suggested_namespace, source_ref FROM review_queue WHERE status='pending'",
        "SELECT memory_id, tag FROM memory_tags",
        "SELECT from_memory_id, to_memory_id, relationship FROM memory_links",
        "SELECT memory_id, status FROM attention_items",
        "SELECT session_id, cursor, result_json FROM session_checkpoints",
        "SELECT rowid FROM memory_fts WHERE memory_fts MATCH 'clio'",
    ):
        db.execute(query + " LIMIT 1").fetchone()


def download(remote, name, target):
    run("rclone", "copyto", "--immutable", remote + name, target)
    require(digest(target) == SNAPSHOT.fullmatch(name)[2], "Encrypted copy differs from upload")


def online_copy(live, destination):
    deadline = time.monotonic() + 600

    def progress(*_):
        require(time.monotonic() < deadline, "Online backup timed out")

    with closing(sqlite3.connect(live.as_uri() + "?mode=ro", uri=True)) as source:
        source.backup(destination, pages=256, progress=progress)


def stream_backup(recipient, memory="/dev/shm"):
    # Atlas has no encrypted scratch mount. Keep the one plaintext snapshot in a
    # private directory of the RAM-backed filesystem, which age reads in pieces,
    # and send only ciphertext over the authenticated SSH connection.
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    live = (Path.home() / ".local/share/clio/memory.db").resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="clio-recovery-", dir=memory) as directory:
        snapshot = Path(directory) / "memory.db"
        with closing(sqlite3.connect(snapshot)) as destination:
            online_copy(live, destination)
        validate(snapshot)
        with snapshot.open("rb") as plaintext:
            # Nothing needs the name now, so even a killed job leaves no file.
            snapshot.unlink()
            subprocess.run(["age", "--encrypt", "-r", recipient], stdin=plaintext,
                           timeout=1800, check=True)


def backup(remote, work):
    recipient = os.environ["CLIO_BACKUP_RECIPIENT"]
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    stamp = datetime.now(timezone.utc).strftime(STAMP)
    encrypted = work / "encrypted.age"
    if os.environ.get("CLIO_PULL_ATLAS") == "1":
        with encrypted.open("xb") as output:
            subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
                            "-o", "ConnectTimeout=20", "atlas", "python3",
                            ".local/bin/clio-recovery.py", "--stream", recipient],
                           stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.DEVNULL,
                           check=True, timeout=1800)
        # Verify the received generation before making it visible for rotation.
        check_copy(encrypted, work / "memory.db")
    else:
        live = Path(os.environ["CLIO_DB_PATH"]).resolve(strict=True)
        snapshot = work / "memory.db"
        with closing(sqlite3.connect(snapshot)) as destination:
            online_copy(live, destination)
        validate(snapshot)
        run("age", "--encrypt", "-r", recipient, "-o", encrypted, snapshot)
    name = f"clio-v1-{stamp}-{digest(encrypted)}.db.age"
    run("rclone", "copyto", "--immutable", encrypted, remote + name)
    download(remote, name, work / "readback.age")
    print(f"Verified encrypted upload from {stamp}")


def generations(remote, *, allow_stale=False):
    listing = json.loads(run("rclone", "lsjson", "--files-only", "--max-depth", "1", remote))
    # A filename containing a newline is one unrelated object, never two keys.
    names = (item["Path"] for item in listing)
    snapshots = sorted((n for n in names if SNAPSHOT.fullmatch(n)), reverse=True)
    require(snapshots, "No off-host backup found")
    created = datetime.strptime(SNAPSHOT.fullmatch(snapshots[0])[1], STAMP).replace(tzinfo=timezone.utc)
    age = time.time() - created.timestamp()
    require(age >= -300, "Backup clock incorrect")
    if allow_stale:
        print(f"Newest backup age: {max(0, age) / 3600:.1f} hours"
              + (" (stale)" if age > 36 * 3600 else ""))
    else:
        require(age <= 36 * 3600, "Backup stale")
    return snapshots


def check_copy(encrypted, snapshot):
    identity = Path(os.environ["CLIO_BACKUP_IDENTITY"])
    require(identity.is_file() and not identity.stat().st_mode & 0o077, "Private age identity required")
    run("age", "--decrypt", "-i", identity, "-o", snapshot, encrypted)
    validate(snapshot)


def drill(remote, names, work, rotate):
    keep = int(os.environ["CLIO_BACKUP_KEEP"]) if rotate else len(names)
    require(not rotate or keep >= 2, "Keep at least two generations")
    # Check both most recent generations before removing any older ones.
    for name in names[:2 if rotate else 1]:
        with tempfile.TemporaryDirectory(dir=work) as directory:
            encrypted = Path(directory) / "copy.age"
            snapshot = Path(directory) / "memory.db"
            download(remote, name, encrypted)
            check_copy(encrypted, snapshot)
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
                if bucket == "dead":
                    print("Dead capture", file=sys.stderr)
                    raise SystemExit(DEAD_CAPTURE)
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
            age = now - created.timestamp()
            require(age >= -300, "Capture dated in the future")
            require(age <= (86400 if discovery else 3600), "Stalled capture")
    require(waiting < 25, "Capture backlog")


def check_endpoint(backend, kind):
    """Check the selected route against a separately provisioned destination."""
    expected = os.environ.get("CLIO_BACKUP_ENDPOINT")
    require(kind in OFF_HOST, "Use a direct remote backend. This type may not leave the host")
    require(expected, "Set a pinned direct backup endpoint")
    # The named configuration must be the one rclone will actually use.
    remote_prefix = "RCLONE_CONFIG_" + re.sub(r"[^A-Z0-9]", "_", backend[:-1].upper()) + "_"
    require(not any(key.startswith((remote_prefix, "RCLONE_" + kind.upper() + "_"))
                    for key in os.environ), "Override of recovery backend configuration")
    config = configparser.ConfigParser(interpolation=None)
    # 'redacted' hides even the SFTP hostname. Never log the configuration.
    config.read_string(run("rclone", "config", "show", backend[:-1]).decode())
    settings = config[backend[:-1]]
    require(settings.get("type") == kind, "Unexpected recovery backend")
    if kind == "sftp":
        require(not settings.get("ssh") and not settings.get("socks_proxy"),
                "Use a directly addressed SFTP host")
        host = settings.get("host")
    else:
        endpoint = settings.get("url") or settings.get("endpoint")
        if not endpoint and kind != "webdav":
            require(expected == "service:" + kind, "Unexpected recovery service")
            return
        require(endpoint, "Missing recovery endpoint")
        address = urlsplit(endpoint if "://" in endpoint else "//" + endpoint)
        host = address.hostname
    require(host and host == expected, "Recovery endpoint does not match its configured host")
    targets = socket.getaddrinfo(host, 0, type=socket.SOCK_DGRAM)
    require(targets, "Recovery host has no addresses")
    for family, socktype, protocol, _, addr in targets:
        ip = ipaddress.ip_address(addr[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        require(not (ip.is_loopback or ip.is_unspecified or ip.is_link_local or ip.is_multicast),
                "Recovery address is not an independent host")
        # A local interface can have a public address. Binding sends no traffic.
        with socket.socket(family, socktype, protocol) as probe:
            try:
                probe.bind(addr)
            except OSError as error:
                require(error.errno == errno.EADDRNOTAVAIL, "Cannot verify recovery address")
            else:
                raise SystemExit("Recovery address belongs to this host")


def main(mode):
    os.umask(0o077)
    if mode == "--stream":
        require(sys.platform == "linux" and not sys.stdout.isatty(), "Use an Atlas SSH pipe")
        stream_backup(sys.argv[2])
        return
    if mode == "--check-spool":
        check_spool()
        return
    remote = os.environ["CLIO_BACKUP_REMOTE"]
    require(re.fullmatch(r"\w[\w.-]*:(?:[\w-][\w.-]*/)*[\w-][\w.-]*", remote),
            "Use a dedicated named rclone destination")
    backend = remote.split(":", 1)[0] + ":"
    types = {row[0]: row[1] for line in run("rclone", "listremotes", "--long").decode().splitlines()
             if len(row := line.split(maxsplit=2)) >= 2}
    require(backend in types, "Unknown rclone destination")
    if os.environ.get("CLIO_PULL_ATLAS") == "1":
        require(sys.platform == "darwin" and types[backend] == "local",
                "Atlas pulls require a Mac recovery volume")
    elif not (types[backend] == "local" and os.environ.get("CLIO_RECOVERY_LOCAL_TEST") == "1"):
        check_endpoint(backend, types[backend])
    remote += "/"
    if mode == "--check-backup":
        newest = generations(remote)[0]
        with tempfile.TemporaryDirectory() as temp:
            download(remote, newest, Path(temp) / "copy.age")
        return
    scratch = Path(os.environ["TMPDIR"])
    require(scratch.is_absolute() and scratch.is_dir(), "Set an absolute private scratch directory")
    expected = int(os.environ["CLIO_SCRATCH_DEVICE"])
    require(scratch.stat().st_dev == expected, "Recovery volume is not mounted")
    with tempfile.TemporaryDirectory(prefix="clio-recovery-", dir=scratch) as temp:
        require(Path(temp).stat().st_dev == expected, "Recovery volume changed")
        if mode == "--backup":
            backup(remote, Path(temp))
        elif mode in ("--drill", "--rotate-backups"):
            drill(remote, generations(remote, allow_stale=mode == "--drill"),
                  Path(temp), mode == "--rotate-backups")
        else:
            raise SystemExit("Unknown recovery operation")


def terminate(signum, frame):
    # Unwind the private directory even if the scheduler stops a running drill.
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGHUP, terminate)
    try:
        main(sys.argv[1])
    except Exception as exc:
        # Some exceptions contain arguments, file names or provider responses.
        sys.exit(f"Recovery operation failed ({type(exc).__name__})")
