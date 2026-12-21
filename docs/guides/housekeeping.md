# Memory health

Open **Memory health** in Clio. The project review, quality report and
local housekeeping preview refresh independently.

## Project review

Choose a project to see recent changes, open commitments and a suggested
next step. **Open commitment** and **Open evidence** show the original
records. Check both before choosing and confirming an action.

- **Keep open** records that you reviewed this evidence.
- **Partly done** lets you edit or supply the remaining step. Use one
  line of up to 400 characters without links or private details.
  **Save next step** keeps the commitment open and updates future briefs.
- **Mark complete** links the evidence and closes the follow-up when
  you confirm. Clio archives an associated task and preserves its history.

If a save is uncertain, choose **Refresh** and inspect the latest records
before trying again. Capture counts and encrypted backup age come from
this Mac even when the connection is remote. **Present** only confirms
that Clio found a recent file. A recovery drill checks whether it works.

### Changing facts

In **Project review**, choose **Track a fact** to record a value you have
checked. Use a separate key for each device or place and setting, such as
`mac-mini.capture-limit` and `macbook-pro.capture-limit`. Enter the value
with its units and a short description of where you checked it. Leave out
private details and links.

For an earlier check, enter its date and time in UTC. Otherwise Clio uses
the time you choose **Review reading**. Check the project, key, value,
source and time before choosing **Save reading**. The preview saves nothing.

Select a recent fact and choose **Record new value** to add another reading
under the same key. **Current** shows the best supported reading and its
source. **History** includes up to 25 readings. An earlier check entered
later keeps its original date. Undated session reports show **Time unknown**
and cannot replace a dated reading.

If a save is unconfirmed, the preview stays open while Clio checks the
history. Choose **Reload history** if the connection failed. If history
already shows the same reading, choose **Done**. Otherwise check the
entries before choosing **Retry save** to send the original value, source
and time again. **Discard preview** closes the form without another write.

When the strongest observations disagree, the panel shows the competing
sources and leaves the current value blank. **Open source** checks that
the memory is still available in this project.

## Memory quality

Under **Recall insights**, choose a workspace or **All workspaces**. **Refresh quality** reads the
configured database. In remote mode a fresh read can reconnect to Atlas after
a dropped connection. Clio never switches silently to local data. If a write
fails with an uncertain outcome, refresh before deciding whether to retry it.

- **Suggestions shown** counts acknowledged deliveries over 30 days. Each
  session shown had at least one delivery. Silent sessions are unknown.
- **Unchanged repeats** counts further deliveries of the same known memory
  revision and attention state. Multiple reasons for one delivery count once.
- **Estimated tokens** divides measured bytes by four, rounded up. Older
  deliveries may have no size measurement.
- **Rated suggestions** counts each rated delivery once. **All feedback submissions**
  includes corrections and separate feedback from people and agents. A delivery alone says nothing about usefulness.
- **Current checks** counts overdue follow-ups, linked contradictions involving this workspace and
  extra copies of identical content within a workspace. These counts can
  differ from the broader checks in a saved preview.

Expand **Review recent and muted suggestions** and open a title to inspect
its source. **Useful**, **Wrong** and **Stale** rate the displayed version.
A new desktop rating replaces your previous one for ranking. Separate
warnings can remain. **Don’t suggest automatically** mutes a memory across
edits. **Unmute suggestions** reverses this. Deliberate search, overdue
items and due reminders remain available.

### What Clio learnt

Open the list to see up to twelve recent captures, their type, importance,
source and reason for keeping them. Older captures may lack a recorded
reason. Select a title to check or edit the memory. The list refreshes
when the drawer closes. Private and sensitive records are omitted.

### Private recall checks

Choose one workspace and enter a short question and the phrase you expect
to see. Use a non-sensitive example without links. **Save check** keeps
the example in the app’s private data folder on this Mac. Removing it
leaves any confirmed gap count in place. If a quality refresh fails,
your draft question, results and confirmations stay visible while you
remain in the same workspace.

**Run check** or **Run all** sends each question and phrase to the configured
Clio store, including Atlas in remote mode. Clio previews a fresh session.
It can use local embeddings, never a hosted embedding service. It checks
for the phrase in the selected workspace, ignoring case and respecting
word boundaries. A phrase match alone cannot judge the answer’s accuracy.

| Result | What to check |
|---|---|
| Answer shown | Open the source to verify the evidence. |
| Right source, answer left out | The full text contains the answer. The suggested excerpt missed it. |
| Possible missed source | Open the matching record. Confirm a miss only if it should have appeared. |
| No eligible source matched | Check other wordings. Confirm **Never captured** only if the information really was missing. |

Running checks leaves access counts, ratings and delivery figures unchanged.
Confirming the same result again counts only once. If the outcome changes
or a different source or revision matches, review it before confirming
another gap. Clio records the check ID, workspace and type of gap, plus
the source ID and revision for a missed record. The event contains
neither the question nor the expected phrase.

Clio skips damaged examples without changing their files. A folder with
unsafe permissions or a check that is a symbolic link still stops loading.

### Weekly recall

The session and prompt hooks ask the receiving agent to rate numbered
suggestions with `memory_rate_suggestions`. The agent can skip uncertain items.
No response means unknown. An agent rating affects this report only.
The Agents figures count their ratings independently, even after a desktop
review. Routine repeats cover waits, project and dormant reminders and
ordinary decisions and constraints. Other repeats include task matches
and critical rules.

Use **Rate suggestions** for optional manual review. Choose **Not helpful**
when a memory was accurate but irrelevant. Choose **Incomplete** if Clio
found the right source and omitted the answer from the excerpt. Both count
towards usefulness without changing ranking or clearing an accuracy warning.
If the same version arrives again while the panel is open, refresh before
rating the new suggestion.

Clio builds the table from existing delivery receipts and explicit ratings.
It records no extra prompt text and needs no scheduled job or model call.
The comparison totals the last four complete weeks and the four before
them. A week with few deliveries has proportionally less weight. Consumption
uses estimated tokens per measured delivery. The current partial week is
excluded from both periods.

**Show all 9 weeks** includes eight complete weeks and the current week.
Weeks begin on Monday at midnight UTC. Desktop ratings with a matching
receipt count towards the delivery week for up to 30 days. Agent ratings
and inferred matches have a seven-day window. The latest matching desktop
rating takes precedence. Otherwise the latest matching agent rating counts.

**Missed** counts [reported omissions](../cli-reference.md#feedback)
in the week they were reported, including sessions with no suggestions.
**Never captured** counts confirmed gaps in what was recorded. Zero means
nobody reported a gap. **Unknown** means the server did not provide the count.

Compare **Useful / rated** alongside **Rated / shown** in the same workspace.
For example, two useful ratings from two reviews tell us little about a
week with 200 suggestions. Look for sustained improvements across completed
weeks with similar coverage. Check repeats, suggestions per session and
measured token usage alongside the ratings. A smaller brief can still miss
important evidence. These figures cannot identify unreported omissions or
prove that a particular release caused a change.

### Try a recall comparison

The optional exercise uses nine fictional questions and saved excerpts
from [two CLI builds](../../scripts/bench/resume-eval.md#offline-quality-comparison).
Each version gets three questions and another three have no notes. The
versions stay hidden until the end. Compare correct answers, uncertainty
and elapsed time. Closing the exercise clears the results. Nothing leaves
the app. This small exercise cannot establish real-world agent accuracy.

## Local preview

Inspect the latest preview on this Mac. **Review conflicts** and
**Review older follow-ups** jump to filtered results when available.
Filter by workspace or check, then expand a suggestion to compare the evidence.
**Refresh preview** rereads the local report. It does not start another scan.

The scanner opens an existing SQLite snapshot read-only. It skips archived,
expired, future and superseded records. A generated project summary can be
identified as a citation to check, but is never used as evidence of a fix.
It never updates access counts, merges memories, archives projects or closes
follow-ups. Review the original sources before deciding what to change.

## Preview the 50-memory working set

This separate report shows what each project would keep in routine recall.
The default [working memory setting](../reference/settings.md#scoring) is
off. Generating or opening the report leaves it off.

From the checkout on the recovery Mac, use the new CLI and a fresh verified
Atlas copy. The recovery environment must already be configured.

```bash
(
  set -e
  . "$HOME/.config/clio/recovery.env"
  python3 -B scripts/housekeeping-preview.py --working-set --binary "$PWD/target/release/clio"
)
```

Open the timestamped `working-set-*.html` under
`~/Library/Application Support/Clio/Housekeeping`. It opens on the proposed
long-term records. Filter by project and review the rank, reason and full ID.
The summary filter shows related sources that could contribute to a digest.
The page works offline and has no apply action. Keep it and the matching
JSON private. This preview never calls a model, updates `latest.json` or
advances the regular housekeeping schedule.

For an existing, verified snapshot, set `snapshot` to its absolute path.
Choose a new destination for each report. Wait for the JSON export to finish.
The renderer accepts regular files up to 512 MiB. It sizes the read buffer
to the file and stops if it detects a change in size.

```bash
umask 077
work=$(mktemp -d)
target/release/clio --db-path "$snapshot" --json housekeeping working-set > "$work/plan.json"
python3 -B scripts/working-memory-report.py "$work/plan.json" "$work/plan.html"
```

### What would change

- **Working** holds up to 50 ordinary memories per project. Clio ranks them
  before applying filters or pagination.
- **Protected** includes tasks, preferences, constraints, open or snoozed
  follow-ups, existing project consolidations and records marked as pinned
  in shared storage. These use no working slots.
- **Long-term** holds the remaining current records. Keyword and semantic
  search can still find them. A deliberate search hit, useful feedback or
  an edit can bring an older record back into the working set.

Clio recalculates membership when it reads the project. It keeps the same
IDs, content, links and tags. It never archives a record to meet the cap.
Global knowledge stays outside the policy. Briefs keep their own item and
character limits. Automatic briefs cannot boost their own ranking.

To inspect one project, use `clio recall --namespace project:clio --tier long-term`.
The other choices are `working`, `protected` and `all`.
Omitting `--tier` follows the configured policy. `all` retains the usual
archive and expiry rules. Historical recall with `--include-expired` and
no explicit tier bypasses the working set.

### Optional long-term digests

After enabling working memory, generate a short, source-cited summary on
the database host. Set `db` to the existing database's absolute path.
The first command writes a separate cache. The second only reads it.

```bash
clio --local --db-path "$db" housekeeping digest --namespace project:clio --if-due
clio --local --db-path "$db" housekeeping digest --namespace project:clio --show
```

Clio selects up to five groups of two to five eligible long-term records
per project. It prefers directly linked records, then specific shared tags.
Local summaries use shorter existing summaries or source text and combine
identical statements. Each statement cites its sources. Originals remain
available under their existing IDs.

Use `--if-due` to reuse a digest when the selected sources and their
revisions still match and the cached model meets the request. Changed
sources can refresh locally straight away. Hosted generation still needs
an available weekly slot. Clio rechecks
the sources before publishing. A stale digest is hidden until refreshed.
Omit `--if-due` to regenerate a local digest for a single project.
MCP clients can read a current digest with the
[`long-term` context preset](../reference/mcp-contract.md#memory_context).

Only add `--model gpt-4.1-mini` to a single-project generation command when
the project is approved for hosted processing. This sends selected text
to the configured HTTPS capture provider in one paid request. It requires
capture to be enabled with an explicit API key. Review the sources first.
Filters can miss private details.

With `--if-due`, Clio reserves one hosted attempt per project for seven
days before contacting the provider. This prevents concurrent paid attempts.
Clio validates the hosted configuration before claiming the week. The
reservation survives a failed request or an invalidated digest. Scheduled
runs recheck whether a digest is due before publishing.
Omitting `--if-due` allows an immediate retry and may incur another charge.
The [optional weekly sweep](../operations/deployment.md#optional-weekly-project-digests)
always runs locally.

## What the checks mean

| Check | Evidence and limits |
|---|---|
| Duplicates | Matching wording or similar stored embeddings within one workspace. Semantic comparison requires matching models and dimensions. Tasks and open or snoozed follow-ups are protected. |
| Repositories | An explicit GitHub archive, or 60 days without a memory update and no match in complete inventories from both Macs and GitHub. Check for renames, transfers and projects without repositories. |
| Workflows | A procedure marked stale or a later memory describing a related change. Verify the current instructions at their source. |
| Conflicts | A contradiction link, opposing instructions or different limits. The scan can miss differently worded conflicts. Recency alone cannot settle them. |
| Newer evidence | A later fix, completion or reversal in the same project may change earlier guidance. Check both records and any cited summary passage. |
| Follow-ups | Open commitments unchanged for 30 days, with related later activity or acknowledged in at least three distinct sessions in 30 days since the last action. The check skips snoozed items and future reminders or due dates. Delivery alone never proves completion. |
| Facts to verify | From the monthly scan onwards, up to five eligible project facts per project last updated at least 90 days ago. Importance comes first, then age. Check the source before changing anything. |

Repeated reminders and facts due for verification stay local.

Follow-up and workflow checks can use a completed action followed by a
time clause, such as “Reconciliation was verified when finance closed
the ledger”. Neither “When reconciliation is verified, notify finance”
nor “Check whether reconciliation was verified” establishes completion.
The preview leaves the decision with the reviewer.

Every regular preview checks for newer evidence locally. A
`supersession` finding lists the earlier claim first, then the possible
resolution. A third entry identifies a project summary that cites the exact
earlier ID. Its body is withheld. These suggestions never go to a hosted
reviewer. The working-set preview remains a separate placement report.

The check compares the subject, identifiers, environment and dates. It
skips protected categories, shared pins, open follow-ups, private records
and disputed or stale evidence. It can miss paraphrases, mixed outcomes and
fixes described only in source control. A merged patch alone cannot prove
deployment. Confirm that the change covers the same case before linking a
replacement or marking that revision stale. Check the associated summary
separately. A suggestion never changes the original or grants approval.

Weekly and monthly previews compare up to 128 vector candidates per memory.
They warn when this limit applies and can miss similar wording.
Quarterly and historical previews check every eligible vector pair.
Exact wording and explicit contradiction links remain independent of that limit.

## Preview an existing snapshot

Use a verified, self-contained database copy. From the repository root on the
MacBook Pro, set `snapshot` to its absolute path. Keep reports private because
they contain memory excerpts and full identifiers.

```bash
umask 077
work=$(mktemp -d)
python3 -B scripts/housekeeping-inventory.py > "$work/inventory.json"
target/release/clio --db-path "$snapshot" --json housekeeping preview \
  --cadence historical --inventory "$work/inventory.json" > "$work/preview.json"
```

The CLI requires an explicit database path and prints the report to standard
output. Without an inventory it skips the repository check and warns you.
An incomplete inventory permits only explicit archive matches.

### Optional hosted review

The default scan uses no paid model. Only use the following option if you can
share filtered excerpts from the selected projects with the configured capture provider.
The local capture settings must enable the provider and supply credentials.

```bash
target/release/clio --db-path "$snapshot" --json housekeeping preview \
  --cadence historical --inventory "$work/inventory.json" \
  --review-namespace project:clio --review-limit 10 --terra > "$work/review.json"
```

This first command stays local. Inspect both excerpts in every proposed
pair in the private JSON report. If all are suitable for transmission,
repeat the command with `--approve-review` followed by the exact digest
in the report warning. Write the result to a different private file.
The approval covers the selected pairs, provider, model and escalation
choice. If these change, review a fresh local preview first.

Clio writes a private `review-*.json` progress file beside the snapshot
or in `--progress-dir`. The preview wrapper keeps it in the Housekeeping
folder, outside temporary scratch. Clio saves each verdict before the next
call, including a first opinion awaiting Terra. The file holds only pair
fingerprints, labels and the next position. Unrelated findings can move
without invalidating approval. Changes to either record ID, revision,
excerpt, destination or model require a fresh preview. Approvals and
partial reports from earlier versions require a new preview too.

After an interruption, find the most recent progress file matching the
approved digest. Repeat the approved command with `--resume-from` pointing
to that file and `--resume-review` set to its exact `resume_review` value.
Use a new output file. For example, `2@<digest>` resumes at the second
pair, `2:terra@<digest>` retries its second opinion and `done@<digest>`
rebuilds the report without another call. A request interrupted before
its response is saved may still incur a charge. The full report is
separate and can exceed the progress file's 64 KiB limit. The desktop
wrapper keeps its 16 MiB report limit and leaves the last completed
preview intact on failure.

Supply one `--review-namespace project:slug` flag per approved project.
This restricts hosted review. The local scan still covers all workspaces.
GPT-4.1 mini assesses up to 10 eligible pairs here. The limit of 1–100 pairs
applies across all selected projects combined.
Optional `--terra` sends each uncertain pair to Terra for one more opinion.
The model can only add a label. It cannot change a proposal or act on it.
Clio checks titles, excerpts and sources before sending a pair to either
model. Checks include Docker login passwords, Redis and Valkey authentication
arguments, access PINs, cookie headers and numeric recovery codes.
Marked private or sensitive records are withheld. Both records must explicitly
allow provider review. Earlier previews without this flag stay local.
Filtering may miss sensitive content. Review
the local preview first.

## Scheduled previews on the MacBook Pro

Install once on the designated recovery Mac. Configure [encrypted Atlas recovery](../operations/deployment.md#off-host-backups-and-independent-checks)
first, including `~/.config/clio/recovery.env`, private scratch storage and the
decryption identity. Check SSH access to `atlas` and `mini` and authenticate
the GitHub CLI. Inventory coverage is limited to the development roots listed
in the inventory script and repositories visible to that account.

From the repository root, use the release CLI and keep the helpers together.

```bash
umask 077
cargo build --locked --release -p clio-cli --no-default-features
reports="$HOME/Library/Application Support/Clio/Housekeeping"
install -d -m 700 "$reports" "$reports/bin"
install -m 700 target/release/clio "$reports/bin/clio"
install -m 600 scripts/{clio-recovery,housekeeping-preview,housekeeping-inventory,working-memory-report}.py "$reports/bin/"
agent="$HOME/Library/LaunchAgents/com.clio.housekeeping.plist"
install -m 600 scripts/com.clio.housekeeping.plist "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
launchctl print "gui/$(id -u)/com.clio.housekeeping"
```

The agent checks at login and daily at 06:35 local time. It takes a fresh
encrypted snapshot from Atlas when a scan is due. It verifies the temporary
copy on the Mac. Scheduled runs never call a paid model.

- **Weekly** checks duplicates, conflicts, newer evidence and follow-ups.
- **Monthly** adds repositories and workflows.
- **Quarterly** runs all six checks with deeper similarity matching.

The scheduler uses UTC calendar boundaries, runs the most comprehensive due
check and defaults to quarterly depth without a previous report.
If an old report has an invalid timestamp or malformed warnings, the scheduler regenerates it at
quarterly depth. It rejects new reports with malformed warnings before publication.
To refresh all six checks manually, run the historical preview.

```bash
(
  . "$HOME/.config/clio/recovery.env"
  python3 -B "$HOME/Library/Application Support/Clio/Housekeeping/bin/housekeeping-preview.py" --historical
)
```

The desktop reads `~/Library/Application Support/Clio/Housekeeping/latest.json`.
The same directory holds timestamped historical reports and the latest report
for each scheduled interval. Check the preview date and `last-run.log` if an
expected update is missing.
