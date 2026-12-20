# Settings Reference

All configuration keys in `clio-settings.json`. The file lives alongside the database (e.g. `~/Library/Application Support/clio/clio-settings.json` on macOS). Missing keys fall back to defaults via `#[serde(default)]`.

## Top-Level Keys

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `embeddings` | object | `{ "provider": "local", "model": "all-MiniLM-L6-v2" }` | Embedding backend configuration |
| `auto_embed` | bool | `true` | Automatically embed memories on write |
| `capture` | object | see below | LLM-based capture pipeline |
| `context` | object | see below | Namespace auto-detection |
| `scoring` | object | see below | Temporal relevance scoring |
| `daemon` | object | see below | Always-on daemon |
| `attention` | object | see below | Follow-up attention lifecycle policy |
| `remote` | object? | `null` | Optional shared SSH route used by local adapters |

## embeddings

Three variants (tagged by `provider`):

**Local (default)**

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `provider` | string | `"local"` | Backend type |
| `model` | string | `"all-MiniLM-L6-v2"` | ONNX model name (384 dimensions) |

**OpenAI**

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `provider` | string | `"openai"` | Backend type |
| `api_key` | string? | `null` | API key (falls back to the environment — see [API key resolution](#api-key-resolution)) |
| `model` | string | `"text-embedding-3-small"` | Model name (1,536 dimensions) |
| `base_url` | string? | `null` | Optional base URL override for proxies |

**Disabled**

| Key | Type | — | Description |
|-----|------|---|-------------|
| `provider` | string | `"disabled"` | Turns off all embedding functionality |

The MCP server creates its embedding backend at process start. After changing
the provider or model, restart each MCP client, then run:

```sh
clio embed backfill
```

Semantic search and link suggestions compare only embeddings whose model and
dimensions match the active backend. Backfill replaces missing or stale rows;
repeat it with an appropriate `--batch-size` until every memory is refreshed.

## capture

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Whether the capture pipeline is active |
| `api_key` | string? | `null` | OpenAI-compatible API key (falls back to the environment — see [API key resolution](#api-key-resolution)) |
| `base_url` | string | `"https://api.openai.com/v1"` | API endpoint |
| `model` | string | `"gpt-4o-mini"` | Classification model |
| `review_threshold` | float? | `null` | Confidence below this routes to review queue; `null` disables review |

Capture defaults to silence for routine sessions and unchanged recurring work.
The prompt asks for new knowledge, corrections, outstanding commitments and
completion evidence. Receipts and ordinary status notes belong in project logs.
Older responses containing them still parse, but storage skips them.

One distillation retains up to three knowledge items. Explicit commitments
can extend the total to five (`capture::MAX_KNOWLEDGE_ATOMS`). A session has a
budget of five new knowledge items across checkpoints, including pending and
edited proposals (`checkpoint::SESSION_KNOWLEDGE_BUDGET`). Repeat sightings,
explicit commitments and the first piece of evidence per known open or
snoozed follow-up in a session do not use this budget. The follow-up must
belong to the same workspace or be global. Both checkpoints and
`clio distill` record stored evidence as a `resolution_candidate` for human
review. The follow-up stays open or snoozed. Completion evidence marked
`status` expires after 72 hours. Temporary diagnostic evidence marked `debug`
expires after 14 days. Missing or unknown lifetimes default to `durable`.
Decisions, preferences, constraints, tasks and records with attention stay
durable. These limits apply to new distillations and checkpoints. Existing
expiry dates are unchanged.

When `clio distill` receives a source reference, each item keeps its original
position in the model response. Retrying the same response preserves that
reference even if Clio now skips an earlier item.

An exact repeat records a sighting. A wording variant explicitly confirmed
as the same fact can also record a sighting while the reviewed version stays
current. Changes to a matching topic are proposed for review. Changed numbers
or negative wording can flag a possible conflict. No such flag automatically
replaces existing knowledge.

## API key resolution

Every setting that takes an `api_key` resolves it in this order, using the first
value that is present and not blank:

1. The `api_key` in settings.
2. `OPENAI_API_KEY_CLIO` — a key used only by Clio.
3. `OPENAI_API_KEY` — the shared key, **with a warning** on stderr.

Prefer `OPENAI_API_KEY_CLIO`. A key shared with other tools cannot be attributed
in provider billing, so there is no way to tell what Clio itself is costing. Step
3 exists so existing installs keep working; the warning names the caller
(`capture`, `openai embeddings`, `auto-title`) so it is clear which part of Clio
reached for the shared key.

Whitespace is trimmed from configured and environment keys. A blank value is
treated as absent, so resolution falls through to the next step instead of
sending an unauthenticated request.

Change only the model, without replacing the API key or endpoint:

```sh
clio settings set-capture-model gpt-5.6-luna
```

Show the active shared capture configuration without displaying credentials:

```sh
clio settings show-capture
```

On a Mac configured with `settings use-remote`, both commands use Atlas. The
desktop app exposes the same control under **Settings > Capture model** and
preserves the API key, endpoint and review threshold. Its suggested values are
the benchmarked `gpt-4.1`, `gpt-5.6-luna` and `gpt-5.6-terra` models, but the
field accepts another OpenAI-compatible model ID for future comparisons.

The Tauri app and the CLI see the change immediately. Other running MCP
processes reload non-embedding settings within 30 seconds; they do not need a
restart.

Use `capture --model <model> --dry-run` or `distill --model <model> --dry-run`
for a one-off comparison that does not change the active setting. Add
`--metrics` to include latency and provider-reported token usage; for
`distill` it also reports `knowledge_items_returned`, the number of knowledge
items the model returned before the cap was applied.

### Desktop control suitability

The desktop app currently changes only `capture.model`. Other suitable future
controls are `capture.review_threshold`, auto-title behaviour, recall scoring,
namespace auto-detection, consolidation thresholds and cleanup defaults. They
are non-secret values with immediate, understandable effects.

Keep API keys and provider endpoints out of the desktop interface. Embedding
provider/model changes require client restarts and a vector backfill; remote
route changes can disconnect the app; daemon settings are local-only and need a
daemon restart. Those settings should remain guided CLI or deployment tasks
unless the app also implements their full validation and recovery workflows.

## context

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auto_detect` | bool | `true` | Auto-detect namespace from working directory |

## scoring

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `working_memory` | bool | `false` | Restrict routine project recall to up to 50 working memories plus protected knowledge. Enables project digests. |
| `decay_lambda` | float | `0.01` | Exponential decay rate (0.0 = disabled, 0.01 = 75% at 30 days) |
| `access_boost_weight` | float | `0.1` | Weight for access frequency boost (0.0 = disabled) |
| `min_similarity` | float | `0.35` | Lowest cosine similarity a semantic search result may have. Weaker matches are dropped, so an unrelated query returns nothing rather than the least-bad guess. `0.0` disables the floor |
| `scoped_terms` | bool | `true` | A long any-word query keeps its 12 rarest terms, counted across the whole store. `true` first drops the words that match none of the memories the search covers (namespace, archive and expiry filters applied). `false` keeps them, which lets filler that is rare everywhere but absent from the project push the project's own words out |
| `fusion` | bool | `true` | Fused retrieval for a resume brief's Relevant knowledge and for semantic search (`memory_search`, `clio search`): the top 30 of any-word keyword search and the top 30 of semantic search (more of each when a search asks for more than 30 results) are merged by rank position (reciprocal rank fusion, constant `fusion_k`), so neither a BM25 score nor a cosine needs scaling. Without a usable embedding backend the keyword results are returned on their own, with no error. With a remote embedding provider (`embeddings.provider` other than `local`) this sends the query text, which for a prompt-time `clio resume --query` is the start of the user's prompt, to that provider on every call; the local model sends nothing. `false` restores keywords alone in the brief and vectors alone in search |
| `fusion_budget_ms` | int | `1000` | Time allowed for embedding the query and scanning the vectors. Past it, fused retrieval returns the keyword result. `0` removes the limit |
| `fusion_k` | float | `10.0` | The rank fusion constant: an item scores `1 / (fusion_k + position)` in each list that holds it. At 60 (the value the method was published with) any item found by both sides outranks every item found by one, which with lists of 30 buried each side's best results under weak agreement lower down. At 10 the first few results of one side compete with it |
| `identifiers_first` | bool | `true` | In fused retrieval, a keyword match containing an identifier the query names (a ticket id such as `SCO-123`, or a name with `_` or `::`) ranks ahead of the merged order. A memory that names the identifier is about it, and rank fusion alone would place it below every memory both sides half-agree on |
| `quiet_similarity` | float | `0.45` | Fused retrieval returns nothing for a namespace when the most similar memory in it is below this cosine similarity **and** no keyword match either shares three of the query's chosen terms (all of them, when the query has fewer) or contains an identifier the query names. Any-word matching always finds something; with nothing close in meaning and no agreement between the query's words, that something is noise. An exact identifier match is never quietened. One agreeing match opens the gate for every match in that namespace; keeping only the matches that agree on their own account was measured and scored worse. The rule needs the semantic side to have run and compared at least one memory: with `fusion` off, a missing backend, a failed embedding, an overrun budget or a store without embeddings, nothing is quietened. `0.0` switches the rule off |
| `dedup_similarity` | float | `0.85` | While a resume brief chooses its Relevant knowledge, a candidate is skipped when its stored embedding is at least this similar to an item already chosen, and the next candidate takes the slot. Uses stored vectors only, and compares them only when the same model produced both. Where the two have no vectors to compare (one has none, or it is unreadable, or the models differ), the same title makes a copy; a shared title does not when the vectors disagree, because different facts are often filed under one heading. Applies to the brief's Relevant knowledge, not to `memory_search` or `clio search` results. `0.0` keeps copies |
| `importance_clamp` | float | `3.0` | Bound on how far importance moves a ranking score. The importance multiplier is `importance / 3` (0.33 for importance 1, 1.67 for importance 5); it is clamped to `1/x ..= x`. `3.0` leaves it whole, `1.25` holds it to 0.8–1.25, `1.0` (or less) ignores importance. Applies wherever the composite score is used: keyword recall, recent listings and semantic results. Has no effect when `decay_lambda` is `0.0`, which disables the whole composite |

### Project working memory

Review the [private preview](../guides/housekeeping.md#preview-the-50-memory-working-set)
before enabling `scoring.working_memory` on the database host. Turning the
setting off restores unrestricted routine recall. Neither transition rewrites
the original memories. The switch alone never schedules work or calls a model.

With the switch on, unqueried recall, background resume sections and project
briefs use the working set. A text query can still find long-term knowledge.
The cap applies per `project:` namespace before sorting and pagination.
Tasks, constraints, preferences, open or snoozed follow-ups and the project
consolidation stay eligible outside the cap. A shared `pinned` tag or
`metadata.pinned: true` also protects a record. Desktop-only pins remain
local to their browser storage.

Clio ranks ordinary records by update time, adjusting by seven days per
importance point above or below three. A deliberate read in the last 14
days on this revision substitutes the read time plus 14 days. A useful
verdict adds 30 days. Records flagged wrong or stale rank behind others.
Feedback applies only to the reviewed revision. Automatic briefs never
count as deliberate reads. The normal result ordering still applies
within the selected tier.

## daemon

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Whether the daemon is active |
| `inbox_paths` | string[] | `[]` | Directories to watch for inbox drop files |
| `socket_path` | string? | platform default | Unix domain socket path |
| `log_dir` | string? | platform default | Rolling log file directory |
| `http_port` | int? | `null` | Reserved compatibility field; currently ignored. The daemon exposes no HTTP listener |
| `auto_link` | object | see below | Auto-link inference settings |
| `maintenance` | object | see below | Periodic backup / integrity jobs |

### daemon.auto_link

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Whether auto-link inference is active |
| `threshold` | float | `0.80` | Cosine similarity threshold for linking |
| `interval_secs` | int | `3600` | Seconds between inference passes |
| `max_links_per_memory` | int | `3` | Maximum inferred links a memory may hold in **total degree** — both directions, across all passes. A link is created only while both endpoints are below the cap; recall walks edges both ways, so total degree is what the cap must bound |
| `batch_size` | int | `50` | Memories processed per pass |
| `exclude_kinds` | string[] | `["receipt"]` | Memory kinds skipped as both source and target — see below |

`exclude_kinds` keeps boilerplate out of the link graph. Receipts are per-session
write-ups of what was done; they share a great deal of phrasing, so they attract
each other on similarity while carrying little conceptual content. Measured on live
data at threshold 0.6, receipts averaged 4.86 links each against 2.03 for `fact` —
the most substantive kind was the least connected, and receipts accounted for
roughly a third of all link mass.

An explicit `clio suggest-links` request is unaffected and still considers every
candidate: a person asking for suggestions should not have results withheld.

### daemon.maintenance

Periodic local jobs run by the daemon. Intervals default to `0` (disabled); set
one to opt in. Both jobs are pure-local — no network, no LLM. (Consolidation is
not run here; it is triggered per session by the session-stop hook.)

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `backup_interval_secs` | int | `0` | Seconds between database backups (`0` = off). E.g. `604800` for weekly |
| `backup_max_backups` | int | `7` | Timestamped backups to retain |
| `integrity_interval_secs` | int | `0` | Seconds between integrity checks, log-only (`0` = off) |

`clio daemon status` reports `backup_scheduler` and `integrity_scheduler` only
when their corresponding intervals are non-zero. It never reports an HTTP route.

## remote

Set with `clio settings use-remote`. When present, normal CLI data commands,
session hooks, generated MCP client configurations and Tauri use the remote
database. `clio --local` bypasses the route. The daemon remains local-only.

| Key | Type | Description |
|-----|------|-------------|
| `host` | string | SSH host or alias |
| `db_path` | string | Absolute database path on the remote host |
| `mcp_binary` | string | Absolute `clio-mcp` path on the remote host |
| `cli_binary` | string | Absolute `clio` path on the remote host |
| `bridge_command` | string | Absolute local `clio` path used by MCP and Tauri |

## cleanup

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `stale_months` | int | `6` | A namespace with no activity for this many months is "stale by age" |
| `dev_roots` | string[] | `["~/Development", "~/Projects", "~/Code", "~/dev", "~/src"]` | Roots scanned for the "folder gone" heuristic; `~` expands to `$HOME` |
| `record_cwd` | bool | `true` | Record the working directory in memory metadata at capture time, for reliable future path matching |

## consolidate

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `auto_threshold` | int | `10` | Consolidate a namespace automatically once it has this many new memories since the last consolidation (used by `clio consolidate --if-due`) |

## attention

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `dormant_days` | int | `14` | Days an open attention item may sit untouched before eligibility reports it as `dormant`. `0` disables dormancy surfacing |
| `max_age_days` | int | `14` | Days an open attention item may sit untouched before session briefs and `action eligible` stop surfacing it. Items with a due date or reminder are exempt. `0` disables the cap. With the defaults, `dormant_days` never fires because the cap hides the item first: raise `max_age_days` above `dormant_days` to see `dormant` items |

## Example

```json
{
  "embeddings": { "provider": "local", "model": "all-MiniLM-L6-v2" },
  "auto_embed": true,
  "capture": {
    "enabled": true,
    "api_key": "sk-...",
    "base_url": "https://api.openai.com/v1",
    "model": "gpt-4o-mini",
    "review_threshold": 0.7
  },
  "context": { "auto_detect": true },
  "scoring": { "decay_lambda": 0.01, "access_boost_weight": 0.1, "min_similarity": 0.35 },
  "daemon": {
    "enabled": true,
    "inbox_paths": ["~/clio-inbox"],
    "auto_link": {
      "enabled": true,
      "threshold": 0.80,
      "interval_secs": 3600,
      "batch_size": 50
    }
  },
  "remote": null
}
```

---

## Related Documentation

- [Resource Limits](../resource-limits.md) — sizing constraints and thresholds
- [Schema Reference](schema.md) — database table definitions
- [Getting Started](../getting-started.md) — setup walkthrough
