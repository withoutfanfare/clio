#!/usr/bin/env python3
"""Run read-only Memory Health checks from the designated recovery Mac."""
import argparse
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time
from datetime import date, datetime, timezone

HERE = Path(__file__).resolve().parent
REPORTS = Path.home() / "Library/Application Support/Clio/Housekeeping"
MAX_REPORT = 16 * 1024 * 1024

spec = importlib.util.spec_from_file_location("recovery", HERE / "clio-recovery.py")
recovery = importlib.util.module_from_spec(spec)
spec.loader.exec_module(recovery)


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
    recipient = os.environ["CLIO_BACKUP_RECIPIENT"]
    encrypted, database = work / "snapshot.age", work / "snapshot.db"
    with encrypted.open("xb") as destination:
        recovery.pull_snapshot(recipient, destination)
    recovery.check_copy(encrypted, database)
    return database


def read_report(command, timeout=1800):
    """Bound both the time and bytes consumed before loading private JSON."""
    data = bytearray()
    deadline = time.monotonic() + timeout
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        try:
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([child.stdout], [], [], remaining)[0]:
                    raise subprocess.TimeoutExpired(command, timeout)
                chunk = os.read(child.stdout.fileno(), min(65536, MAX_REPORT + 1 - len(data)))
                if not chunk:
                    break
                data.extend(chunk)
                if len(data) > MAX_REPORT:
                    raise ValueError("Report too large for desktop")
            if child.wait(timeout=max(0, deadline - time.monotonic())):
                raise subprocess.CalledProcessError(child.returncode, command)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    return data


def scheduled_cadence(today, latest):
    try:
        with latest.open("rb") as source:
            prior = json.loads(source.read(MAX_REPORT + 1))
        stamp = datetime.fromisoformat(prior["generated_at"].replace("Z", "+00:00"))
        if stamp.tzinfo is None:
            return "quarterly"
        previous = stamp.astimezone(timezone.utc).date()
        if "cadence_date" in prior:
            previous = date.fromisoformat(prior["cadence_date"])
        cadence = due(today, previous)
    except (OSError, ValueError, AttributeError, KeyError, TypeError, OverflowError):
        return "quarterly"
    warnings = prior.get("warnings")
    if not isinstance(warnings, list) or not all(isinstance(w, str) for w in warnings):
        return "quarterly"
    if any(w.startswith("Inventory incomplete") for w in warnings):
        return "quarterly" if cadence == "quarterly" else "monthly"
    return cadence


def preview(cadence, binary, review_limit=None, terra=False, scopes=None, approval=None, *, work=None):
    if cadence == "working-set" and (review_limit or terra or scopes or approval):
        raise ValueError("Working memory previews are local only")
    expected = int(os.environ["CLIO_SCRATCH_DEVICE"])
    command = [binary, "--json", "--db-path", work / "snapshot.db",
               "housekeeping", "preview", "--cadence", cadence]
    if cadence == "working-set":
        command = [binary, "--local", "--json", "--db-path", work / "snapshot.db",
                   "housekeeping", "working-set"]
    elif cadence != "weekly":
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
        if approval:
            command += ["--approve-review", approval]
    if work.stat().st_dev != expected:
        raise ValueError("Recovery volume changed during inventory")
    snapshot(work)
    data = read_report(command)
    report = json.loads(data)
    if cadence == "working-set":
        if (not isinstance(report, dict) or report.get("preview_only") is not True
                or report.get("cap") != 50 or not isinstance(report.get("projects"), list)):
            raise ValueError("Invalid working set")
        return data, report
    if (not isinstance(report, dict) or type(report.get("scanned")) is not int
            or report["scanned"] < 1 or report.get("cadence") != cadence
            or type(report.get("namespaces")) is not int
            or not isinstance(report.get("findings"), list)
            or not isinstance(report.get("warnings"), list)
            or not all(isinstance(w, str) for w in report["warnings"])
            or not isinstance(report.get("generated_at"), str)
            or datetime.fromisoformat(report["generated_at"].replace("Z", "+00:00")).tzinfo is None):
        raise ValueError("Invalid report")
    return data, report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--scheduled", action="store_true")
    action.add_argument("--historical", action="store_true")
    action.add_argument("--working-set", action="store_true",
                        help="Preview the 50-memory limit separately from scheduled reports")
    parser.add_argument("--binary", type=Path, default=HERE / "clio")
    parser.add_argument("--review-limit", type=int)
    parser.add_argument("--review-namespace", action="append")
    parser.add_argument("--terra", action="store_true")
    parser.add_argument("--approve-review")
    args = parser.parse_args()
    if args.review_limit is not None and (not args.historical or not 1 <= args.review_limit <= 100):
        parser.error("Use --review-limit 1–100 for a manual historical preview only")
    if bool(args.review_namespace) != bool(args.review_limit):
        parser.error("Use --review-namespace with --review-limit")
    if (args.terra or args.approve_review is not None) and not args.review_limit:
        parser.error("Review options require --review-limit")
    os.umask(0o077)
    REPORTS.mkdir(mode=0o700, parents=True, exist_ok=True)
    if REPORTS.is_symlink() or REPORTS.stat().st_mode & 0o077 or REPORTS.stat().st_uid != os.getuid():
        raise ValueError("Use a private report directory")
    with (REPORTS / "preview.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with recovery.workspace("health") as work:
            run_preview(args, work)


def run_preview(args, work):
    now = datetime.now(timezone.utc)
    if args.working_set:
        data, report = preview("working-set", args.binary, work=work)
        name = now.strftime("working-set-%Y%m%dT%H%M%SZ")
        publish(name + ".json", data)
        subprocess.run([sys.executable, "-B", HERE / "working-memory-report.py",
                        REPORTS / (name + ".json"), REPORTS / (name + ".html")], check=True)
        print(f"{name} preview only. {len(report['projects'])} projects. No changes applied.")
        return
    cadence = "historical"
    latest = REPORTS / "latest.json"
    if args.scheduled:
        cadence = scheduled_cadence(now.date(), latest)
        if not cadence:
            print("No housekeeping due")
            return
    data, report = preview(cadence, args.binary, args.review_limit, args.terra,
                           args.review_namespace, args.approve_review, work=work)
    # The scan may have crossed a calendar boundary after selecting its scope.
    report["cadence_date"] = now.date().isoformat()
    data = json.dumps(report, ensure_ascii=False, separators=(",", ":")).encode()
    if len(data) > MAX_REPORT:
        raise ValueError("Report too large for desktop")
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
