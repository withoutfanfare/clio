"""Private helper for clio-healthcheck.sh. Only the backup job opens the source."""

import configparser
import ctypes
import errno
import fcntl
from functools import lru_cache
import hashlib
import ipaddress
import json
import os
import re
import resource
import shutil
import signal
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit


STAMP = "%Y%m%dT%H%M%SZ"
# Direct backends only. Their actual endpoint is checked separately.
OFF_HOST = {"s3", "b2", "sftp", "azureblob", "drive", "dropbox", "onedrive", "webdav"}
SNAPSHOT = re.compile(r"clio-v1-(\d{8}T\d{6}(?:\.\d{6})?Z)-([a-f0-9]{64})\.db\.age")


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def created_at(name):
    stamp = SNAPSHOT.fullmatch(name)[1]
    fmt = "%Y%m%dT%H%M%S.%fZ" if "." in stamp else STAMP
    return datetime.strptime(stamp, fmt).replace(tzinfo=timezone.utc)


@lru_cache(maxsize=1)
def initial_destination(folder):
    # One recovery operation per process. Detect a change between commands too.
    return destination_id(folder)


def destination_id(folder):
    # A missing mount can expose a writable directory on the parent device.
    with destination_handle(folder) as handle:
        return mounted_id(handle)


@contextmanager
def destination_handle(folder):
    require(folder.is_absolute(), "Expected the mounted recovery folder")
    handle = os.open(folder, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        yield handle
    finally:
        os.close(handle)


def mounted_id(handle):
    directory = os.fstat(handle)
    fd = os.open(".clio-recovery-volume", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                 dir_fd=handle)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()
                and not info.st_mode & 0o077 and info.st_dev == directory.st_dev
                and stream.read(32) == b"clio-recovery-v1\n", "Invalid recovery volume marker")
    return directory.st_dev, directory.st_ino, info.st_ino


def run(*command):
    # Neither provider errors nor the configured destination belong in alerts.
    folder = None
    if command[0] == "rclone" and os.getenv("CLIO_PULL_ATLAS") == "1":
        folder = Path(os.environ["CLIO_BACKUP_REMOTE"].split(":", 1)[1])
        require(initial_destination(folder) == destination_id(folder), "Recovery destination changed")
    result = subprocess.run(command, capture_output=True, stdin=subprocess.DEVNULL, timeout=1800)
    if folder is not None:
        require(initial_destination(folder) == destination_id(folder), "Recovery destination changed")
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
    require(schema in {(18, "018_canonical_attention_namespaces"), (19, "019_review_evidence_seek"),
                       (20, "020_working_memory_digests"), (21, "021_review_decisions")},
            "Unsupported Clio schema")
    if schema[0] >= 20:
        db.execute("SELECT namespace, generated_at, fingerprint, model, document_json FROM working_memory_digests LIMIT 1")
        db.execute("SELECT namespace, claimed_at FROM working_memory_digest_runs LIMIT 1")
    if schema[0] >= 21:
        db.execute("SELECT decision_receipt FROM review_queue LIMIT 1")
        db.execute("SELECT source, source_ref, results_json FROM distillation_receipts LIMIT 1")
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


class DamagedCopy(SystemExit):
    """Readback completed successfully but returned different bytes."""


def download(remote, name, target):
    run("rclone", "copyto", "--immutable", remote + name, target)
    if digest(target) != SNAPSHOT.fullmatch(name)[2]:
        raise DamagedCopy("Encrypted copy differs from upload")


def online_copy(live, destination, *, max_bytes=None):
    deadline = time.monotonic() + 600

    def progress(status, remaining, total):
        require(time.monotonic() < deadline, "Online backup timed out")
        if max_bytes is not None:
            require(total * page_size <= max_bytes, "Snapshot exceeded locked memory budget")

    with closing(sqlite3.connect(live.as_uri() + "?mode=ro", uri=True)) as source:
        if max_bytes is not None:
            page_size = source.execute("PRAGMA page_size").fetchone()[0]
            pages = source.execute("PRAGMA page_count").fetchone()[0]
            require(pages * page_size <= max_bytes, "Snapshot exceeds locked memory budget")
            destination.execute(f"PRAGMA page_size={page_size}")
            destination.execute(f"PRAGMA max_page_count={max_bytes // page_size}")
        source.backup(destination, pages=256, progress=progress)


def atlas_route():
    """Pin the SSH stream to the database used by this Mac's shared route."""
    local = os.getenv("CLIO_DB_PATH") or Path.home() / "Library/Application Support/clio/memory.db"
    settings = Path(local).with_name("clio-settings.json")
    route = json.loads(settings.read_bytes())["remote"]
    require(route["host"] == "atlas" and Path(route["db_path"]).is_absolute(),
            "An absolute Atlas database route is required")
    require(os.getenv("CLIO_REMOTE_HOST", "atlas") == "atlas"
            and os.getenv("CLIO_REMOTE_DB_PATH", route["db_path"]) == route["db_path"],
            "Conflicting Atlas overrides")
    return route["host"], route["db_path"]


def pull_snapshot(recipient, output, route=None):
    host, db_path = route or atlas_route()
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    command = ["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
               "-o", "ConnectTimeout=20", host, "python3",
               ".local/bin/clio-recovery.py", "--stream-configured", recipient]
    # A missed timer can fire before networking returns after sleep. Never
    # append a second stream to a partially received encrypted snapshot.
    # All attempts share one deadline, so a late disconnect cannot restart it.
    deadline = time.monotonic() + 1800
    delays = [15, 45, 90]
    while True:
        try:
            subprocess.run(command, input=db_path.encode(), stdout=output,
                           stderr=subprocess.DEVNULL, check=True,
                           timeout=deadline - time.monotonic())
            return
        except subprocess.CalledProcessError as exc:
            if (exc.returncode != 255 or output.tell() or not delays
                    or time.monotonic() + delays[0] >= deadline):
                raise
        delay = delays.pop(0)
        print(f"Atlas SSH unavailable before transfer. Retrying in {delay}s.", flush=True)
        time.sleep(delay)


def lock_snapshot_memory():
    """Pin the dedicated Linux helper's current and future pages until exit."""
    require(sys.platform == "linux" and hasattr(sqlite3.Connection, "serialize"),
            "Linux with SQLite serialisation is required")
    limit, _ = resource.getrlimit(resource.RLIMIT_MEMLOCK)
    # SQLite holds the copy, its serialisation buffer and the Python bytes.
    # Reserve an extra copy for page overhead plus space for the interpreter.
    ceiling = 1024 ** 3
    if limit != resource.RLIM_INFINITY:
        ceiling = min(ceiling, (limit - 128 * 1024 ** 2) // 4)
    require(ceiling > 0, "Insufficient locked memory")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    current, future = 1, 2  # Linux MCL_CURRENT and MCL_FUTURE
    require(ctypes.CDLL(None).mlockall(current | future) == 0, "Cannot lock snapshot memory")
    return ceiling


def swap_active():
    lines = Path("/proc/swaps").read_text().splitlines()
    require(lines and lines[0].startswith("Filename"), "Cannot inspect active swap")
    return len(lines) > 1


def encrypt_snapshot(recipient, plaintext):
    # The helper's memory lock does not survive exec. When swap is active,
    # put the encryptor in its own swap-free cgroup before it reads stdin.
    command = ["age", "--encrypt", "-r", recipient]
    if swap_active():
        command = ["systemd-run", "--user", "--scope", "--quiet", "--collect",
                   "--property=MemorySwapMax=0", sys.executable, "-I", "-B",
                   str(Path(__file__).resolve()), "--encrypt-locked", recipient]
    subprocess.run(command, input=plaintext, timeout=1800, check=True)


def encrypt_locked(recipient):
    require(sys.platform == "linux" and re.fullmatch(r"age1[a-z0-9]+", recipient),
            "Expected a Linux encryption scope and an age recipient")
    scopes = Path("/proc/self/cgroup").read_text().splitlines()
    scope, = [row[4:] for row in scopes if row.startswith("0::/")]
    require(".." not in Path(scope).parts, "Invalid encryption scope")
    maximum = Path("/sys/fs/cgroup") / scope / "memory.swap.max"
    require(maximum.read_text().strip() == "0", "Encryption scope can swap")
    os.execlp("age", "age", "--encrypt", "-r", recipient)


def acquire_snapshot_lock(lock, timeout=300):
    # Leave time for the online copy and encryption inside the 30-minute SSH timeout.
    deadline = time.monotonic() + timeout
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return
        except BlockingIOError:
            require(time.monotonic() < deadline, "Snapshot lock timed out")
            time.sleep(0.25)


def stream_backup(recipient, expected, memory="/dev/shm"):
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    data = Path(os.getenv("XDG_DATA_HOME") or Path.home() / ".local/share")
    live = Path(os.getenv("CLIO_DB_PATH") or data / "clio/memory.db")
    require(live.is_absolute() and expected.is_absolute()
            and live.resolve(strict=True) == expected.resolve(strict=True), "Atlas database route mismatch")
    # A hard stop cannot run finally. Only reclaim our reserved files after
    # obtaining the same kernel lock every writer holds throughout the copy.
    directory = Path(memory) / f"clio-stream-{os.getuid()}"
    directory.mkdir(mode=0o700, exist_ok=True)
    require(not directory.is_symlink() and directory.stat().st_uid == os.getuid()
            and not directory.stat().st_mode & 0o077, "Private snapshot directory required")
    require(directory.resolve() != live.resolve().parent, "The source cannot be in backup scratch")
    with (directory / ".lock").open("a") as lock:
        acquire_snapshot_lock(lock)
        snapshot = directory / "snapshot.db"
        for suffix in ("", "-journal", "-shm", "-wal"):
            (directory / (snapshot.name + suffix)).unlink(missing_ok=True)
        # tmpfs can swap to disk. Its only remaining purpose is the lock
        # and reclaiming any abandoned files from older releases.
        budget = lock_snapshot_memory()
        with closing(sqlite3.connect(":memory:")) as destination:
            destination.execute("PRAGMA temp_store=MEMORY")
            online_copy(live, destination, max_bytes=budget)
            validate_store(destination)
            plaintext = destination.serialize()
        encrypt_snapshot(recipient, plaintext)


def prepare_backup(work, atlas):
    recipient = os.environ["CLIO_BACKUP_RECIPIENT"]
    require(re.fullmatch(r"age1[a-z0-9]+", recipient), "A public age recipient is required")
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    encrypted = work / "encrypted.age"
    if atlas:
        with encrypted.open("xb") as output:
            pull_snapshot(recipient, output, atlas)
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
    return encrypted, name


def prune_quarantine(pending, keep=2):
    """Keep only the newest quarantined copies, so repeated failures cannot fill scratch."""
    old = sorted(pending.glob("*.quarantined"), key=lambda path: path.lstat().st_mtime_ns)
    for path in old[:-keep]:
        path.unlink()


def backup(remote, work):
    # Keep only verified ciphertext in private scratch between attempts. A
    # transient readback failure retries the same object after a restart.
    atlas = atlas_route() if os.getenv("CLIO_PULL_ATLAS") == "1" else None
    route = [remote, os.environ["CLIO_BACKUP_RECIPIENT"], os.getenv("CLIO_PULL_ATLAS"),
             atlas or os.getenv("CLIO_REMOTE_DB_PATH"), os.getenv("CLIO_DB_PATH")]
    key = hashlib.sha256(json.dumps(route).encode()).hexdigest()
    pending = Path(os.environ["TMPDIR"]) / (".clio-upload-" + key)
    pending.mkdir(mode=0o700, exist_ok=True)
    require(not pending.is_symlink() and pending.stat().st_uid == os.getuid()
            and not pending.stat().st_mode & 0o077, "Private upload directory required")
    with (pending / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        copies = list(pending.glob("*.age"))
        require(len(copies) <= 1, "Multiple pending uploads")
        if copies:
            encrypted, = copies
            match = SNAPSHOT.fullmatch(encrypted.name)
            try:
                valid = (match and not encrypted.is_symlink() and encrypted.is_file()
                         and digest(encrypted) == match[2])
                if valid:
                    created_at(encrypted.name)
            except (OSError, ValueError):
                valid = False
            if not valid:
                encrypted.rename(pending / f"invalid-{time.time_ns()}.quarantined")
                prune_quarantine(pending)
                print("Quarantined damaged local ciphertext. Taking a fresh snapshot.")
                copies = []
        for attempt in range(2):
            with tempfile.TemporaryDirectory(dir=work) as directory:
                stage = Path(directory)
                if copies:
                    encrypted, = copies
                    name = encrypted.name
                else:
                    staged, name = prepare_backup(stage, atlas)
                    encrypted = staged.rename(pending / name)
                # A timeout can leave a good object. Only a completed readback
                # can prove a mismatch. Never move or delete remote objects here.
                if not copies or name not in remote_names(remote):
                    run("rclone", "copyto", "--immutable", encrypted, remote + name)
                try:
                    download(remote, name, stage / "readback.age")
                except DamagedCopy:
                    encrypted.rename(encrypted.with_suffix(".quarantined"))
                    prune_quarantine(pending)
                    if attempt:
                        raise
                    print("Damaged remote generation. Retained local ciphertext for inspection.")
                else:
                    encrypted.unlink()
                    print(f"Verified encrypted upload from {SNAPSHOT.fullmatch(name)[1]}")
                    age = time.time() - created_at(name).timestamp()
                    require(age >= -300, "Backup clock incorrect")
                    # A retry verifies the earlier run, never today's scheduled copy.
                    if not copies:
                        require(age <= 36 * 3600, "New backup outside freshness window")
                        return
                copies = []


def remote_names(remote):
    listing = json.loads(run("rclone", "lsjson", "--files-only", "--max-depth", "1", remote))
    # A filename containing a newline is one unrelated object, never two keys.
    snapshots = []
    for item in listing:
        match = SNAPSHOT.fullmatch(item["Path"])
        if match:
            try:
                created_at(item["Path"])
            except ValueError:
                continue
            snapshots.append(item["Path"])
    return sorted(snapshots, key=created_at, reverse=True)


def generations(remote, *, allow_stale=False, selected=None):
    snapshots = remote_names(remote)
    if selected is not None:
        require(selected in snapshots, "Unknown recovery generation")
        snapshots = [selected]
    require(snapshots, "No off-host backup found")
    created = created_at(snapshots[0])
    age = time.time() - created.timestamp()
    require(age >= -300, "Backup clock incorrect")
    if allow_stale:
        label = "Selected" if selected else "Newest"
        print(f"{label} backup age: {max(0, age) / 3600:.1f} hours"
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
    require(not rotate or len(set(names)) == len(names), "Ambiguous recovery generation names")
    # Check both most recent generations before removing any older ones.
    for name in names[:2 if rotate else 1]:
        with tempfile.TemporaryDirectory(dir=work) as directory:
            encrypted = Path(directory) / "copy.age"
            snapshot = Path(directory) / "memory.db"
            download(remote, name, encrypted)
            check_copy(encrypted, snapshot)
            print(f"Drill passed for {SNAPSHOT.fullmatch(name)[1]}")
    if rotate:
        if os.getenv("CLIO_PULL_ATLAS") == "1":
            folder = Path(remote.split(":", 1)[1])
            expected = initial_destination(folder)
            with destination_handle(folder) as handle:
                for name in names[keep:]:
                    require(SNAPSHOT.fullmatch(name), "Invalid recovery generation")
                    require(mounted_id(handle) == expected == destination_id(folder),
                            "Recovery destination changed")
                    os.unlink(name, dir_fd=handle)
                require(destination_id(folder) == expected, "Recovery destination changed")
        else:
            for name in names[keep:]:
                run("rclone", "deletefile", remote + name)
        print(f"Expired {len(names[keep:])} old generation(s)")


def check_spool():
    root = Path(os.environ["CLIO_SPOOL"])
    now = time.time()
    waiting = dead = 0
    faults = set()
    for bucket in ("dead", "processing", "pending"):
        try:
            files = list((root / bucket).iterdir())
        except OSError:
            faults.add("Capture queue unavailable")
            continue
        for file in files:
            if file.suffix != ".json":
                continue
            try:
                if bucket == "dead":
                    dead += 1
                    continue
                if bucket == "processing":
                    if now - file.stat().st_mtime > 1800:
                        faults.add("Expired processing lease")
                    continue
                fd = os.open(file, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
                with os.fdopen(fd, "rb") as stream:
                    if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                        raise ValueError("Expected a regular capture job")
                    limit = 16 * 1024 * 1024
                    payload = stream.read(limit + 1)
                    if len(payload) > limit:
                        raise ValueError("Oversized capture job")
                    job = json.loads(payload)
                created = datetime.fromisoformat(job["created_at"].replace("Z", "+00:00"))
                discovery = job["digest"] is None
                age = now - created.timestamp()
            except FileNotFoundError:
                continue  # moved by a concurrent drain
            except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
                faults.add("Unreadable capture job")
                continue
            # Transcript discovery jobs may wait a day. Never log the payload.
            waiting += int(not discovery)
            if age < -300:
                faults.add("Capture dated in the future")
            if age > (86400 if discovery else 3600):
                faults.add("Stalled capture")
    if dead:
        faults.add(f"Dead capture jobs (dead-lettered): {dead}")
    if waiting >= 25:
        faults.add("Capture backlog")
    if faults:
        # Only fixed labels and counts may enter the healthcheck's alert signature.
        print(". ".join(sorted(faults)))
        raise SystemExit(1)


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


@contextmanager
def workspace(job):
    """Reclaim only this job's abandoned private workspaces under its lock."""
    scratch = Path(os.environ["TMPDIR"])
    expected = int(os.environ["CLIO_SCRATCH_DEVICE"])

    def check(path):
        info = path.lstat()
        if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_dev != expected):
            raise ValueError("Private recovery scratch required")

    if not scratch.is_absolute():
        raise ValueError("Use absolute recovery scratch")
    check(scratch)
    root = scratch / (".clio-" + job + "-scratch")
    root.mkdir(mode=0o700, exist_ok=True)
    check(root)
    with os.fdopen(os.open(root / ".lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600), "r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        prefix = f"clio-{job}-"
        for previous in root.glob(prefix + "*"):
            if not re.fullmatch(re.escape(prefix) + r"[a-z0-9_]{8}", previous.name):
                continue
            check(previous)
            shutil.rmtree(previous)
        with tempfile.TemporaryDirectory(dir=root, prefix=prefix) as directory:
            work = Path(directory)
            if work.stat().st_dev != expected:
                raise ValueError("Recovery volume changed")
            yield work


def main(mode, generation=None):
    os.umask(0o077)
    if mode == "--encrypt-locked":
        encrypt_locked(generation)
        return
    if mode == "--stream-configured":
        require(sys.platform == "linux" and not sys.stdout.isatty(), "Use an Atlas SSH pipe")
        stream_backup(generation, Path(sys.stdin.buffer.read(4097).decode()))
        return
    require(generation is None or mode == "--drill", "Only a drill can select a generation")
    if mode == "--check-spool":
        check_spool()
        return
    with workspace("recovery") as work:
        remote = checked_remote()
        if mode == "--check-backup":
            download(remote, generations(remote)[0], work / "copy.age")
        elif mode == "--backup":
            backup(remote, work)
        elif mode in ("--drill", "--rotate-backups"):
            names = generations(remote, allow_stale=mode == "--drill", selected=generation)
            drill(remote, names, work, mode == "--rotate-backups")
        else:
            raise SystemExit("Unknown recovery operation")


def checked_remote():
    remote = os.environ["CLIO_BACKUP_REMOTE"]
    pull = os.environ.get("CLIO_PULL_ATLAS") == "1"
    path = r"/(?:\.?[\w-][\w. -]*/)*\.?[\w-][\w. -]*" if pull else r"(?:[\w-][\w.-]*/)*[\w-][\w.-]*"
    require(re.fullmatch(r"\w[\w.-]*:" + path, remote),
            "Use a dedicated named rclone destination")
    backend = remote.split(":", 1)[0] + ":"
    types = {row[0]: row[1] for line in run("rclone", "listremotes", "--long").decode().splitlines()
             if len(row := line.split(maxsplit=2)) >= 2}
    require(backend in types, "Unknown rclone destination")
    if pull:
        require(sys.platform == "darwin" and types[backend] == "local",
                "Atlas pulls require a Mac recovery volume")
    elif not (types[backend] == "local" and os.environ.get("CLIO_RECOVERY_LOCAL_TEST") == "1"):
        check_endpoint(backend, types[backend])
    return remote + "/"


def terminate(signum, frame):
    # Unwind the private directory even if the scheduler stops a running drill.
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGHUP, terminate)
    try:
        main(*sys.argv[1:])
    except Exception as exc:
        # Some exceptions contain arguments, file names or provider responses.
        sys.exit(f"Recovery operation failed ({type(exc).__name__})")
