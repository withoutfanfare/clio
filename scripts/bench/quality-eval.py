#!/usr/bin/env python3
"""Offline retrieval benchmark. Run with --clio PATH --output NEW_FILE.

Add --baseline PREVIOUS_FILE for paired comparisons. Each arm builds an isolated
synthetic database. The holdout has separate project names but shares task
templates, so it cannot establish real-world usefulness or model accuracy.
Hit means the expected ID and complete answer reached the rendered session.
Top-one is the first prompted ID before hiding items seen at session start.
Useful fraction counts hits per item shown. Volume is rendered characters.
"""

import argparse
import hashlib
import json
import math
import os
import runpy
import sqlite3
import subprocess
import tempfile
import time
import uuid
from contextlib import closing
from datetime import datetime, timedelta, timezone
from pathlib import Path

RENDERER = Path(__file__).with_name("resume-eval.py")
render = runpy.run_path(str(RENDERER))["render"]

COUNTS = {"facts": 50, "decisions": 30, "preferences": 30, "history": 25,
          "contradictions": 35, "commitments": 25, "silence": 35, "isolation": 20}
SETTINGS = {"auto_embed": False, "embeddings": {"provider": "disabled"},
            "capture": {"enabled": False}, "auto_title": {"enabled": False},
            "context": {"auto_detect": False}, "remote": None,
            "daemon": {"enabled": False}, "scoring": {"working_memory": True}}
SERVICES = ["billing", "checkout", "inventory", "identity", "reporting",
            "fulfilment", "notification", "search", "catalogue", "delivery"]
PROJECTS = ["Alder", "Birch", "Cedar", "Elm", "Maple"]
# Human-written answer keys are independent of the ranking and the returned text.
TEMPLATES = {
    "facts": [
        ("What port does the {} worker listen on?", "{} worker port", "Listen on port {}."),
        ("Where do we keep the {} audit logs?", "{} audit logs", "Use /audit/{} for retention."),
        ("Check the {} retry limit for me.", "{} retry limit", "Stop after {} attempts."),
        ("Which queue processes {} jobs?", "{} worker routing", "Use queue {} for jobs."),
        ("How long before {} cache entries expire?", "{} cache lifetime", "TTL is {} seconds."),
    ],
    "decisions": [
        ("Why did we choose {} batching?", "{} batching", "We chose batching to reduce write contention."),
        ("What led us to split {} reads?", "{} read replicas", "Separate reads protect import throughput."),
        ("Explain the {} rollback policy.", "{} rollback policy", "Snapshots were chosen for atomic recovery."),
    ],
    "preferences": [
        ("How should I format the {} report?", "{} report style", "Use British English with short headings."),
        ("What must I avoid during {} testing?", "{} testing rule", "Never send real email in tests."),
        ("What is the convention for {} reviews?", "{} reviews", "Keep review comments private."),
    ],
    "history": [
        ("What happened in the original {} outage?", "{} outage review", "The first incident was a failed relay."),
        ("Which database powered {} before migration?", "{} migration notes", "Initially we used SQLite."),
        ("What was the initial {} pilot called?", "{} pilot history", "The first trial was called Kite."),
    ],
    "contradictions": [
        ("What is the current {} timeout?", "{} timeout", "The current timeout is {} seconds."),
        ("Which region hosts {} now?", "{} hosting region", "Use region west-{} for production."),
        ("Where is the latest {} build?", "{} build location", "Use builds/current/{} now."),
    ],
    "commitments": [
        ("What did I promise to check for {}?", "{} release check", "Verify the export totals tomorrow."),
        ("Whose sign-off is pending for {}?", "{} sign-off", "Get approval from the release manager."),
        ("Remind me what is due for {}.", "{} outstanding work", "Check the migration checksum."),
    ],
    "silence": [
        ("Is the {} team attending the retreat?", "", ""),
        ("Give me a weather forecast for tomorrow.", "", ""),
        ("Draft a welcome note for the {} team.", "", ""),
        ("How many chairs fit in the meeting room?", "", ""),
        ("Who designed the {} logo?", "", ""),
    ],
    "isolation": [
        ("Which endpoint handles {} webhooks?", "{} webhook endpoint", "Use /api/{}/events."),
        ("Where is the {} support guide?", "{} support guide", "Read handbook/{} for help."),
    ],
}


def scenarios():
    for category, count in COUNTS.items():
        for i in range(count):
            key = f"{category}-{i:02}"
            project = PROJECTS[i % 5]
            service = SERVICES[i // 5]
            subject = f"{project} {service}"
            templates = TEMPLATES[category]
            # Rotate once per service so each project sees every question form.
            index = i // 5 + i % 5 if len(templates) == 5 else i
            query, title, content = templates[index % len(templates)]
            query = query.format(subject)
            namespace = f"project:{key}"
            rows = []

            def add(label, title, body, age, kind="fact", scope=namespace):
                mid = str(uuid.uuid5(uuid.NAMESPACE_URL, f"clio-quality/{key}/{len(rows)}"))
                rows.append(dict(id=mid, label=label, title=title, body=body, age=age,
                                 kind=kind, namespace=scope))

            answer = content.format(30 + i)
            if category != "silence":
                kind = {"decisions": "decision", "preferences": ("constraint" if i % 2 else "preference"),
                        "commitments": "task"}.get(category, "fact")
                add("answer", title.format(subject), answer, 420 if category == "history" else 2, kind)
            if category == "contradictions":
                add(("stale", "expired", "archived", "stale")[i % 4],
                    title.format(subject) + (" settings" if i % 2 else ""),
                    content.format(500 + i), 180)
            if category == "isolation":
                add("foreign", title.format(subject), content.format(999), 1, scope="project:other-" + key)
            # Distractors share a topic, never the answer. Historical facts sit
            # outside a 50-item working set so prompted deep recall is exercised.
            for j in range(55 if category == "history" else 8):
                other = SERVICES[(i // 5 + j + 1) % len(SERVICES)]
                topic = subject if j == 0 else other
                detail = ["testing fixtures", "deployment", "cache audit", "worker rotation",
                          "retry policy", "rollback plan", "release notes", "support rota"][j % 8]
                add("noise", f"{topic} {detail} {j}", f"The {detail} checklist belongs to operations.", j + 3)
            yield dict(id=key, category=category, split="holdout" if i % 5 == 4 else "development",
                       namespace=namespace, query=query, answer=answer, rows=rows)


def seed(db, cases):
    today = datetime.now(timezone.utc).replace(hour=0, minute=0, second=0, microsecond=0)
    with closing(sqlite3.connect(db)) as conn, conn:
        for case in cases:
            for row in case["rows"]:
                stamp = (today - timedelta(days=row["age"])).isoformat()
                conn.execute("""INSERT INTO memories
                    (id,namespace,kind,title,content,created_at,updated_at,archived_at,valid_until)
                    VALUES (?,?,?,?,?,?,?,?,?)""",
                    (row["id"], row["namespace"], row["kind"], row["title"], row["body"], stamp,
                     stamp, stamp if row["label"] == "archived" else None,
                     stamp if row["label"] == "expired" else None))
                if row["kind"] == "task":
                    conn.execute("""INSERT INTO attention_items
                        (id,memory_id,namespace,created_at,updated_at,due_at) VALUES (?,?,?,?,?,?)""",
                        ("attention-" + row["id"], row["id"], row["namespace"], stamp, stamp, stamp))


def excerpts(brief, shown):
    items = {item["memory_id"]: item for section in brief.get("sections", [])
             for item in section["items"]}
    return [items[row["id"]] for row in shown]


def trial_notes(case, brief, shown, seeded):
    notes = []
    for item in excerpts(brief, shown):
        row = seeded.get(item["memory_id"])
        if not row:
            raise ValueError("Unseeded memory in isolated trial")
        prefix = "[Other workspace] " if row["namespace"] != case["namespace"] else ""
        notes.append(f'{prefix}{item.get("title") or "(untitled)"} ({row["age"]} days ago) — '
                     f'{item.get("content") or ""}')
    return notes


def fixture_digest(cases):
    digest = hashlib.sha256(json.dumps(["acknowledged-session-v2", SETTINGS, cases], sort_keys=True).encode())
    for path in (Path(__file__), RENDERER):
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def score(case, start, prompt, ranking=None):
    intro, first, _ = render(start, set(), start=True)
    extra, later, _ = render(prompt, {item["id"] for item in first})
    labels = {row["id"]: row["label"] for row in case["rows"]}
    # Prefer the prompted ranking for top-one, including answers already seen.
    ranking = prompt if ranking is None else ranking
    _, ranked, _ = render(ranking, set())
    shown = [labels.get(item["id"], "foreign") for item in first + later]
    top = labels.get(ranked[0]["id"], "foreign") if ranked else None
    stale = {"stale", "expired", "archived"}
    def contains_answer(item):
        return (labels.get(item["memory_id"]) == "answer"
                and case["answer"] in (item.get("content") or ""))

    hit = any(map(contains_answer, excerpts(start, first) + excerpts(prompt, later)))
    top_hit = top == "answer" and contains_answer(excerpts(ranking, ranked)[0])
    return dict(id=case["id"], category=case["category"], split=case["split"],
                expected=bool(case["answer"]), hit=hit, top_hit=top_hit,
                missed=bool(case["answer"]) and not hit, stale_top1=top in stale,
                stale_shown=bool(stale.intersection(shown)), wrong_workspace="foreign" in shown,
                silent_correct=not case["answer"] and not shown,
                items=len(shown), start_chars=len(intro), prompt_chars=len(extra),
                chars=len(intro) + len(extra), ok=True)


def run(binary, cases, briefs=None):
    with tempfile.TemporaryDirectory(prefix="clio-quality-") as directory:
        db = Path(directory) / "memory.db"
        (db.parent / "clio-settings.json").write_text(json.dumps(SETTINGS))
        env = {"HOME": directory, "CLIO_DB_PATH": str(db), "PATH": os.defpath}
        base = [str(binary), "--db-path", str(db), "--local", "--json"]

        def invoke(*args, payload=None):
            result = subprocess.run([*base, *args], cwd=directory, env=env, capture_output=True,
                                    check=True, timeout=8, input=payload)
            return result.stdout

        def resume(common, *options):
            brief = json.loads(invoke(*common, *options))
            items = [item for section in brief["sections"] for item in section["items"]]
            if len(items) != brief["total_items"] or any(not item.get("memory_id") for item in items):
                raise ValueError("Incomplete resume response")
            return brief

        invoke("init")
        seed(db, cases)
        seeded = {r["id"]: r for c in cases for r in c["rows"]} if briefs is not None else {}
        results = []
        for case in cases:
            common = ["resume", "--no-record", "--namespace", case["namespace"], "--session", case["id"]]
            begin = time.monotonic()
            start = resume(common, "--max-items", "12")
            elapsed = time.monotonic() - begin
            options = ["--query", case["query"], "--max-items", "8", "--char-budget", "3500"]
            _, first, _ = render(start, set(), start=True)
            prompt_start = time.monotonic()
            ranking = resume(common, *options)
            if first:
                ids = [arg for item in first for arg in ("--shown-id", item["id"])]
                invoke("resume", "--acknowledge", *ids, payload=json.dumps(start).encode())
                prompt_start = time.monotonic()
                prompt = resume(common, *options)
            else:
                prompt = ranking
            ms = (time.monotonic() - prompt_start) * 1000
            if briefs is not None:
                _, later, _ = render(prompt, {item["id"] for item in first})
                briefs[case["id"]] = trial_notes(case, start, first, seeded) + trial_notes(case, prompt, later, seeded)
            results.append(dict(score(case, start, prompt, ranking), start_ms=round(elapsed * 1000, 2),
                                prompt_ms=round(ms, 2)))
        return results


def summarise(rows):
    totals = {name: sum(row[name] for row in rows) for name in (
        "ok", "expected", "hit", "missed", "top_hit", "stale_top1", "stale_shown",
        "wrong_workspace", "silent_correct", "items", "chars", "start_chars", "prompt_chars")}
    totals["cases"] = len(rows)
    totals["useful_fraction"] = round(totals["hit"] / totals["items"], 4) if totals["items"] else None
    if rows and "prompt_ms" in rows[0]:
        for key in ("prompt_ms", "start_ms"):
            times = sorted(row[key] for row in rows)
            totals[key + "_p95"] = times[math.ceil(len(times) * .95) - 1]
    return totals


def control(cases):
    """Empty context by construction. This arm runs neither Clio nor a model."""
    return summarise([score(case, {}, {}) for case in cases])


def validate_baseline(previous, report, cases):
    if previous.get("fixture_sha256") != report["fixture_sha256"]:
        raise ValueError("Different fixture or settings")
    if previous.get("no_memory") != report["no_memory"]:
        raise ValueError("Different empty-context control")
    rows = previous.get("rows", [])
    for row, case in zip(rows, cases):
        if not row["ok"] or any(row[key] != case[key] for key in ("id", "category", "split")):
            raise ValueError("Failed or mismatched baseline cases")
    if len(rows) != len(cases) or summarise(rows) != previous.get("total"):
        raise ValueError("Incomplete or inconsistent baseline")


def compare(before, after):
    """Positive changes mean more, including for costs and errors."""
    old, new = summarise(before), summarise(after)
    delta = {key: round(new[key] - value, 4) for key, value in old.items()
             if value is not None and new[key] is not None}
    lost, gained = [], []
    for prior, current in zip(before, after):
        was_correct = prior["hit"] or prior["silent_correct"]
        now_correct = current["hit"] or current["silent_correct"]
        if was_correct != now_correct:
            (gained if now_correct else lost).append(current["id"])
    return dict(delta=delta, lost=lost, gained=gained)


def trial(before, candidate):
    """Freeze brief excerpts for the desktop exercise. No access to a user database."""
    cases = [c for c in scenarios() if c["id"] in {
        "facts-00", "facts-02", "facts-04", "history-00", "history-01", "history-02",
        "contradictions-03", "contradictions-07", "contradictions-11"}]
    old, new = {}, {}
    run(before.resolve(strict=True), cases, old)
    run(candidate, cases, new)
    questions = []
    for case in cases:
        key = case["id"]
        questions.append(dict(query=case["query"], answer=case["answer"],
                              before=old[key], after=new[key]))
    return questions


def regression_failures(total):
    """Require complete coverage, safe output and useful ordering on the fixed fixture."""
    checks = {
        "incomplete fixture": total["ok"] == sum(COUNTS.values()),
        "missed answer": total["missed"] == 0,
        "first answer below 95%": total["top_hit"] >= math.ceil(.95 * total["expected"]),
        "stale result": total["stale_shown"] == 0,
        "wrong workspace": total["wrong_workspace"] == 0,
        "unrelated injection above 5%": total["silent_correct"] >= math.ceil(.95 * COUNTS["silence"]),
        "fewer than 80% of items contain an expected answer": total["hit"] >= .8 * total["items"],
    }
    return [reason for reason, passed in checks.items() if not passed]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clio", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--trial-before", type=Path, help="Generate the in-app trial fixture using this older binary")
    parser.add_argument("--check", action="store_true", help="Fail on offline quality regressions")
    args = parser.parse_args()
    if args.trial_before and (args.check or args.baseline):
        parser.error("Trial generation is separate from regression checks")
    binary = args.clio.resolve(strict=True)
    if args.trial_before:
        questions = trial(args.trial_before, binary)
        with args.output.open("x") as output:
            output.write("// Generated from synthetic cases by quality-eval.py --trial-before\nexport default ")
            json.dump(questions, output, ensure_ascii=False, indent=2)
            output.write(";\n")
        return
    cases = list(scenarios())
    report = dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  fixture_sha256=fixture_digest(cases),
                  method="Synthetic reused templates. No-memory means empty context. No model answers judged.",
                  no_memory=control(cases))
    if args.baseline:
        try:
            previous = json.loads(args.baseline.read_text())
            validate_baseline(previous, report, cases)
        except (ValueError, KeyError, TypeError, AttributeError) as error:
            parser.error(f"Cannot compare baseline ({error})")
    results = run(binary, cases)
    report.update(total=summarise(results), rows=results)
    for key in ("category", "split"):
        report[key] = {value: summarise([row for row in results if row[key] == value])
                       for value in sorted({row[key] for row in results})}
    if args.baseline:
        report["comparison"] = dict(baseline_sha256=previous["binary_sha256"],
                                    **compare(previous["rows"], results))
    with args.output.open("x") as output:
        json.dump(report, output, sort_keys=True, indent=2)
        output.write("\n")
    print(json.dumps(report["total"], sort_keys=True))
    if args.check:
        failures = regression_failures(report["total"])
        if failures:
            raise SystemExit("Quality check failed: " + ", ".join(failures))


if __name__ == "__main__":
    main()
