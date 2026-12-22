#!/usr/bin/env python3
"""Smoke-test app contracts through real CLI/MCP adapters using disposable data.

Build first: cargo build --locked -p clio-cli -p clio-mcp --no-default-features
Run: python3 scripts/verify-app-contracts.py
No live database, remote route, model provider or user settings are used.
"""

import argparse
import json
import os
from pathlib import Path
from datetime import datetime, timezone
import selectors
import sqlite3
import subprocess
import tempfile
import time
import uuid


TIMEOUT = 15
ROOT = Path(__file__).resolve().parents[1]


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def ids(result):
    return [item["id"] for item in result["items"]]


class Mcp:
    """Sequential JSON-lines requests, with a deadline and bounded shutdown."""

    def __init__(self, binary, directory, env):
        self.stderr = tempfile.TemporaryFile()
        self.process = subprocess.Popen(
            [str(binary)], cwd=directory, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.stderr,
        )
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.buffer = b""
        self.request_id = 0

    def __enter__(self):
        try:
            self.request("initialize", {
                "protocolVersion": "2024-11-05", "capabilities": {},
                "clientInfo": {"name": "clio-app-contract-smoke", "version": "1"},
            })
            self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            return self
        except BaseException:
            self.close()
            raise

    def send(self, message):
        self.process.stdin.write(json.dumps(message).encode() + b"\n")
        self.process.stdin.flush()

    def request(self, method, params):
        self.request_id += 1
        request_id = self.request_id
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.monotonic() + TIMEOUT
        while True:
            while b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                response = json.loads(line)
                if response.get("id") == request_id:
                    check("error" not in response, f"MCP {method}: {response}")
                    return response["result"]
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not self.selector.select(remaining):
                raise TimeoutError(f"MCP {method} did not reply within {TIMEOUT}s")
            chunk = os.read(self.process.stdout.fileno(), 65536)
            if not chunk:
                self.stderr.seek(0)
                raise RuntimeError(f"MCP exited: {self.stderr.read().decode(errors='replace')}")
            self.buffer += chunk

    def tool(self, name, **arguments):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        check(not result.get("isError"), f"MCP {name}: {result}")
        return json.loads("\n".join(
            item["text"] for item in result["content"] if item["type"] == "text"
        ))

    def close(self):
        try:
            self.process.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            try:
                self.process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=3)
        self.selector.close()
        self.process.stdout.close()
        self.stderr.close()
        check(self.process.poll() is not None, "MCP process must stop")

    def __exit__(self, *_):
        self.close()


def run(cli_binary, mcp_binary):
    passed = 0

    def passed_check(name):
        nonlocal passed
        passed += 1
        print(f"PASS {name}", flush=True)

    with tempfile.TemporaryDirectory(prefix="clio-app-contracts-") as directory:
        directory = Path(directory)
        db = directory / "memory.db"
        # Allow-list: the spawned binaries must not inherit shell credentials.
        env = {key: value for key, value in os.environ.items()
               if key in ("PATH", "HOME", "LANG", "LC_ALL", "TMPDIR")}
        env["CLIO_DB_PATH"] = str(db)
        settings = {
            "auto_embed": False, "embeddings": {"provider": "disabled"},
            "capture": {"enabled": False}, "auto_title": {"enabled": False},
            "context": {"auto_detect": False}, "remote": None,
        }
        (directory / "clio-settings.json").write_text(json.dumps(settings))

        def cli(*arguments, stdin=None):
            result = subprocess.run(
                [str(cli_binary), "--local", "--db-path", str(db), "--json", *arguments],
                cwd=directory, env=env, input=stdin, capture_output=True, text=True, timeout=TIMEOUT,
            )
            check(result.returncode == 0, f"CLI {' '.join(arguments)}: {result.stderr}")
            return json.loads(result.stdout) if result.stdout.strip() else None

        cli("init")

        def remember(namespace, title, kind="note", tag="alpha-tag"):
            memory = cli("remember", "--namespace", namespace, "--title", title,
                         "--content", "Contract orchard " + title, "--kind", kind, "--tags", tag)
            check(str(uuid.UUID(memory["id"])) == memory["id"], "Full memory UUID required")
            return memory["id"]

        alpha, beta = "smoke:alpha", "smoke:beta"
        first = remember(alpha, "First evidence")
        second = remember(alpha, "Second evidence")
        archived = remember(alpha, "Archived evidence")
        remember(beta, "Other workspace", "decision", "beta-tag")
        cli("archive", archived)

        # Seed queue entries directly only in this migrated, disposable database.
        # No public queue command exists without invoking the capture provider.
        review_ids = [str(uuid.uuid4()), str(uuid.uuid4())]
        with sqlite3.connect(db) as conn:
            conn.executemany(
                "INSERT INTO review_queue (id, content, suggested_namespace, suggested_title, "
                "created_at, source_route) VALUES (?, ?, ?, ?, ?, 'contract-smoke')",
                [(item, f"Review content {index}", alpha, f"Suggestion {index}",
                  f"2026-01-0{index + 1}T00:00:00Z") for index, item in enumerate(review_ids)],
            )

        with Mcp(mcp_binary, directory, env) as mcp:
            def recall(**arguments):
                return mcp.tool("memory_recall", response_format="json", **arguments)

            for case in json.loads((ROOT / "scripts/fixtures/sentence-recall.json").read_text()):
                for result in (cli("recall", "--namespace", alpha, "--query", case["query"]),
                               recall(namespace=alpha, query=case["query"])):
                    check(sorted(item["title"] for item in result["items"]) == case["titles"],
                          f"Sentence parity: {case['query']}: {result}")
                passed_check("CLI/MCP sentence agreement: " + case["query"])

            # Search with no embedding backend (this script disables them)
            # answers with the keyword matches, the same in both adapters.
            # The cases that need a vector run in the adapters' own tests.
            fused = json.loads((ROOT / "scripts/fixtures/fused-search.json").read_text())
            for memory in fused["memories"]:
                cli("remember", "--namespace", fused["namespace"], "--title", memory["title"],
                    "--content", memory["content"])
            for case in fused["cases"]:
                if case["vector"] is not None:
                    continue
                for result in (cli("search", case["query"], "--namespace", fused["namespace"]),
                               mcp.tool("memory_search", query=case["query"],
                                        namespace=fused["namespace"], response_format="json")):
                    check(sorted(item["title"] for item in result["items"]) == case["titles"],
                          f"Fused search parity: {case['name']}: {result}")
                passed_check("CLI/MCP search agreement: " + case["name"])

            with sqlite3.connect(db) as conn:
                conn.execute("UPDATE memories SET valid_until = '2000-01-01T00:00:00Z' WHERE id = ?", (second,))
            check(cli("recall", "--namespace", alpha, "--query", "first evidence")["widened"] is False,
                  "Strict matches do not widen")
            check(cli("recall", "--namespace", alpha, "--query", "first missing")["widened"] is True,
                  "CLI reports widened matches")
            for result in (cli("recall", "--namespace", alpha), recall(namespace=alpha),
                           cli("recall", "--namespace", alpha, "--query", "orchard"),
                           recall(namespace=alpha, query="orchard"),
                           cli("recent", "--namespace", alpha),
                           mcp.tool("memory_recent", namespace=alpha, response_format="json")):
                check(ids(result) == [first], "Expired memory absent from ordinary recall")
            for result in (cli("recall", "--namespace", alpha, "--include-expired"),
                           recall(namespace=alpha, include_expired=True)):
                check(set(ids(result)) == {first, second}, "Historical recall retains expired memory")
            resource = mcp.request("resources/read", {"uri": f"memory://recent/{alpha}"})
            resource_text = "\n".join(item["text"] for item in resource["contents"])
            check("Second evidence" not in resource_text and "First evidence" in resource_text,
                  "Recent resource excludes expired memories")
            passed_check("CLI/MCP expiry and explicit history")
            with sqlite3.connect(db) as conn:
                conn.execute("UPDATE memories SET valid_until = NULL WHERE id = ?", (second,))

            for result in (cli("recall", "--namespace", alpha), recall(namespace=alpha)):
                check(set(ids(result)) == {first, second} and result["total"] == 2,
                      "Default recall must exclude archived records")
                check(result["archived_only"] is False, "Active recall marker must be false")
            for result in (
                cli("recall", "--namespace", alpha, "--archived-only", "--include-archived"),
                recall(namespace=alpha, archived_only=True, include_archived=True),
            ):
                check(ids(result) == [archived] and result["archived_only"] is True,
                      "Archive-only takes precedence and confirms filtering")
            for result in (cli("recall", "--namespace", beta, "--archived-only"),
                           recall(namespace=beta, archived_only=True)):
                check(result["items"] == [] and result["archived_only"] is True,
                      "Empty Archive must still confirm backend support")
            passed_check("active/archive-only filters and capability marker across CLI/MCP")

            cli_page = cli("recent", "--namespace", alpha, "--limit", "1", "--offset", "1")
            mcp_page = mcp.tool("memory_recent", namespace=alpha, limit=1, offset=1, response_format="json")
            check(ids(cli_page) == ids(mcp_page) and len(ids(cli_page)) == 1,
                  "Recent adapters must agree on the second page")
            for result in (cli_page, mcp_page):
                check(result["total"] == 2 and result["offset"] == 1, "Recent pagination metadata")
            for result in (cli("recent", "--namespace", alpha, "--offset", "99"),
                           mcp.tool("memory_recent", namespace=alpha, offset=99, response_format="json")):
                check(result["items"] == [] and result["total"] == 2, "Past-end pages retain total")
            passed_check("recent offset and past-end totals across CLI/MCP")

            for result in (cli("recall", "--namespace", alpha, "--query", "orchard", "--archived-only"),
                           recall(namespace=alpha, query="orchard", archived_only=True)):
                check(ids(result) == [archived] and result["archived_only"] is True,
                      "FTS must honour archive-only")
            passed_check("FTS archived-only contract across CLI/MCP")

            for result in (cli("stats", "--namespace", alpha),
                           mcp.tool("memory_stats", namespace=alpha, response_format="json")):
                check(result["namespace"] == alpha and result["total_memories"] == 3,
                      "Stats scope echo and total")
                check(result["active_memories"] == 2 and result["archived_memories"] == 1,
                      "Stats active/archive denominators")
                check(result["by_namespace"] == [[alpha, 3]] and result["by_kind"] == [["note", 3]],
                      "Stats breakdowns must exclude other workspaces")
                check(result["top_tags"] == [["alpha-tag", 3]], "Tag counts must be scoped")
            passed_check("scoped statistics echo, counts and breakdowns across CLI/MCP")

            for memory_id in (first, second, archived):
                mcp.tool("memory_action", action="add", memory_id=memory_id,
                         namespace=alpha, trigger="project-session")
            with sqlite3.connect(db) as conn:
                conn.execute("UPDATE memories SET valid_until='2000-01-01T00:00:00Z' WHERE id=?", (second,))
                before = conn.execute("SELECT SUM(access_count) FROM memories").fetchone()[0]
            overview = mcp.tool("memory_action", action="overview", namespace=alpha)
            check(overview["memory_titles"] == {first: "First evidence"},
                  "Attention titles must exclude archived and expired evidence")
            check(overview["review_pending"] == 2, "Attention must report unresolved queue depth")
            with sqlite3.connect(db) as conn:
                check(conn.execute("SELECT SUM(access_count) FROM memories").fetchone()[0] == before,
                      "Attention overview must not inflate access tracking")
            passed_check("MCP attention titles respect eligibility and leave access tracking unchanged")

            legacy = mcp.tool("memory_inbox", action="list", response_format="json")
            scoped = mcp.tool("memory_inbox", action="list", response_format="json", include_status_scope=True)
            check(isinstance(legacy, list) and [item["id"] for item in legacy] == review_ids,
                  "Legacy inbox remains an oldest-first array")
            check(scoped["includes_edited"] is True and scoped["items"] == legacy,
                  "Opt-in inbox envelope confirms unresolved status coverage")
            check(cli("inbox", "list") == legacy, "CLI/MCP inbox lists must agree")
            passed_check("inbox legacy array and opt-in status envelope")

            edited = mcp.tool("memory_inbox", action="edit_checked", review_id=review_ids[0],
                              expected_revision=legacy[0]["proposal_revision"],
                              title="Reviewed suggestion", namespace=beta, importance=4)
            check(edited["status"] == "edited", "Edit must remain unresolved")
            pending = cli("inbox", "list")
            check([item["id"] for item in pending] == review_ids and pending[0]["status"] == "edited",
                  "Edited review must remain visible in CLI")
            pending_mcp = mcp.tool("memory_inbox", action="list", response_format="json", include_status_scope=True)
            check(pending_mcp["items"] == pending, "Edited review must remain visible in MCP")
            check(mcp.tool("memory_action", action="overview", namespace=alpha)["review_pending"] == 2,
                  "Edited review remains included in attention depth")
            passed_check("edited suggestions stay unresolved and visible across adapters")

            for action in ("edit_checked", "approve_checked"):
                for extra in ({}, {"expected_revision": legacy[0]["proposal_revision"]}):
                    attempt = mcp.request("tools/call", {"name": "memory_inbox", "arguments": {
                        "action": action, "review_id": review_ids[0], **extra,
                        **({"title": "Stale edit"} if action == "edit_checked" else {})}})
                    check(attempt.get("isError"), f"{action} must reject stale or missing revisions")
            approved = mcp.tool("memory_inbox", action="approve_checked", review_id=review_ids[0],
                                expected_revision=edited["proposal_revision"])
            check(approved["title"] == "Reviewed suggestion" and approved["namespace"] == beta
                  and approved["importance"] == 4, "Approval must use edited suggestions")
            check(cli("show", approved["id"])["content"] == "Review content 0",
                  "Approved memory must be readable through CLI")
            for action in ("reject_checked", "reject"):
                stale = mcp.request("tools/call", {"name": "memory_inbox", "arguments": {
                    "action": action, "review_id": review_ids[1],
                    "revision": legacy[0]["proposal_revision"]}})
                check(stale.get("isError"), "A mismatched rejection must fail")
            rejected = mcp.tool("memory_inbox", action="reject_checked", review_id=review_ids[1],
                                revision=legacy[1]["proposal_revision"])
            check(rejected["status"] == "rejected", "Rejection must be confirmed")
            check(mcp.tool("memory_inbox", action="list", response_format="json") == [],
                  "Confirmed approval/rejection must leave no unresolved reviews")
            with sqlite3.connect(db) as conn:
                check(conn.execute("SELECT COUNT(*) FROM memories WHERE content='Review content 1'").fetchone()[0] == 0,
                      "Rejection must not create a memory")
            passed_check("confirmed approval stores edited fields; rejection creates no memory")

            target = remember(beta, "Polling every 5 minutes", "fact")
            proposals = [str(uuid.uuid4()) for _ in range(2)]
            with sqlite3.connect(db) as conn:
                conn.executemany(
                    "INSERT INTO review_queue (id, content, suggested_namespace, suggested_title,"
                    " suggested_kind, created_at, source_route, source_ref, metadata_json)"
                    " VALUES (?, ?, ?, 'Polling', 'fact', ?, 'contract-smoke', ?, ?)",
                    [(item, f"Poll every {minutes} minutes", beta, f"2026-02-0{index + 1}T00:00:00Z",
                      item, json.dumps({"possible_duplicate_of": target}))
                     for index, (item, minutes) in enumerate(zip(proposals, (5, 10)))],
                )
            groups = cli("inbox", "groups", "--limit", "1")
            check(groups == mcp.tool("memory_inbox", action="groups", limit=1, response_format="json"),
                  "Group boundaries and revisions must agree")
            markdown = mcp.request("tools/call", {"name": "memory_inbox", "arguments": {
                "action": "groups", "response_format": "markdown"}})
            text = markdown["content"][0]["text"]
            comparisons = groups[0]["items"]
            importance = comparisons[0]["suggested_importance"]
            check("**Suggested kind** fact" in text and "**Suggested tags**" in text
                  and f"**Suggested importance** {importance}" in text,
                  "Reviewers must see the classification and importance even with a title")
            terminal = subprocess.run(
                [str(cli_binary), "--local", "--db-path", str(db), "inbox", "groups"],
                cwd=directory, env=env, capture_output=True, text=True, timeout=TIMEOUT, check=True,
            )
            check(f"Suggested kind fact · importance {importance} · tags" in terminal.stdout,
                  "Terminal comparisons must show proposed importance")
            check(len(groups) == 1 and len(comparisons) == 2 and groups[0]["current"]["id"] == target,
                  "One group includes all its evidence before pagination")
            cursor = None
            for index in (0, 1):
                page = cli("inbox", "groups", "--proposal-limit", "1",
                           *(("--proposal-cursor", cursor) if cursor else ()))
                check(page == mcp.tool("memory_inbox", action="groups", proposal_limit=1,
                                       response_format="json",
                                       **({"proposal_cursor": cursor} if cursor else {})),
                      "CLI and MCP return the same page of evidence")
                cursor = page[0].get("next_cursor")
                check(page[0]["items"] == comparisons[index:index + 1] and bool(cursor) == (index == 0),
                      "Paged comparisons must be complete and ordered")
            passed_check("bounded inbox evidence with continuation across CLI/MCP")
            focused = mcp.tool("memory_inbox", action="groups", review_id=proposals[1],
                               response_format="json")
            check(len(focused) == 1 and focused[0]["items"] == comparisons[1:]
                  and focused[0]["current"]["id"] == target and not focused[0].get("next_cursor"),
                  "Refreshing a selection must keep only the requested comparison")
            passed_check("focused inbox comparison through MCP by full proposal ID")
            sighting = cli("inbox", "resolve", proposals[0], "same", comparisons[0]["revision"])
            check(sighting["id"] == target, "An accepted sighting reuses the existing ID")
            replacement = mcp.tool("memory_inbox", action="supersede", review_id=proposals[1],
                                   revision=comparisons[1]["revision"])
            check(replacement["id"] != target and cli("show", target)["content"].endswith("5 minutes")
                  and cli("inbox", "groups") == [], "The original remains available as history")
            passed_check("grouped comparison and revision-bound sighting and replacement across CLI/MCP")

            history = mcp.tool("memory_get", memory_id=target, response_format="json")
            check(history["knowledge_state"] == "superseded" and history["superseded_by"] == replacement["id"],
                  "Historical reads must point to the replacement")
            for result in (cli("recall", "--namespace", beta), recall(namespace=beta)):
                check(replacement["id"] in ids(result) and target not in ids(result),
                      "Only the replacement belongs in current recall")
            passed_check("history is available by ID and omitted from normal CLI/MCP recall")

            cli("feedback", replacement["id"], "stale", "--session", "contract-smoke")
            revised = mcp.tool("memory_get", memory_id=replacement["id"], response_format="json")
            check(revised["knowledge_state"] == "needs_verification", "Feedback follows the memory across clients")
            for result in (cli("resume", "--namespace", beta, "--query", "Poll"),
                           mcp.tool("memory_resume", namespace=beta, query="Poll", response_format="json")):
                check(any(item["memory_id"] == replacement["id"] and "Needs verification" in item["reason"]
                          for section in result["sections"] for item in section["items"]),
                      "Automatic briefs must warn before using questionable information")
            passed_check("CLI feedback appears in MCP and both resume briefs")

            project = "project:parcel"
            task = cli("remember", "--namespace", project, "--kind", "task", "--content",
                       "Deploy parcel gateway to staging and check the manifest")["id"]
            mcp.tool("memory_action", action="add", memory_id=task, namespace=project, trigger="project-session")
            key = "staging.gateway"
            proof = cli("remember", "--namespace", project, "--kind", "fact", "--source", "monitor",
                        "--source-ref", "staging-test", "--title", "Parcel gateway",
                        "--content", "Parcel gateway deployed to staging",
                        "--metadata", json.dumps({"fact_key": key, "evidence": "runtime",
                                                  "observed_at": datetime.now(timezone.utc).isoformat()}))
            view = mcp.tool("memory_continuity", namespace=project, fact_key=key)
            brief = cli("continuity", "--namespace", project, "--fact-key", key)
            check(view["facts"] == brief["facts"] and view["facts"]["current"] == proof["id"]
                  and brief["reviews"] == view["reviews"] and len(view["reviews"]) == 1,
                  "Both adapters must show the same evidence and commitment")
            review = view["reviews"][0]
            choice = {k: review[k] for k in ("memory_id", "evidence_id", "revision", "remaining")}
            choice.update(action="partial", namespace=project)
            check(mcp.tool("memory_review_commitment", **choice) is True
                  and cli("review-commitment", stdin=json.dumps(choice)) is False,
                  "Lost review responses must be safe to retry across adapters")
            after = cli("continuity", "--namespace", project)
            check(not after["reviews"] and after["open"][0]["detail"] == "check the manifest"
                  and cli("show", task)["content"].startswith("Deploy"),
                  "A partial decision must preserve the record and only prompt for remaining work")
            passed_check("project handover, fact history and reviewed partial completion across CLI and MCP")

            reading_scope = "project:readings"
            reading_key = "mac-mini.capture-limit"
            def record_reading(device, value):
                title = device.replace("-", " ") + " · capture limit"
                ref = "reading:" + uuid.uuid4().hex
                result = mcp.tool("memory_remember", namespace=reading_scope, kind="fact",
                                  source="desktop-check", source_ref=ref, upsert=False, importance=3,
                                  title=title, content=f"{title} — {value}\nChecked in Settings",
                                  tags=[], summary=None, confidence=None, valid_from=None, valid_until=None,
                                  metadata={"fact_key": device + ".capture-limit", "value": value,
                                            "evidence": "observation",
                                            "observed_at": datetime.now(timezone.utc).isoformat()})
                check(result["source_ref"] == ref and result["namespace"] == reading_scope,
                      "The desktop needs the source reference and project to confirm a save")
                return result["id"]

            old = record_reading("mac-mini", "12 attempts per day")
            new = record_reading("mac-mini", "30 attempts per day")
            record_reading("macbook-pro", "110 attempts per day")
            history = cli("continuity", "--namespace", reading_scope, "--fact-key", reading_key)["facts"]
            check(history == mcp.tool("memory_continuity", namespace=reading_scope, fact_key=reading_key)["facts"]
                  and history["current"] == new and [r["id"] for r in history["observations"]] == [new, old],
                  "A desktop save must preserve previous readings within its device scope")
            question = "Which capture limit applies to the mini?"
            brief = cli("resume", "--namespace", reading_scope, "--session", "preview", "--no-record", "--query", question)
            check([m["memory_id"] for s in brief["sections"] for m in s["items"]] == [new]
                  and mcp.tool("memory_recall_check", namespace=reading_scope, question=question,
                               expected="30 attempts per day")["outcome"] == "present",
                  "The desktop reading must reach the next prompt and check without an unrelated value")
            passed_check("desktop readings across MCP writes, CLI history, scoped prompts and recall checks")

            (directory / ".clio-namespace").write_text(project)
            (directory / ".support").mkdir()
            (directory / ".support/Log.md").write_text(
                "- 2026-11-02 decision: inspect the packing list\n- 2026-11-03 password private\n")
            subprocess.run(["git", "init", "-q", "-b", "review"], cwd=directory, env=env,
                           timeout=TIMEOUT, check=True)
            local = cli("continuity", "--namespace", project, "--here")
            check(any(item["kind"] == "Working tree" for item in local["changes"])
                  and "packing list" in json.dumps(local) and "password private" not in json.dumps(local)
                  and "packing list" not in json.dumps(mcp.tool("memory_continuity", namespace=project)),
                  "Only the local CLI reads safe checkout and project log entries")
            passed_check("local Git and project log stay on this computer")

            step = ["checkpoint", "-", "--source", "contract", "--session-id", "prepared-test",
                    "--cursor", "19", "--namespace", project]
            plan = cli(*step, "--prepare", stdin="Synthetic Parcel decision")
            check(plan["namespace"] == project and "Synthetic Parcel decision" in plan["prompt"],
                  "Subscription input must be scoped")
            payload = [{"namespace": "global", "kind": "decision", "title": "Manifest",
                        "content": "Use paper manifests for offline packing."}]
            receipt = cli(*step, "--prepared", stdin=json.dumps(payload))
            retry = cli(*step, "--prepare", stdin="Synthetic Parcel decision")
            check(cli("show", receipt["stored_memory_ids"][0])["namespace"] == project
                  and retry["completed"]["checkpoint_id"] == receipt["checkpoint_id"] and "prompt" not in retry,
                  "An extraction cannot change project or trigger another model after success")
            passed_check("two-stage checkpoint replay and provider-independent storage")

            scope = "smoke:quality"
            memory = remember(scope, "Windbreak", "fact")

            def quality():
                return mcp.tool("memory_quality", namespace=scope, response_format="json")

            def automatic(session):
                return cli("resume", "--namespace", scope, "--session", session,
                           "--no-record", "--query", "Windbreak")

            example = mcp.tool("memory_recall_check", namespace=scope, question="Windbreak", expected="Windbreak")
            check(example["outcome"] == "present" and example["position"] == 1
                  and example["source"]["memory_id"] == memory and quality()["shown"] == 0,
                  "A private replay must find the source without acknowledging it")
            missing = mcp.tool("memory_recall_check", namespace=scope, question="Windbreak", expected="Unwritten")
            check(missing["outcome"] == "not_found" and quality()["uncaptured"] == 0,
                  "A phrase missing from the store is not a confirmed gap")
            example_id = str(uuid.uuid4())
            for _ in range(2):
                check(mcp.tool("memory_report_gap", namespace=scope, kind="uncaptured", check_id=example_id) is True,
                      "Confirmed example must accept retries")
            check(quality()["uncaptured"] == sum(w["uncaptured"] for w in quality()["weeks"]) == 1,
                  "Confirmed example counts once, even before there are any deliveries")
            passed_check("private recall checks and explicit reports without counting previews")

            scope_checks = "project:example"
            source = cli("remember", "--namespace", scope_checks, "--kind", "fact", "--title", "Orchard opening",
                         "--content", "Orchard opening times. " + "The orchard is open until dusk. " * 18
                         + "Credit card receipts are kept for six weeks.")
            def replay(question):
                return mcp.tool("memory_recall_check", namespace=scope_checks, question=question, expected="six weeks")

            omitted = replay("Orchard opening times")
            missed = replay("Orange submarine")
            check(omitted["outcome"] == "incomplete" and omitted["position"] == 1
                  and missed["outcome"] == "missed" and missed["source"]["memory_id"] == source["id"],
                  "A relevant but incomplete excerpt must differ from missing the source")
            check_id = str(uuid.uuid4())
            for _ in range(2):
                check(mcp.tool("memory_report_gap", namespace=scope_checks, kind="missed", check_id=check_id,
                               memory_id=source["id"], updated_at=source["updated_at"]) is True,
                      "Confirmed missed source must accept retries")
            totals = mcp.tool("memory_quality", namespace=scope_checks, response_format="json")
            check(totals["missed"] == 1 and totals["shown"] == totals["uncaptured"] == totals["incomplete"] == 0,
                  "Only the confirmed gap is counted")
            passed_check("right source with an incomplete excerpt, omitted source and confirmed gap are distinct")
            preview = automatic("first")
            hook = mcp.tool("memory_resume", namespace=scope, session_id="first",
                            query="Windbreak", no_record=True, response_format="json")
            check(hook["sections"] == preview["sections"] and hook["pending_delivery"] == preview["pending_delivery"],
                  "MCP and CLI deferred hook previews must agree")
            check(preview["total_items"] == 1 and quality()["shown"] == 0,
                  "Previewing a suggestion must not count as showing it")
            for _ in range(2):
                cli("resume", "--acknowledge", "--shown-id", memory, stdin=json.dumps(preview))
            report = quality()
            check(report["shown"] == report["sessions"] == report["measured"] == 1
                  and [item["id"] for item in report["recent"]] == [memory],
                  "Only acknowledged suggestions in this workspace may appear, once per delivery")
            passed_check("CLI deferred delivery and retry count once in the desktop quality report")

            check(hook.get("feedback_ref") and preview.get("feedback_ref"), "Deferred briefs have receipts")
            for expected in (1, 0):
                check(mcp.tool("memory_rate_suggestions", receipt=preview["feedback_ref"], unhelpful=[1])
                      == {"recorded": expected}, "Agent rating is retry-safe")
            check(quality()["weeks"][-1]["agent_rated"] == 1, "Agent rating reached the dashboard")
            revision = report["recent"][0]["updated_at"]
            for verdict, count in (("mute", 0), ("unmute", 1), ("unhelpful", 1), ("incomplete", 1), ("wrong", 0), ("useful", 1)):
                check(mcp.tool("memory_quality_feedback", memory_id=memory, updated_at=revision,
                               verdict=verdict, delivery_id=report["recent"][0]["delivery_id"]) is True, "Quality action must return a JSON boolean")
                check(automatic("next")["total_items"] == count and memory in ids(recall(namespace=scope)),
                      f"Quality action {verdict} affects automatic suggestions and preserves explicit recall")
            updated = quality()
            weeks = updated["weeks"]
            check(len(weeks) == 9 and weeks[-1]["partial"] and not weeks[-2]["partial"]
                  and sum(w["shown"] for w in weeks) == sum(w["useful"] for w in weeks) == 1
                  and sum(w["wrong"] + w["unhelpful"] + w["stale"] for w in weeks) == 0
                  and memory not in json.dumps(weeks) and updated["unhelpful"] == 2
                  and updated["incomplete"] == 1
                  and updated["rated_deliveries"] == {"useful": 1, "wrong": 0, "stale": 0, "unhelpful": 0, "incomplete": 0}
                  and sum(w["agent_rated"] for w in weeks) == 1
                  and sum(w["agent_useful"] for w in weeks) == 0,
                  "Desktop corrections win overall without erasing the agent's independent verdict")
            passed_check("nine UTC delivery weeks with corrected ratings through MCP")
            check(updated["recent"][0]["verdict"] == "useful", "Latest desktop verdict is visible")
            passed_check("desktop mute, unmute and revised feedback govern automatic CLI recall")
            for _ in range(2):
                reply = mcp.request("tools/call", {"name": "memory_feedback", "arguments": {
                    "memory_id": memory, "session_id": "omitted", "verdict": "missed"}})
                check(not reply.get("isError"), "Recording a missed item must be retry-safe")
            check(sum(week["missed"] for week in quality()["weeks"]) == 1 and quality()["shown"] == 1,
                  "One reported omission, no invented delivery")
            passed_check("missed knowledge counted separately in weekly feedback")

        check(mcp.process.poll() is not None, "MCP must stop before temporary data is removed")
        # Exercise the opt-in policy independently of the user's settings and
        # the deployed project's memory counts. A host must never see a prompt.
        project = "project:working-set"
        with sqlite3.connect(db) as conn:
            conn.executemany(
                "INSERT INTO memories(id,namespace,kind,title,content,tags_text,created_at,updated_at) "
                "VALUES (?,?,'fact',?,?,?,'2025-01-01','2025-01-01')",
                [(str(uuid.uuid4()), project, f"Example {i}", f"Expected evidence {i}",
                  "sample-group" if i < 10 else f"team-{i % 2}") for i in range(56)])
        protected = remember(project, "Important exception", "constraint")
        check(cli("recall", "--namespace", project)["total"] == 57, "Default is opt-in")
        plan = cli("housekeeping", "working-set")
        projection = next(p for p in plan["projects"] if p["namespace"] == project)
        check((projection["working"], projection["long_term"], projection["protected"]) == (50, 6, 1),
              "Preview classifies each ordinary record once and keeps constraints")
        check(cli("recall", "--namespace", project)["total"] == 57, "Preview did not activate the policy")
        passed_check("private working-set preview, default settings unchanged")
        settings["scoring"] = {"working_memory": True}
        (directory / "clio-settings.json").write_text(json.dumps(settings))
        with Mcp(mcp_binary, directory, env) as mcp:
            for tier, count in ((None, 51), ("working", 50), ("protected", 1), ("long_term", 6), ("all", 57)):
                page = cli("recall", "--namespace", project, "--limit", "100",
                           *(("--tier", tier) if tier else ()))
                reply = mcp.tool("memory_recall", namespace=project, limit=100, response_format="json",
                                 **({"tier": tier} if tier else {}))
                check(page["total"] == count and ids(page) == ids(reply), f"CLI and MCP agree on {tier}")
                if tier == "protected":
                    check(ids(page) == [protected], "Constraint stays protected")
                if tier == "long_term":
                    check(set(ids(page)) == {x["id"] for x in projection["items"] if x["tier"] == tier},
                          "Enabled working set matches its preview")
            passed_check("CLI and MCP agree on all tiers, the 50 cap and protected memories")
            check(cli("housekeeping", "digest", "--namespace", project, "--if-due") == {"refreshed": 1},
                  "Generate one local summary")
            check(cli("housekeeping", "digest", "--namespace", project, "--if-due") == {"refreshed": 0},
                  "Skip repeated weekly runs")
            summary = cli("housekeeping", "digest", "--namespace", project, "--show")
            check(summary == mcp.tool("memory_context", namespace=project, preset="long-term",
                                      response_format="json"), "Cited local digest is shared")
            source = summary["document"]["sections"][0]["statements"][0]["cites"][0]
            cli("archive", source)
            check(cli("housekeeping", "digest", "--namespace", project, "--show") is None,
                  "A digest with an archived source is unavailable")
            passed_check("cited weekly digest, duplicate-run guard and invalidation")
            # One recent but low-priority fact loses its place to older facts.
            # The recent resource must filter first and still sort by update date.
            with sqlite3.connect(db) as conn:
                conn.execute("UPDATE memories SET importance=5 WHERE namespace=? AND kind='fact'", (project,))
                conn.execute(
                    "UPDATE memories SET importance=1, updated_at='2025-01-02', title='Cold example' "
                    "WHERE id=(SELECT id FROM memories WHERE namespace=? AND kind='fact' "
                    "AND archived_at IS NULL ORDER BY id LIMIT 1)", (project,))
            recent = mcp.request("resources/read", {"uri": f"memory://recent/{project}"})["contents"][0]["text"]
            check("Cold example" not in recent and "Important exception" in recent
                  and recent.index("Important exception") < recent.index("Example "),
                  "Recent resource returns protected and working records in date order")
            passed_check("recent MCP resource respects the cap and date order")
    check(not directory.exists(), "Disposable directory must be removed")
    passed_check("MCP stopped and disposable database/settings removed")
    print(f"{passed} contract checks passed; no live settings, database or providers used.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target" / "debug",
                        help="Directory containing fresh clio and clio-mcp binaries")
    args = parser.parse_args()
    binaries = [(args.bin_dir / name).resolve() for name in ("clio", "clio-mcp")]
    for binary in binaries:
        if not binary.is_file():
            parser.error(f"Missing {binary}; build the adapters first")
    run(*binaries)
