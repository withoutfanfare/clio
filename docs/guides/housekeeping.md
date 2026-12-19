# Memory health

Open **Memory health** in Clio to inspect the latest preview on this Mac.
Filter by workspace or check, then expand a suggestion to compare the evidence.
**Refresh preview** rereads the local report. It does not start another scan.

The scanner opens an existing SQLite snapshot read-only. It skips archived,
expired, future and superseded records and generated consolidation summaries.
It never updates access counts, merges memories, archives projects or closes
follow-ups. Review the original sources before deciding what to change.

## What the checks mean

| Check | Evidence and limits |
|---|---|
| Duplicates | Matching wording or similar stored embeddings within one workspace. Semantic comparison requires matching models and dimensions. Tasks and open or snoozed follow-ups are protected. |
| Repositories | An explicit GitHub archive, or 60 days without a memory update and no match in complete inventories from both Macs and GitHub. Check for renames, transfers and projects without repositories. |
| Workflows | A procedure marked stale or a later memory describing a related change. Verify the current instructions at their source. |
| Conflicts | A contradiction link, opposing instructions or different limits. The scan can miss differently worded conflicts. Recency alone cannot settle them. |
| Follow-ups | Open commitments unchanged for 30 days or with related later activity. The check skips snoozed items and future reminders or due dates. Related activity alone cannot prove completion. |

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

Supply one `--review-namespace project:slug` flag per approved project.
This restricts hosted review. The local scan still covers all workspaces.
GPT-4.1 mini assesses up to 10 eligible pairs here. The limit of 1–100 pairs
applies across all selected projects combined.
Optional `--terra` sends each uncertain pair to Terra for one more opinion.
The model can only add a label. It cannot change a proposal or act on it.
Clio checks titles, excerpts and sources before sending a pair to either
model. It skips pairs containing recognised credentials in command arguments
or numeric recovery codes. Filtering may miss sensitive content. Review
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
install -m 600 scripts/{clio-recovery,housekeeping-preview,housekeeping-inventory}.py "$reports/bin/"
agent="$HOME/Library/LaunchAgents/com.clio.housekeeping.plist"
install -m 600 scripts/com.clio.housekeeping.plist "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
launchctl print "gui/$(id -u)/com.clio.housekeeping"
```

The agent checks at login and daily at 06:35 local time. It takes a fresh
encrypted snapshot from Atlas when a scan is due. It verifies the temporary
copy on the Mac. Scheduled runs never call a paid model.

- **Weekly** checks duplicates, conflicts and follow-ups.
- **Monthly** adds repositories and workflows.
- **Quarterly** runs all five checks with deeper similarity matching.

The scheduler uses UTC calendar boundaries, runs the most comprehensive due
check and defaults to quarterly depth without a previous report.
To refresh all five checks manually, run the historical preview.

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
