"""Offline automatic brief replay. Only synthetic projects and local, disabled providers."""
import argparse
import json
import os
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import tempfile


# Independent question set supplied by a second reviewer before implementation,
# plus regressions for real misses. These are now known, repeatable examples.
CASES = [
    ("What was the original to-do for Parcel's note limit before it shipped?", "historical"),
    ("How many regular notes can a Parcel workspace hold now?", "activation"),
    ("Is working memory switched on for Harbour yet?", "activation"),
    ("Did we get working memory running on both laptops?", "activation"),
    ("Where can I see weekly recall numbers for Parcel?", "observation"),
    ("Do we have real user ratings for Parcel yet, or is that still outstanding?", "observation"),
    ("What's the note cap for Parcel Lite on the staging cluster?", None),
    ("Can you suggest a good recipe for sourdough focaccia?", None),
    ("Is the 40-note cap live?", "activation"),
    ("Has the 40-note limit been rolled out to both laptops?", "activation"),
    ("What is the next step for checking whether recall is useful?", "observation"),
    ("What version of Parcel is deployed on Harbour?", "runtime"),
]

# Older projects have few or no fact keys. Check the same failure modes
# against natural descriptions, including explicit (non-hook) resume.
LEGACY = [
    ("Is the 50-memory cap live?", "rollout"),
    ("Has the memory cap been rolled out to both Macs?", "rollout"),
    ("How many ordinary memories can we keep per project now?", "rollout"),
    ("What version of Cedar is running on Atlas?", "rollout"),
    ("Where can I check weekly recall?", "rollout"),
    ("What still needs doing to measure whether recall is useful?", "rollout"),
    ("What was the original plan for the memory cap?", "plan"),
    ("Which release is installed on the staging cluster?", None),
]


def evaluate(binary):
    with tempfile.TemporaryDirectory(prefix="clio-continuity-") as tmp:
        config = {"embeddings": {"provider": "disabled"}, "auto_embed": False,
                  "capture": {"enabled": False}, "auto_title": {"enabled": False}}
        Path(tmp, "clio-settings.json").write_text(json.dumps(config))
        base = [str(binary.resolve()), "--local", "--db-path", str(Path(tmp, "memory.db")), "--json"]

        def invoke(*args):
            result = subprocess.run([*base, *args], env={"HOME": tmp, "PATH": os.defpath},
                                    cwd=tmp, capture_output=True, text=True, timeout=10, check=True)
            return json.loads(result.stdout) if result.stdout.strip() else None

        invoke("init")
        now = datetime.now(timezone.utc)
        names = {}

        def put(key, kind, title, text, age, fact, project="project:parcel"):
            meta = {"fact_key": fact, "observed_at": (now - timedelta(hours=age)).isoformat(),
                    "evidence": "runtime" if age < 72 else "observation"}
            if fact is None:
                del meta["fact_key"]
            item = invoke("remember", "--namespace", project, "--source", "fixture", "--source-ref", key,
                          "--metadata", json.dumps(meta), "--title", title, "--kind", kind, "--content", text)
            names[item["id"]] = key

        put("historical", "task", "Parcel note limit", "Implement and preview the 40-note cap for Parcel.", 120, "notes")
        put("old", "observation", "No feedback loop for Parcel",
            "There is no feedback loop for Parcel. There is no way of checking whether recall is useful.", 150, "feedback")
        put("activation", "fact", "Parcel working memory",
            "Parcel keeps 40 ordinary notes per workspace. Working memory is enabled on Harbour and both laptops.", 2, "notes")
        put("observation", "fact", "Weekly recall for Parcel",
            "Weekly recall is visible in Memory health. We still need real ratings for Parcel.", 1, "feedback")
        put("runtime", "fact", "Parcel runtime", "Parcel version 2.3.1 is deployed on Harbour.", 1, "version")
        put("foreign", "fact", "Parcel Lite staging", "The note cap for Parcel Lite on the staging cluster is 90.", 1, "notes", "project:other")
        failed = 0
        for n, (question, expected) in enumerate(CASES):
            brief = invoke("resume", "--namespace", "project:parcel", "--session", f"test-{n}",
                           "--no-record", "--query", question)
            shown = [names.get(i["memory_id"], "unknown") for s in brief["sections"] for i in s["items"]]
            correct = (shown[0] if shown else None) == expected and not (set(shown) & {"foreign", "old", "unknown"})
            correct &= "historical" not in shown or expected == "historical"
            failed += not correct
            print("PASS" if correct else "FAIL", question, shown)
        print(f"{len(CASES) - failed}/{len(CASES)} initial cases passed")

        project = "project:cedar"
        put("plan", "task", "Outstanding task to implement memory capping",
            "Implement and preview the 50-memory cap on both Macs. Preserve protected knowledge.", 120, None, project)
        put("outdated", "observation", "Missing feedback",
            "Cedar does not measure whether recall is useful. A feedback loop still needs doing.", 168, None, project)
        put("rollout", "fact", "Cedar operational roadmap is the canonical backlog",
            "Cedar version 3.4.6 is deployed on Atlas and both Macs. Projects keep up to 50 ordinary memories "
            "plus protected records. Working memory is enabled. Weekly recall is in Memory health. "
            "To measure usefulness we still need attributable ratings.", 1, None, project)
        for mode in ("automatic", "manual"):
            for n, (question, expected) in enumerate(LEGACY):
                flags = ["--no-record"] if mode == "automatic" else []
                brief = invoke("resume", "--namespace", project, "--session", f"{mode}-{n}",
                               *flags, "--query", question)
                shown = [names.get(i["memory_id"], "unknown") for s in brief["sections"] for i in s["items"]]
                correct = (shown[0] if shown else None) == expected
                correct &= not (set(shown) & {"outdated", "unknown", "foreign"})
                correct &= "plan" not in shown or expected == "plan"
                failed += not correct
                print("PASS" if correct else "FAIL", mode, question, shown)
        total = len(CASES) + 2 * len(LEGACY)
        print(f"{total - failed}/{total} passed")
        return failed


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clio", type=Path, required=True)
    raise SystemExit(int(bool(evaluate(parser.parse_args().clio))))
