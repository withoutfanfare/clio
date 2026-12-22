# CLI Reference

Quick reference for all Clio CLI commands and flags.

For a full walkthrough with explanations, see [Getting Started](getting-started.md). For connecting AI agents, see [MCP Agent Setup](mcp-agent-setup.md).

---

## Setup

```sh
# Install both binaries
cargo install --path crates/clio-cli
cargo install --path crates/clio-mcp

# Initialise the database
clio init

# Initialise with a project namespace
clio init --namespace project:my-project
```

---

## Remote MCP Bridge

`clio remote-mcp` validates and forwards `CLIO_MCP_TOOLS`: `core`, `full` or empty (full). Unset preserves remote defaults. Desktop connections remove the inherited filter.

Forward MCP traffic to a private Clio server over SSH while detecting project
namespaces on the client computer:

```sh
clio --db-path /remote/memory.db remote-mcp <ssh-alias> \
  --remote-binary /remote/clio-mcp
```

`--db-path` and `--remote-binary` are paths on the remote server. The SSH alias
must support non-interactive key authentication. Explicit namespaces and
global requests are preserved; scoped recall still combines the detected
project namespace with `global` memories.

Persist the bridge once to route normal CLI commands, session hooks, generated
MCP client configurations and the desktop app through the same remote database:

```sh
clio settings use-remote \
  --host <ssh-alias> \
  --remote-db-path /remote/memory.db \
  --mcp-binary /remote/clio-mcp \
  --cli-binary /remote/clio \
  --bridge-command /absolute/local/path/to/clio
```

The daemon remains local and should stay disabled on a shared-memory client.
Configure embeddings and capture on the remote server if you need those
features there. See
[MCP Agent Setup](mcp-agent-setup.md#shared-memory-over-ssh) for Codex and JSON
client configuration.

If SSH drops after initialisation, the bridge tries to reconnect on the next
request. [Check any interrupted write](operations/deployment.md#recovering-a-broken-ssh-connection)
before retrying it.

---

## Project continuity

Run these from the project checkout, or specify the project with `--namespace`.

```bash
clio continuity --here --session visit-7
clio continuity --namespace project:demo --since 2026-12-01T09:00:00Z --fact-key worker.production.version
```

The read-only JSON handover shows recent changes, open commitments,
possible completion evidence and a suggested next step. `--since` sets
an RFC 3339 start time for changes. Clio otherwise starts at the first
acknowledged delivery in the latest project session, excluding the
session named by `--session`. Without a previous delivery there is no cut-off.

`--here` requires a matching Git checkout. It adds working tree status,
recent commits and dated entries from `.support/Log.md` on this computer,
even when the handover comes over SSH. Check test results and deployment
separately.

The JSON response lists up to 25 recent `fact_keys` for the project.
Each reading can include the exact `value` and its `source`.
Use `--fact-key` to trace [observations of one fact](#automatic-budgets-and-current-evidence).
`facts.current` holds a memory ID for `supported` evidence, or null for
`insufficient` or `conflicting` evidence. History can predate `--since`.

### Review a commitment

Check both records with `clio show` before deciding. Copy the report's
`namespace` and one review's `memory_id`, `evidence_id` and `revision`
unchanged into a JSON object. Add your confirmed `action` and pass it
on standard input with `clio review-commitment < decision.json`.

| `action` | Effect |
|---|---|
| `keep` | Record the review and leave the commitment open. |
| `partial` | Supply `remaining` as one safe line of up to 400 characters. Future briefs show this step while the commitment stays open. |
| `resolve` | Close the follow-up, link the evidence and archive the memory if it is a task. |

Omit `remaining` unless the action is `partial`. A new decision returns
`true`. An exact retry returns `false`. If the review has changed, fetch
a new handover. The [desktop review](guides/housekeeping.md#project-review)
offers the same choices.

### Share a lesson

Write general guidance in your own words, without project identifiers,
paths or private details. Preview one line of up to 400 characters.

```bash
printf '%s\n' 'Check the running version before confirming deployment.' | clio lesson
```

Check the returned `wording`. To publish it, repeat the command with
`--approve` followed by the returned `approval` value. Clio stores a
separate `process` in `topic:shared-lessons` without linking the source
project. A general project question can surface one approved lesson
matching at least two terms. Editing it invalidates approval.

---

## Work Reports

Use an explicit local database for an isolated run; all work commands output JSON:

```bash
clio --local --db-path ./sample-work.sqlite work report - < report.json
clio --local --db-path ./sample-work.sqlite work report report.json
clio --local --db-path ./sample-work.sqlite work accept - < acceptance.json
clio --local --db-path ./sample-work.sqlite work recommend - < recommendation.json
clio --local --db-path ./sample-work.sqlite work overview
clio --local --db-path ./sample-work.sqlite work overview \
  --project sample-project --stale-after-secs 300
clio --local --db-path ./sample-work.sqlite work history \
  --source sample-client --run-id sample-run
```

`report` takes a complete typed report from a file or stdin, up to 128 KiB.
It returns `{id, received_at, report}` after commit. Exact retries return the
original receipt; conflicting duplicates fail. `history` returns receipts in sequence order.
`overview` returns `{tasks: [...]}`; project matching is exact, with no identity inferred from the working directory.
The freshness threshold defaults to 300 seconds and must be non-negative.

Without `--local` or an explicit `--db-path`, report, overview and history can use the configured
shared route. Acceptance and recommendation writes require both flags and stay local. Shared routing requires stdin: `clio work report - < local.json`;
file paths remain supported with `--local` or `--db-path`.
Direct CLI calls do not queue failures. The optional durable publisher
supports explicit local destinations only and always forces `--local`.
See [Direct Work Reporting](work-reporting.md) for a complete sample report and opt-in retries.
Reports record observations; `implemented` does not grant human acceptance.

---

## Storing Memories

```sh
# Basic
clio remember --content "Your content here"

# Full options
clio remember \
  --content "We use WAL mode for SQLite" \
  --title "SQLite WAL decision" \
  --kind decision \
  --tags sqlite,architecture \
  --importance 4

# From stdin
echo "Redis for caching" | clio remember --content -

# Upsert (idempotent write)
clio remember \
  --content "Updated content" \
  --source notes \
  --source-ref unique-key-001 \
  --upsert
```

**Kinds:** `note` `fact` `decision` `snippet` `preference` `process` `knowledgebase` `observation`

**Importance:** 1 (low) to 5 (critical), default 3

---

## Retrieving Memories

Recall JSON adds `widened` to the CLI envelope, preserving existing fields.

| Commands | Flag | Default | Meaning |
|---|---|---|---|
| `recall`, `recent`, `search` | `--include-expired` | false | Include expired memories for history |
Effectiveness task-match figures cover sessions whose first surfaced event is on or after the first recorded `Relevant knowledge` event.
Bulk namespace moves match the source name literally so legacy names can be repaired; destinations are canonicalised.

```sh
# Full-text search (keyword matching)
clio recall --query "redis caching"

# Semantic search (meaning-based, with any-word keyword matches merged in)
clio search --query "database performance optimisation"

# Recent memories (supports all filters)
clio recent
clio recent --kind decision --importance-min 4
clio recent --sort importance-desc --limit 20
clio recent --tags rust,sqlite --match-any

# Show one memory
clio show <id>

# Filters (work with recall, recent, and search)
--namespace project:my-project
--kind decision
--tags sqlite,architecture
--match-any              # match ANY tag instead of ALL
--importance-min 3       # minimum importance (1–5)
--importance-max 5       # maximum importance (1–5)
--sort importance-desc   # sort order (see below)
--include-archived
--include-expired        # include expired history
--limit 20
--offset 40

# JSON output
clio recall --query "redis" --json
```

**Sort orders:** `updated-desc` (default) `updated-asc` `importance-desc` `importance-asc` `created-desc` `created-asc`

Ordinary keyword recall retries an empty multi-word query using any-word matching.
Scoped recall widens only when both project and global strict results are empty.
Pagination beyond an existing result set does not widen. A filler-only query whose retry would be identical does not report widening. CLI recall JSON reports `widened`; MCP JSON retains its core envelope.

Ordinary recall, recent lists, semantic search and context briefs exclude expired
memories (including linked expansion). CLI recall/search/recent accept
`--include-expired`; MCP equivalents accept `include_expired: true` for history.
Direct ID reads, audit/history and export/import preserve expired records.

Default results also omit superseded memories. Use `--include-archived` for
history, adding `--include-expired` if necessary. `clio show <id>` shows the
replacement ID when present. JSON records carry `knowledge_state` and an
optional `superseded_by`. Check the source before relying on disputed or
unverified results.

### Brief (context assembly)

`brief` assembles a scoped context brief from presets: `project-brief`
(default), `person-brief`, `decision-history`, `active-constraints`,
`recent-activity`, `handoff`, `custom`.

```sh
# Project brief for the current directory's namespace
clio brief

# Handoff brief for picking up a ticket — relevant memories and receipts
# (including any tagged ticket:<id>), plus active constraints
clio brief --preset handoff --query CAD-42 --char-budget 4000

# Custom FTS query
clio brief --preset custom --query "embedding backend"
```

The `handoff` preset requires `--query` (a ticket id or topic). Useful flags:
`--namespace`, `--max-items` (default 20), `--char-budget` (truncates sections
greedily once reached), `--include-links`, `--json`.

---

## Knowledge Graph

```sh
# Link two memories
clio link <from-id> <to-id> --relationship supports

# Get links from a memory
clio show <id>    # links shown in detail view

# Find similar unlinked memories
clio suggest-links --memory-id <id>
clio suggest-links --memory-id <id> --threshold 0.8 --limit 10
```

**Relationships:** `relates_to` `supports` `contradicts` `supersedes` `derived_from` or any custom string

Link a confirmed replacement **from the newer memory to the older one**.
Both must be in the same namespace. An open or snoozed follow-up on the
older memory blocks replacement. Use `contradicts` for an unresolved conflict.

```sh
clio link <new-id> <old-id> --relationship supersedes
clio feedback <id> stale --session <session-id>
```

### Feedback

Feedback applies to the current revision. Use `useful` for helpful knowledge,
`wrong` to flag a dispute or `stale` to request verification. A session ID
limits feedback to one verdict per memory in that session.

If you find a needed memory later, report the omission with
`clio feedback <id> missed --session <session-id>`. The current revision
must be unmuted and absent from that session's acknowledged suggestions.
Clio counts each miss once per revision and session in
[Weekly recall](guides/housekeeping.md#weekly-recall). It leaves accuracy
and ranking unchanged.

---

## Capture Pipeline

Sends unstructured text to an LLM for automatic classification.

```sh
# Enable capture (one-time setup)
clio settings use-capture --api-key sk-...

# Preview classification without storing
clio capture "We decided to use Redis for caching" --dry-run

# Compare another model without changing the active setting
clio --json capture "We decided to use Redis for caching" \
  --dry-run --model gpt-5.6-luna --metrics

# Capture and store
clio capture "We decided to use Redis for caching"
```

Capture reports `Stored` for a new memory or a sighting of known wording.
`Queued` means the proposal needs review, for example when confidence is low,
a limit may have changed or the previous version was superseded.

### Review inbox

`clio inbox groups --limit 20` shows the oldest unresolved groups with all
their evidence. `clio inbox list` still lists individual proposals. Compare
each proposal with the current memory and choose one action.

| Command | Effect |
|---|---|
| `clio inbox resolve <review-id> same <revision>` | Record a sighting and recognise this wording against the current revision. |
| `clio inbox resolve <review-id> supersede <revision>` | Store the replacement and retain the previous version as history. |
| `clio inbox approve <review-id>` | Approve normally, keeping a distinct proposal separate. |
| `clio inbox reject <review-id>` | Reject this proposal only. |

Take the full review ID and comparison revision from `clio --json inbox groups`.
If either side changes, refresh the [comparison](guides/inbox.md) before acting.

### Distil (transcript → durable memories)

Distillation `--dry-run --metrics --json` reports pre-cap `knowledge_items_returned`, `explicit_items_returned` and `non_explicit_items_returned`. The benchmark checks the non-explicit ceiling of three and reports explicit-labelled calls and four/five-item calls. Cap drops are logged as warnings.

`distill` asks for no memories from routine work or unchanged recurring
instructions. It keeps up to three knowledge items, including corrections.
Explicit commitments take priority and can extend the total to five.
Work receipts and ordinary status notes stay in project logs. Evidence of
completion can be retained for review without closing the follow-up.

```sh
# Preview the durable memories without storing
clio distill - --dry-run < session-digest.txt

# Distil and store, tagging provenance
clio distill - --source claude-code-session --source-ref <session-id> < session-digest.txt
```

Pass `-` to read the text from stdin. Requires the capture pipeline to be enabled.

By default each memory is filed under the **working directory's namespace**
(detected the same way as `clio context`), so a session's memories land in the
right project rather than wherever the model guesses. The model may still
promote a genuinely cross-project fact to `global`. `--namespace` overrides both,
forcing every extracted memory into the given namespace.

### What automatic capture keeps

Distillation asks for the reason behind a decision, the consequence of
a finding and the evidence needed to close a commitment. It filters
unaccepted proposals and routine deployment summaries before applying
the item cap. Ordinary context normally has importance 3. Accepted choices
and findings with consequences can carry more weight. Manual entries keep
their supplied importance.

A changing setting can carry `fact_key`, `value`, `observed_at` and
`evidence`. A reading needs a stable dotted key and an exact value in
the text. A direct observation also needs an RFC 3339 time. A session
report without a known time keeps its key and value in history, with
`observed_at` set to null. It cannot supply the current value.
Use one key per device or environment. Distilled
readings can report observations or session statements. They cannot claim
the authority of a verified runtime check. Retrying the same reading costs
no extra knowledge slot. A later reading, including a return to an earlier
value, keeps its own source and time. For undated reports, a return to
an earlier value after an intervening change gets its own entry. Inferences
go to review even without a timestamp. An earlier archive decision still
applies when identical text first arrives as a structured reading.

### Checkpoint (exact-once session capture)

`checkpoint` distils a session delta like `distill`, but commits it **exactly
once** under the identity `source + session-id + cursor`. Retrying a delivered
key — after a lost response, provider error or outage — replays the stored
result (the same memory and review IDs) instead of creating duplicates. All
extracted memories, review items and the checkpoint record commit in one
transaction; an empty extraction is a successful checkpoint and is never
redistilled.

The session budget covers five new knowledge items across checkpoints,
including pending and edited proposals. Repeat sightings, explicit commitments
and completion evidence for known open or snoozed follow-ups are exempt.

```sh
clio checkpoint - \
  --source claude-session \
  --session-id <session-id> \
  --cursor <transcript-offset> \
  --branch develop \
  < session-delta-digest.txt
```

Pass `-` to read the digest from stdin. `--namespace` overrides every extracted
memory's namespace; `--branch` and `--ticket` record session context on the
checkpoint. Standard distillation requires capture to be enabled. With `--json` the
result envelope includes `replayed`, `stored_memory_ids` and
`queued_review_ids`.

Cursors normally advance monotonically within a session; an unseen cursor older
than the latest committed cursor is rejected as stale. Use `--recover-stale`
only when deliberately replaying a retained dead-letter job. The exact
`source + session-id + cursor` key remains idempotent, so retrying that recovery
replays its stored result rather than creating duplicates.

The optional [Mac subscription adapter](operations/deployment.md#subscription-capture-on-a-mac)
uses two separate calls with the same project and checkpoint key.
`checkpoint - --prepare` reads the redacted digest and returns either
`completed` or a `namespace` and `prompt`. `checkpoint - --prepared` reads
the extracted JSON and commits it to that project. Both take input on stdin
and return JSON. Neither calls the capture API. The ordinary `checkpoint`
command keeps its configured provider.

---

## Resume (pick up where you left off)

`clio resume` builds an untracked brief. Prompt requests prioritise task-matched
knowledge, reserving one slot each for constraints, due follow-ups and blockers
when present and the item budget permits. Session start (no query) shows
attention, constraints and decisions; recent work comes from the project log. Follow-ups
are capped at three: dated items first, then explicit next-session reminders,
then dormant backlog. Items include `created_at` and `updated_at` when different.

Prompt requests skip constraints and decisions already acknowledged in that
session at the same revision. Unsolicited decisions and constraints of
importance 1–4 pause for 24 hours across sessions. Items of importance 1–3
also pause after three distinct sessions acknowledge them in seven days.
Both pauses exempt useful items, warnings and explicit task matches.
Selection alone never counts as acknowledgement.

By default, a named ticket or code identifier takes priority. Within each
priority band, current matches come before warnings, with useful items first.
The knowledge section refills after filtering
receipts and stale consolidation, within one bounded window of 50 candidates.
Fused knowledge leaves receipts out before either side's candidates are cut,
and reads once more at 100 candidates (60 from each side) when filtering and
near-copy skipping leave slots empty after a full 50. Nothing beyond the 100th
merged candidate is considered.

On a prompt request the slots Relevant knowledge does not fill may go to due
follow-ups and blockers only. Constraints, decisions and activity get what they
would have had beside a full knowledge section, so a brief with nothing matched
stays short. Session start is unaffected.

Relevant knowledge is fused retrieval: any-word keyword search and semantic
search over the project namespace, merged by rank position. `clio search` uses
the same merge. Each one-shot call loads the embedding model to embed the query;
if there is no backend, it fails, or it takes longer than
`scoring.fusion_budget_ms` (1,000 ms), the keyword result is returned alone and
the command still succeeds. `scoring.fusion` switches the merge off. When the
most similar memory in the namespace is below `scoring.quiet_similarity` (0.45)
and no keyword match either shares three of the query's chosen terms (all of
them, when it has fewer) or contains an identifier the query names, the section
is left empty: nothing stored is about the task. The rule needs the semantic
side. Deferred hook briefs also check keyword overlap when this rule cannot run. A candidate that repeats
one already chosen (same title, or stored embeddings from the same model at
least `scoring.dedup_similarity` similar, 0.85) is skipped and the slot
refilled; `clio search` results are not de-duplicated.

```sh
clio resume                                  # session-start context
clio resume --query "checkpoint retries"     # task-aware context
clio resume --session SESSION --no-record --json > brief.json
# After injection, acknowledge only the full IDs actually injected:
clio resume --acknowledge --shown-id FULL-ID --shown-id FULL-ID --json < brief.json
```

`--no-record` requires `--session` and returns additive `pending_delivery`
receipts. `--acknowledge` reads that JSON from stdin; repeat `--shown-id` for each
injected item. Acknowledgement is atomic and retry-safe; deleted memories are
skipped, and other valid IDs still succeed. It records every applicable attention
reason. The input JSON is trusted local caller data, including its session ID;
it is not a signed delivery proof. Keep the brief unchanged between selection
and acknowledgement. Ordinary resume still records at selection time.
Both CLI bridge ends must support the flags and pass stdin through unchanged.

### Automatic budgets and current evidence

These limits apply to `--no-record` briefs and MCP `memory_resume` with
`no_record: true`. Ordinary resume and deliberate search keep their own limits.

| Request | Maximum items | Estimated bytes |
|---|---:|---:|
| Session start | 5 | 3,200 |
| Prompt with a query | 3 | 2,000 |

A smaller caller budget still applies. Clio counts the title, excerpt, reason,
kind and ID in UTF-8 plus 128 bytes per item for formatting. A brief can be
empty. When space is tight, Clio may shorten excerpts to keep a constraint,
urgent work and a direct answer together. Separate text added by a hook
falls outside these estimates.

Acknowledged suggestions count towards 10,000 estimated bytes per session.
Prompt requests skip knowledge already acknowledged at the same revision.
After the first delivery, unrelated prompts leave the rest of the startup
backlog alone. Urgent reminders and changed safeguards remain eligible.
Constraints, overdue items and due reminders can exceed that session allowance
within the request limits. An unchanged follow-up normally waits 24 hours
after acknowledged delivery, including undated project reminders, dormant tasks and waits.
A named ticket or a match on multiple task terms can still appear as relevant
knowledge. Global constraints can also answer a direct project question.
Edits or a newly due deadline can bring it back sooner. Muting hides routine
follow-ups while preserving due reminders and overdue work.

Unsolicited decisions and constraints of importance 1–4 also pause for 24 hours
across sessions after acknowledgement. An edit, a direct task match or an
explicit useful flag bypasses that pause. Importance 5 remains eligible. Short confirmations such as
“yes please” skip background knowledge. Attention can still appear.

Automatic task matches use the wording and type of work to rank candidates.
For instance, a writing request can bring in a global style preference,
a handover can favour outstanding work and a review can lead with the
applicable rule. Unrelated conditional rules can stay quiet on a question
about a limit. Mixed requests involving deletion retain their safeguards.

A matching passage can replace a generic summary or opening paragraph.
Clio selects up to 400 characters around the matching sentence, including
nearby qualifications where space allows. The request budget can shorten
it further. A matching constraint keeps its summary or opening rule. If
the matching sentence will not fit alongside it, Clio keeps the original
excerpt. The source stays intact.

Historical questions can retrieve older evidence. Automatic knowledge skips
muted, disputed and stale records even for historical questions. Ordinary
resume can show warnings on historical material. Current-state questions
exclude facts and notes at least 90 days old. For runtime questions Clio
also excludes runtime claims at least 72 hours old. Invalid or future
observation times cannot support a current answer. These filters leave the
stored record unchanged.

The 72-hour limit still applies to “Which build is deployed for the 2025
tax rules?” To ask about an older release, date the deployment itself,
for example “Which build ran before March 2026?” or “Which build shipped
to production on 2025-11-15?”

When matching privacy guidance for an image of a list, Clio distinguishes
the people listed from the recipient. Sharing a passenger manifest with
staff can surface the passenger rule. A contractor manifest shared with
the same staff does not match the passenger rule.

Give each observation its own `source_ref` to keep separate records.
Reuse a `fact_key` in `metadata` for one fact in one environment.
Automatic questions about a setting can find a newer observation by key
even when its wording has changed. A request for history still reaches
the earlier values. In a manual topic brief, repeated readings of the same
key and value share one slot. Ask for a before-and-after comparison to
see the observations separately. Clio can omit an older rate when a
stronger dated source explicitly replaces it for the same group and
subject. Device numbers are part of that identity. A dated build question
accepts both “15 November 2025” and “Nov 15, 2025”. Clio can match the
recorded observation day even if the build note omits it.

A short update that identifies a build can omit the app or platform
if current evidence identifies it unambiguously. If you
ask for the Parcel app version and only iOS appears under that key,
“Build 5 deployed” can update “Parcel iOS app version 4”. Even an older
Android report under the same key makes that shorthand ambiguous.
Use separate keys for different products and platforms.

For readings with an exact `value`, put the device or place before the
setting in the key. For example, `mac-mini.capture-limit` and
`mac-mini.backup-limit` describe two settings on one device. A prompt
asking about the mini’s capture limit can exclude the backup limit and
the same setting on another machine. If both a MacBook and a MacBook Pro
have readings, naming the MacBook alone favours the exact match. Asking
for both models can return both readings. The desktop
[Changing facts](guides/housekeeping.md#changing-facts)
panel can record these observations directly.

```json
{
  "fact_key": "worker.production.version",
  "evidence": "runtime",
  "observed_at": "2026-12-20T01:00:00Z"
}
```

For comparable current claims Clio favours dated `runtime` evidence, then
`config` or `documentation`, `user`, `observation` or `session` and finally weaker records
or `inference`. With no `observed_at`, it uses the memory's update time.
Only the leading candidate for a non-empty `fact_key` survives in that
knowledge section. If equally strong observations at the same time disagree,
Clio withholds the claim. Use `clio continuity --fact-key KEY` to inspect it.
The labels are supplied by the writer. Verify the
original source before acting on the result.

Any-term search considers 1,000 Unicode characters and at most 12 terms. Tokens
containing `/` are excluded, including paths and URLs. Ticket/code identifiers
take priority; dates and times are not identifiers. Remaining terms use document
counts through FTS MATCH, including the index's stemming and accent folding.
Counts cover the whole index, including archived memories. A word that matches
none of the memories the search itself covers (its namespace, archive and
expiry filters) is dropped before the 12 are chosen; with
`scoring.scoped_terms` off nothing is dropped. Short queries retain their
matching behaviour apart from path exclusion.

Administrative exports and query-less recall (including kind/tag-only filters
and scoped browsing) do not update access counts or last-accessed dates.
Non-empty query recall remains tracked; existing access history is preserved.
Effectiveness attributes events to the memory's current namespace, falling back
to the event namespace only when the memory is absent. A global constraint shown
in a project brief counts under `global`, not the consuming project.

---

## Follow-up Attention (open loops)

`clio action` manages the attention lifecycle: follow-ups you committed to,
things you are waiting on, decisions still owed. Statuses are `open`,
`snoozed`, `resolved` and `cancelled`; resolved and cancelled are terminal.
Completing an item never rewrites the underlying memory — it records an event
and, with `--evidence`, a `resolved_by` link to the proof.

```sh
# Open attention with a new task memory, or on an existing memory
clio action add "Verify the deployment after release" --owner user --due 2026-08-01T00:00:00Z
clio action add --memory <id> --trigger project-session

# What needs attention now, and why (overdue, reminder_due, project_session, dormant)
clio action eligible

clio action list --status open
clio action snooze <id> --until 2026-08-15T00:00:00Z
clio action complete <id> --evidence <memory-id> --reason "shipped"
clio action cancel <id> --reason "obsolete"
clio action attach-external <id> --system things --ref <external-id>
clio action history <id>
```

`<id>` accepts either the attention item ID or the memory ID.

### Effectiveness (event-backed usefulness report)

Effectiveness reports sessions with no task-matched item and mean distinct
task-matched memories per session, using surfaced events labelled `Relevant
knowledge`. Only sessions beginning on or after the first task-match label are measured. It also reports
the fraction of unarchived memories carrying `valid_until` (including expired
rows). Historical raw distillation cap-hit and empty-response rates are not available from effectiveness reports:
checkpoint envelopes record stored/review IDs, not raw model output counts.

`clio effectiveness` reports whether the memory system is actually working:
confirmed checkpoints, attention lifecycle counts, stale open items, unique
automatic surfacings versus deliberate reads, unresolved contradictions,
consolidation freshness, external delivery states, review depth and any
corrupt rows. All reads are untracked — running the report never changes
recall ranking. Missing client-side data is reported as unavailable, never
as zero.

```sh
clio effectiveness            # auto-detected namespace
clio effectiveness --json     # structured output for dashboards
```

---

## Archiving & Deletion

```sh
clio archive <id>       # soft-archive (hidden, restorable)
clio unarchive <id>     # restore
clio delete <id>        # permanent delete of a single memory
```

---

## Namespace Management

Core semantic retrieval, namespace moves, statistics and activity filters accept
bare project names. The reserved `global` namespace is case-insensitive; names
with a colon retain their spelling. Migration 018 also normalises global casing.

```sh
# Check detected namespace
clio context

# List all namespaces
clio namespaces
```

Detection order: search all ancestors for the nearest `.clio-namespace` first,
then use the nearest `.git` marker, then the nearest `Cargo.toml` or
`package.json`, then `global`. An ancestor `.clio-namespace` therefore overrides
a nested package manifest.

### Cleanup (stale namespaces)

`cleanup` finds namespaces that are no longer useful and can purge them. It is
**dry-run by default** — pass `--execute` to actually delete, and a database
backup is always taken first.

```sh
# Dry run — show stale candidates and why they were flagged (all criteria)
clio cleanup

# Restrict to specific criteria
clio cleanup --stale-months 6      # no activity for 6 months
clio cleanup --archived            # every memory already archived
clio cleanup --folder-gone         # project:<slug> with no folder on disk

# Actually purge (backup taken first)
clio cleanup --folder-gone --execute
```

Criteria:
- **stale-months** — last activity older than N months (default from settings).
- **archived** — the namespace has no live memories (all archived).
- **folder-gone** — a `project:<slug>` namespace whose folder is not found under
  any configured dev root (a heuristic — see `cleanup.dev_roots` in settings).

With no criterion flag, all three are applied. The `global` namespace is never
flagged. See `reference/settings.md` for `cleanup.*` configuration.

### Repair (audited namespace and archive corrections)

`repair` is the private operator path for a reviewed, evidence-backed audit. It
is not a general editing command and is deliberately not exposed through MCP.
Manifest creation takes an online backup and works on that snapshot, so it does
not migrate or mutate the live database. Apply and rollback each take a fresh
validated backup before opening their atomic transaction.

```sh
# 1. Build and privately review a state-bound manifest
clio --json repair manifest \
  --plan /private/repair-intents.json \
  --output /private/repair-manifest.json \
  --backup-dir /private/backups

# 2. Apply only after reviewing the printed digest
clio --json repair apply \
  --manifest /private/repair-manifest.json \
  --confirm <exact-manifest-digest> \
  --rollback-output /private/repair-journal.json \
  --backup-dir /private/backups

# Re-export a committed journal if its file export failed
clio repair export \
  --transaction <repair-transaction-id> \
  --output /private/repair-journal.json

# Conditionally restore the recorded before-state
clio --json repair rollback \
  --transaction <repair-transaction-id> \
  --confirm <same-repair-transaction-id> \
  --rollback-output /private/rollback-journal.json \
  --backup-dir /private/backups
```

Backups, manifests and journals have mode `0600` on Unix. JSON outputs are
written atomically and are never overwritten with different content; backup
names remain unique even when several operations run in one second. A manifest
fails closed when repair-relevant memory state (`id`, namespace, semantic
`updated_at` or archive state), any link, or a target attention row differs
from the private snapshot. Once migration 015 exists, its generation also
detects memory, link and attention writes. Tags, embeddings and occurrences are
preserved but are not independently used as compare-and-swap tokens. Rollback
uses the narrower recorded after-state and complete touching-link set, so
unrelated later work does not prevent recovery. Permanent deletion is outside
this workflow.

### Consolidate (project memory)

`consolidate` rolls a namespace's atomic memories into a single AI-curated
"consolidated memory" document — a coherent, deduplicated summary of the
project. It is stored as a singleton memory per namespace (`kind = summary`,
upserted in place), and the session-start brief leads with it.

```sh
# Consolidate the current project (namespace auto-detected from cwd)
clio consolidate

# Consolidate a specific namespace
clio consolidate --namespace project:clio
```

The document is a **derived cache**: each run reconciles it from the current
atomic memories (no iterative self-editing, so it can't drift), and the atomic
memories are left untouched. Requires the capture pipeline to be enabled.

Triggers:

```sh
# Every namespace
clio consolidate --all

# Only namespaces with enough new memories since last run (the configured
# consolidate.auto_threshold) — cheap to run often, no-op when nothing's due
clio consolidate --if-due
clio consolidate --all --if-due
```

The Stop hook (see `clio-hooks`) runs `clio consolidate --if-due` after each
session that produced memories, so the consolidated document refreshes
automatically once a project accrues enough new material. The optional
Mac subscription adapter skips this call. Separate scheduled and explicit
consolidation commands can still incur API charges.

**Scheduling (macOS launchd):** to also refresh on a timer, drop a LaunchAgent
at `~/Library/LaunchAgents/com.clio.consolidate.plist` and
`launchctl load` it:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>com.clio.consolidate</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Users/YOU/.cargo/bin/clio</string>
        <string>consolidate</string>
        <string>--all</string>
        <string>--if-due</string>
    </array>
    <key>StartCalendarInterval</key>
    <dict><key>Hour</key><integer>6</integer><key>Minute</key><integer>0</integer></dict>
</dict>
</plist>
```

---

## Stats & Activity

```sh
clio stats
clio stats --namespace project:clio
clio activity
clio activity --namespace project:clio --limit 20
clio usage             # distillation token spend per day (default 30 days)
clio usage --days 7 --json
```

`usage` aggregates the token counts recorded on each checkpoint since
migration `014_checkpoint_usage`: calls, input tokens (with the cached
portion), output tokens and reasoning tokens per UTC day. Checkpoints that
predate recording — or whose best-effort stamp failed — appear in the
`unrecorded` column rather than being counted as zero-cost.

---

## Import & Export

```sh
# Export
clio export --output memories.jsonl
clio export --output memories.jsonl --namespace project:clio

# Import
clio import --input memories.jsonl

# With shared storage (Atlas) the command runs there, so a file path is
# refused; stream through this computer instead, or add --local.
clio export --output - > memories.jsonl
clio import --input - < memories.jsonl

# Migrate from AI assistants
clio migrate --source claude --file conversations.json
clio migrate --source chatgpt --file export.json
clio migrate --source claude --file conversations.json --classify --dry-run
```

---

## Embeddings

```sh
# Show embedding coverage
clio embed status

# Backfill missing embeddings and replace vectors from an old model
clio embed backfill

# Process more than the default 100 memories
clio embed backfill --batch-size 1000
```

---

## Settings

```sh
# View current settings
clio settings show

# Embedding providers
clio settings use-local                    # default, no API key needed
clio settings use-openai --api-key sk-...  # higher quality, needs key

# Capture pipeline
clio settings use-capture --api-key sk-... --model gpt-4o-mini
clio settings show-capture
clio settings set-capture-model gpt-5.6-luna

# Route shared operations through an SSH host
clio settings use-remote \
  --host atlas \
  --remote-db-path /home/ubuntu/.local/share/clio/memory.db \
  --mcp-binary /home/ubuntu/.local/bin/clio-mcp \
  --cli-binary /home/ubuntu/.local/bin/clio \
  --bridge-command /absolute/local/path/to/clio

# Return to local-only storage
clio settings disable-remote
```

After changing the embedding provider or model, restart MCP clients and run
`clio embed backfill` until all stale vectors have been replaced.

`settings show-capture` and `settings set-capture-model` follow a configured
shared route, so they read or update Atlas when run from a connected Mac.
`settings show` remains local because it also shows that Mac's route.

---

## Global Flags

| Flag | Description |
|---|---|
| `--db-path <path>` | Override database location |
| `--json` | JSON output |
| `--local` | Bypass a configured shared route for deliberate local maintenance |

Default DB: `~/Library/Application Support/clio/memory.db` (macOS)

---

## Related Documentation

- [Getting Started](getting-started.md) — full walkthrough with explanations
- [MCP Agent Setup](mcp-agent-setup.md) — connecting AI agents to Clio
- [Settings Reference](reference/settings.md) — all configuration keys and defaults
- [Schema Reference](reference/schema.md) — database structure
- [Documentation Index](README.md) — all available documentation
