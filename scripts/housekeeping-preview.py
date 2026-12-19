#!/usr/bin/env python3
"""Run read-only Memory Health checks from the designated recovery Mac."""
import argparse
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
from datetime import datetime, timezone

HERE = Path(__file__).resolve().parent
REPORTS = Path.home() / "Library/Application Support/Clio/Housekeeping"


def due(today, previous):
    """One run covers all lesser intervals. Missed jobs catch up at login."""
    if previous is None:
        return "quarterly"
    if previous > today:
        raise ValueError("Unexpected future preview date")
    if (today.year, (today.month - 1) // 3) != (previous.year, (previous.month - 1) // 3):
        return "quarterly"
    if today.month != previous.month:
        return "monthly"
    if today.isocalendar()[:2] != previous.isocalendar()[:2]:
        return "weekly"
    return None


def publish(name, data):
    """Publish only a complete private file, preserving the last good report on failure."""
    with tempfile.NamedTemporaryFile(dir=REPORTS, delete=False) as out:
        temp = Path(out.name)
        try:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
            os.replace(temp, REPORTS / name)
        finally:
            temp.unlink(missing_ok=True)


def snapshot(work):
    # Reuse the recovery drill's key custody, integrity and schema checks.
    spec = importlib.util.spec_from_file_location("recovery", HERE / "clio-recovery.py")
    recovery = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(recovery)
    recipient = os.environ["CLIO_BACKUP_RECIPIENT"]
    recovery.require(re.fullmatch(r"age1[a-z0-9]+", recipient), "Invalid recipient")
    encrypted, database = work / "snapshot.age", work / "snapshot.db"
    with encrypted.open("xb") as destination:
        subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
                        "-o", "ConnectTimeout=20", "atlas", "python3",
                        ".local/bin/clio-recovery.py", "--stream", recipient],
                       stdin=subprocess.DEVNULL, stdout=destination, stderr=subprocess.DEVNULL,
                       check=True, timeout=1800)
    recovery.check_copy(encrypted, database)
    return database


def preview(cadence, binary, review_limit=None, terra=False, scopes=None):
    scratch = Path(os.environ["TMPDIR"])
    expected = int(os.environ["CLIO_SCRATCH_DEVICE"])
    if (not scratch.is_absolute() or not scratch.is_dir() or scratch.stat().st_mode & 0o077
            or scratch.stat().st_dev != expected):
        raise ValueError("Recovery scratch storage unavailable")
    with tempfile.TemporaryDirectory(prefix="clio-health-", dir=scratch) as directory:
        work = Path(directory)
        if work.stat().st_dev != expected:
            raise ValueError("Recovery volume changed")
        command = [binary, "--json", "--db-path", work / "snapshot.db",
                   "housekeeping", "preview", "--cadence", cadence]
        if cadence != "weekly":
            inventory = work / "inventory.json"
            with inventory.open("xb") as output:
                subprocess.run([sys.executable, "-B", HERE / "housekeeping-inventory.py"],
                               stdout=output, check=True, timeout=300)
            command += ["--inventory", inventory]
        if review_limit:
            command += ["--review-limit", str(review_limit)]
            for scope in scopes:
                command += ["--review-namespace", scope]
            if terra:
                command += ["--terra"]
        if work.stat().st_dev != expected:
            raise ValueError("Recovery volume changed during inventory")
        snapshot(work)
        result = subprocess.run(command, capture_output=True, timeout=1800, check=True)
        if len(result.stdout) > 16 * 1024 * 1024:
            raise ValueError("Report too large for desktop")
        report = json.loads(result.stdout)
        if (not isinstance(report, dict) or type(report.get("scanned")) is not int
                or report["scanned"] < 1 or report.get("cadence") != cadence
                or type(report.get("namespaces")) is not int
                or not isinstance(report.get("findings"), list)
                or not isinstance(report.get("warnings"), list)
                or not isinstance(report.get("generated_at"), str)
                or datetime.fromisoformat(report["generated_at"].replace("Z", "+00:00")).tzinfo is None):
            raise ValueError("Invalid report")
    return result.stdout, report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--scheduled", action="store_true")
    action.add_argument("--historical", action="store_true")
    parser.add_argument("--binary", type=Path, default=HERE / "clio")
    parser.add_argument("--review-limit", type=int)
    parser.add_argument("--review-namespace", action="append")
    parser.add_argument("--terra", action="store_true")
    args = parser.parse_args()
    if args.review_limit is not None and (args.scheduled or not 1 <= args.review_limit <= 100):
        parser.error("Use --review-limit 1–100 for a manual historical preview only")
    if bool(args.review_namespace) != bool(args.review_limit):
        parser.error("Use --review-namespace with --review-limit")
    if args.terra and not args.review_limit:
        parser.error("--terra requires --review-limit")
    os.umask(0o077)
    REPORTS.mkdir(mode=0o700, parents=True, exist_ok=True)
    if REPORTS.is_symlink() or REPORTS.stat().st_mode & 0o077 or REPORTS.stat().st_uid != os.getuid():
        raise ValueError("Use a private report directory")
    with (REPORTS / "preview.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        now = datetime.now(timezone.utc)
        cadence = "historical"
        latest = REPORTS / "latest.json"
        if args.scheduled:
            last = None
            if latest.is_file():
                prior = json.loads(latest.read_bytes())
                timestamp = prior["generated_at"]
                last = datetime.fromisoformat(timestamp.replace("Z", "+00:00")).date()
            cadence = due(now.date(), last)
            if latest.is_file() and any(w.startswith("Inventory incomplete") for w in prior["warnings"]):
                cadence = cadence if cadence == "quarterly" else "monthly"
            if not cadence:
                print("No housekeeping due")
                return
        data, report = preview(cadence, args.binary, args.review_limit, args.terra, args.review_namespace)
        name = now.strftime("historical-%Y%m%dT%H%M%SZ") if args.historical else cadence
        publish(name + ".json", data)
        publish("latest.json", data)
        print(f"{name} preview only. {report['scanned']} memories, "
              f"{len(report['findings'])} proposals, {len(report['warnings'])} warnings.")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        main()
    except Exception as error:
        # Never copy SSH arguments, input text or a provider response into logs.
        sys.exit(f"Housekeeping preview failed ({type(error).__name__}). Check the recovery environment, inventory and CLI.")
