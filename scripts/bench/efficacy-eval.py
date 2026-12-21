"""Offline checks for automatic capture, scoped facts and task-aware prompts."""
import argparse
import json
import os
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import tempfile


def evaluate(binary):
    results = {}
    with tempfile.TemporaryDirectory(prefix="clio-efficacy-") as tmp:
        db = Path(tmp, "memory.db")
        db.with_name("clio-settings.json").write_text(json.dumps({
            "embeddings": {"provider": "disabled"}, "auto_embed": False,
            "auto_title": {"enabled": False}, "capture": {"enabled": False}, "remote": None,
        }))
        base = [binary.resolve(), "--local", "--db-path", db, "--json"]

        def call(*args, payload=None):
            r = subprocess.run([*base, *args], cwd=tmp, env={"HOME": tmp, "PATH": os.defpath},
                               input=payload, capture_output=True, text=True, timeout=20, check=True)
            return json.loads(r.stdout) if r.stdout.strip() else None

        call("init")

        def preview(namespace, query):
            b = call("resume", "--namespace", namespace, "--session", "preview",
                     "--query", query, "--no-record", "--max-items", "8", "--char-budget", "3500")
            return [item for section in b["sections"] for item in section["items"]]

        def remember(namespace, kind, title, content, priority=3):
            return call("remember", "--namespace", namespace, "--kind", kind, "--title", title,
                        "--content", content, "--importance", str(priority))["id"]

        def capture(ref, text, kind="fact", **fields):
            body = dict(kind=kind, title=ref, content=text, confidence=0.98, importance=4, **fields)
            reply = call("checkpoint", "-", "--namespace", "project:ferry", "--source", "fixture",
                         "--session-id", ref, "--cursor", "1", "--prepared", payload=json.dumps([body]))
            return [call("show", mid) for mid in reply["stored_memory_ids"]], reply["queued_review_ids"]

        filler = "The operator checks the ledger and the weather at the end of the day. " * 8
        for i, (query, answer) in enumerate([
            ("What is the weekend loading allowance for cyclists?", "Cyclists may bring 24 kg at weekends."),
            ("How long are printed freight vouchers retained?", "Printed freight vouchers are retained for seven days."),
            ("Who authorises overnight docking at East Pier?", "Only the harbour master can authorise overnight docking at East Pier."),
        ]):
            ns = f"project:passage{i}"
            remember(ns, "fact", "Ferry handbook", filler + answer + " " + filler)
            items = preview(ns, query)
            results[f"passage {i + 1}"] = bool(items and answer in items[0]["content"])

        key = "quay.east.baggage"
        now = datetime.now(timezone.utc)
        for i, kg in enumerate([18, 26]):
            ref = "old" if i == 0 else "new"
            row, queued = capture(ref, f"East Quay baggage allowance is {kg} kg per passenger.",
                                  fact_key=key, value=f"{kg} kg", evidence="observation",
                                  observed_at=(now - timedelta(hours=2-i)).isoformat())
            results[f"{ref} fact"] = not queued and len(row) == 1 and row[0]["metadata"].get("fact_key") == key
        facts = call("continuity", "--namespace", "project:ferry", "--fact-key", key)["facts"]
        results["history"] = len(facts["observations"]) == 2
        results["current"] = bool(row and facts["current"] == row[0]["id"])
        for ref, body, basis, expected in [
            ("Idea", "The assistant recommends switching to ten-day invoices.", "proposal", False),
            ("Result", "The new booking page was deployed and passed all tests.", "activity", False),
            ("Policy", "The user agreed to keep paper tickets because the quay has no network.", "accepted", True),
        ]:
            items, queued = capture(ref, body, kind="decision", basis=basis)
            results[ref] = not queued and [m["kind"] for m in items] == (["decision"] if expected else [])

        ns = "project:wharf"
        rule = remember(ns, "constraint", "Diff review rules",
                        "For diff reviews, only cite evidence visible in the patch.", 4)
        results["quiet"] = not preview(ns, "How do I change the colour of the passenger map?")
        results["applicable"] = any(m["memory_id"] == rule for m in preview(
            ns, "What evidence may I cite in my review of this diff?"))
        danger = remember(ns, "constraint", "Prevent data loss",
                          "Never erase customer records without a verified backup.", 5)
        results["safeguard"] = any(m["memory_id"] == danger for m in preview(
            ns, "How do I delete the old passenger records?"))
        # Each pair shares a subject. The generic record is a closer wording
        # match, so a plain keyword sort can beat the evidence the task needs.
        for i, (task, query, kind, answer) in enumerate([
            ("writing", "Draft a harbour departure email", "preference", "For harbour departure messages, use short paragraphs and British English."),
            ("resuming", "Resume the harbour departure work", "task", "Confirm the harbour departure times with the harbourmaster."),
            ("review", "Review the harbour departure patch", "constraint", "For harbour departure reviews, cite only changes in the diff."),
            ("debugging", "Debug the harbour departure failure", "fact", "Harbour departure checks fail because the clock uses UTC."),
            ("deployment", "Deploy the harbour departure service", "process", "Harbour departure releases require a verified manifest."),
            ("planning", "Plan the harbour departure timetable", "decision", "Harbour departure scheduling uses local time because tickets use local clocks."),
        ]):
            ns = f"project:crew{i}"
            rid = remember(ns, kind, "Harbour departure", answer)
            remember(ns, "note", "Harbour departure reference", f"The training material uses “{query}” as an example.")
            got = preview(ns, query)
            results[task] = bool(got and got[0]["memory_id"] == rid)
        cloud = remember("global", "preference", "Writing style", "Use British English and short paragraphs for all correspondence.")
        results["shared style"] = any(m["memory_id"] == cloud for m in preview("project:harbour", "Draft a note to the ferry operator"))
        results["quiet style"] = not preview("project:harbour", "Diagnose the failing boarding script")
        results["universal"] = any(m["memory_id"] == danger for m in preview("project:wharf", "Review the manifest"))
    print(json.dumps(results))
    print(f"{sum(results.values())}/{len(results)} passed")
    return all(results.values())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clio", type=Path, required=True)
    raise SystemExit(int(not evaluate(parser.parse_args().clio)))
