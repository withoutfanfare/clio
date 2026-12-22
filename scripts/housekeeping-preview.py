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
import stat
import subprocess
import sys
import tempfile
import time
from datetime import date, datetime, timezone

HERE = Path(__file__).resolve().parent
REPORTS = Path.home() / "Library/Application Support/Clio/Housekeeping"
MAX_REPORT = 16 * 1024 * 1024
# Working memory exports are read only by the offline page, never the desktop.
MAX_WORKING_SET = 512 * 1024 * 1024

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


def read_report(command, timeout=1800, limit=None):
    """Bound both the time and bytes consumed before loading private JSON."""
    limit = limit or MAX_REPORT
    data = bytearray()
    deadline = time.monotonic() + timeout
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        try:
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([child.stdout], [], [], remaining)[0]:
                    raise subprocess.TimeoutExpired(command, timeout)
                chunk = os.read(child.stdout.fileno(), min(65536, limit + 1 - len(data)))
                if not chunk:
                    break
                data.extend(chunk)
                if len(data) > limit:
                    raise ValueError("Report too large for this export")
            if child.wait(timeout=max(0, deadline - time.monotonic())):
                raise subprocess.CalledProcessError(child.returncode, command, output=bytes(data))
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
    return data


def valid_finding(finding):
    if (not isinstance(finding, dict) or not isinstance(finding.get("records"), list)
            or not all(isinstance(finding.get(k), str) for k in ("category", "namespace", "reason", "proposal"))
            or not isinstance(finding.get("advice"), (str, type(None)))):
        return False
    for record in finding["records"]:
        if (not isinstance(record, dict) or type(record.get("importance")) is not int
                or type(record.get("open")) is not bool
                or type(record.get("provider_eligible", False)) is not bool
                or not all(isinstance(record.get(k), str) for k in
                           ("id", "title", "excerpt", "kind", "updated_at", "source"))):
            return False
    return True


def validate_report(report):
    if (not isinstance(report, dict) or type(report.get("scanned")) is not int
            or report["scanned"] < 1 or report.get("cadence") not in ("weekly", "monthly", "quarterly", "historical")
            or type(report.get("namespaces")) is not int or report["namespaces"] < 0
            or not isinstance(report.get("findings"), list) or not all(map(valid_finding, report["findings"]))
            or not isinstance(report.get("warnings"), list)
            or not all(isinstance(w, str) for w in report["warnings"])
            or not isinstance(report.get("generated_at"), str)
            or datetime.fromisoformat(report["generated_at"].replace("Z", "+00:00")).tzinfo is None):
        raise ValueError("Invalid report")


def scheduled_cadence(today, latest):
    try:
        # Never wait on a pipe or device in place of the report.
        with os.fdopen(os.open(latest, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                return "quarterly"
            data = source.read(MAX_REPORT + 1)
            if len(data) > MAX_REPORT:
                return "quarterly"
            prior = json.loads(data)
        validate_report(prior)
        stamp = datetime.fromisoformat(prior["generated_at"].replace("Z", "+00:00"))
        previous = stamp.astimezone(timezone.utc).date()
        if "cadence_date" in prior:
            previous = date.fromisoformat(prior["cadence_date"])
        cadence = due(today, previous)
    except (OSError, ValueError, AttributeError, KeyError, TypeError, OverflowError, RecursionError):
        return "quarterly"
    if any(w.startswith("Inventory incomplete") for w in prior["warnings"]):
        return "quarterly" if cadence == "quarterly" else "monthly"
    return cadence


def scratch_output(work, name, expected):
    directory = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(directory)
        if info.st_dev != expected or info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o700:
            raise ValueError("Recovery volume changed before inventory")
        return os.open(name, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW,
                       0o600, dir_fd=directory)
    finally:
        os.close(directory)


def stage_resume(path, cursor, work):
    """Read once and pin the checked bytes for the CLI before taking a snapshot."""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_nlink != 1):
            raise ValueError("Use the private review progress file")
        data = source.read(64 * 1024 + 1)
    if len(data) > 64 * 1024:
        raise ValueError("Review progress too large")
    report = json.loads(data)
    if (not isinstance(report, dict) or not isinstance(report.get("pairs"), list)
            or not 1 <= len(report["pairs"]) <= 100 or report.get("resume_review") != cursor):
        raise ValueError("Resume cursor does not match partial report")
    target = work / "resume.json"
    fd = scratch_output(work, target.name, int(os.environ["CLIO_SCRATCH_DEVICE"]))
    with os.fdopen(fd, "wb") as output:
        output.write(data)
    return target


def preview(cadence, binary, review_limit=None, terra=False, scopes=None, approval=None, resume=None,
            resume_from=None, *, work=None):
    if (resume is None) != (resume_from is None):
        raise ValueError("Provide both resume options")
    if resume is not None:
        if (not resume.strip() or not approval or not approval.strip() or cadence != "historical"
                or not review_limit or not str(resume_from).strip()):
            raise ValueError("Invalid review continuation")
        resume_from = stage_resume(resume_from, resume, work)
    if cadence == "working-set" and (review_limit or terra or scopes or approval or resume):
        raise ValueError("Working memory previews are local only")
    expected = int(os.environ["CLIO_SCRATCH_DEVICE"])
    command = [binary, "--json", "--db-path", work / "snapshot.db",
               "housekeeping", "preview", "--cadence", cadence]
    if cadence == "working-set":
        command = [binary, "--local", "--json", "--db-path", work / "snapshot.db",
                   "housekeeping", "working-set"]
    elif cadence != "weekly":
        inventory = work / "inventory.json"
        fd = scratch_output(work, inventory.name, expected)
        with os.fdopen(fd, "wb") as output:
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
            command += ["--approve-review", approval, "--progress-dir", REPORTS]
        if resume:
            command += ["--resume-review", resume, "--resume-from", resume_from]
    if work.stat().st_dev != expected:
        raise ValueError("Recovery volume changed during inventory")
    snapshot(work)
    try:
        data = read_report(command, limit=MAX_WORKING_SET if cadence == "working-set" else None)
    except subprocess.CalledProcessError as error:
        if not (cadence == "historical" and approval and error.returncode == 1 and error.output):
            raise
        data = error.output
        if not json.loads(data).get("resume_review"):
            raise
    report = json.loads(data)
    if cadence == "working-set":
        if (not isinstance(report, dict) or report.get("preview_only") is not True
                or report.get("cap") != 50 or not isinstance(report.get("projects"), list)):
            raise ValueError("Invalid working set")
        return data, report
    validate_report(report)
    if report["cadence"] != cadence:
        raise ValueError("Unexpected report cadence")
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
    parser.add_argument("--resume-review")
    parser.add_argument("--resume-from")
    args = parser.parse_args()
    if args.review_limit is not None and (not args.historical or not 1 <= args.review_limit <= 100):
        parser.error("Use --review-limit 1–100 for a manual historical preview only")
    if bool(args.review_namespace) != bool(args.review_limit):
        parser.error("Use --review-namespace with --review-limit")
    if (args.terra or args.approve_review is not None) and not args.review_limit:
        parser.error("Review options require --review-limit")
    if (args.resume_review is None) != (args.resume_from is None):
        parser.error("Provide --resume-review and --resume-from together")
    if args.resume_from is not None and not args.resume_from.strip():
        parser.error("--resume-from needs the review progress file")
    if args.resume_review is not None and not args.resume_review.strip():
        parser.error("--resume-review needs the value from the review progress file")
    if args.resume_review is not None and not (args.approve_review or "").strip():
        parser.error("--resume-review requires --approve-review")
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
        name = now.strftime("working-set-%Y%m%dT%H%M%S%fZ")
        # Build both on the report volume before exposing either name.
        # Hard links prevent a timestamp collision overwriting another pair.
        with tempfile.TemporaryDirectory(dir=REPORTS, prefix=".working-set-") as staging:
            source = Path(staging) / "preview.json"
            page = Path(staging) / "preview.html"
            with os.fdopen(os.open(source, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o600), "wb") as out:
                out.write(data)
                out.flush()
                os.fsync(out.fileno())
            subprocess.run([sys.executable, "-B", HERE / "working-memory-report.py",
                            source, page], check=True)
            published = REPORTS / (name + ".json")
            os.link(source, published)
            try:
                os.link(page, REPORTS / (name + ".html"))
            except BaseException:
                published.unlink(missing_ok=True)
                raise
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
                           args.review_namespace, args.approve_review, args.resume_review, args.resume_from, work=work)
    # The scan may have crossed a calendar boundary after selecting its scope.
    report["cadence_date"] = now.date().isoformat()
    data = json.dumps(report, ensure_ascii=False, separators=(",", ":")).encode()
    if len(data) > MAX_REPORT:
        raise ValueError("Report too large for desktop")
    name = now.strftime("historical-%Y%m%dT%H%M%SZ") if args.historical else cadence
    if report.get("resume_review"):
        if not (args.historical and args.approve_review):
            raise ValueError("Unexpected incomplete review")
        partial = now.strftime("historical-%Y%m%dT%H%M%S%fZ-partial.json")
        publish(partial, data)
        sys.exit(f"Paid review incomplete. Full report in {partial}. Retry using the newest matching review-*.json and its resume_review value.")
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
