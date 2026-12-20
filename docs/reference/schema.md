# Clio Schema

## Purpose

This document defines the storage contract for Clio, the Rust shared memory system. It exists so any coding agent can implement the core, CLI, MCP server, or Tauri app without inventing its own database rules.

This schema is the canonical persistence contract for phase one.

For user-facing documentation, see the [Getting Started Guide](../getting-started.md) or [CLI Reference](../cli-reference.md).

---

## Scope

This document covers:

- table design
- field semantics
- indexes
- full-text search strategy
- validation and invariants
- archive and upsert behaviour
- migration rules

This document does not define:

- MCP tool naming
- CLI flag syntax
- UI workflows

Those are covered elsewhere.

## Design Principles

- local-first
- human-inspectable
- easy to migrate
- strong default retrieval performance
- stable enough for multiple interfaces
- minimal enough to avoid premature complexity

## Storage Engine

Use SQLite.

Required capabilities:

- WAL mode
- FTS5
- foreign keys

Connection pragmas:

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA synchronous = NORMAL;
PRAGMA temp_store = MEMORY;
```

## High-Level Data Model

The system stores:

- memories as canonical records
- tags as normalised labels
- links as typed edges
- vector embeddings for semantic search (optional)
- migrations as DB version markers

Not yet stored:

- event history
- sync checkpoints
- user accounts

## Core Entities

## `memories`

The primary record type.

```sql
CREATE TABLE memories (
    id TEXT PRIMARY KEY,
    namespace TEXT NOT NULL DEFAULT 'global',
    kind TEXT NOT NULL DEFAULT 'note',
    title TEXT,
    summary TEXT,
    content TEXT NOT NULL,
    tags_text TEXT NOT NULL DEFAULT '',
    source TEXT,
    source_ref TEXT,
    confidence REAL,
    importance INTEGER NOT NULL DEFAULT 3,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    valid_from TEXT,
    valid_until TEXT,
    archived_at TEXT,
    last_accessed_at TEXT,
    access_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK (length(namespace) BETWEEN 1 AND 120),
    CHECK (length(kind) BETWEEN 1 AND 50),
    CHECK (title IS NULL OR length(title) <= 240),
    CHECK (summary IS NULL OR length(summary) <= 1000),
    CHECK (importance BETWEEN 1 AND 5),
    CHECK (confidence IS NULL OR (confidence >= 0.0 AND confidence <= 1.0))
);
```

### Field semantics

| Field | Meaning | Rules |
|---|---|---|
| `id` | opaque stable memory id | UUIDv7 preferred |
| `namespace` | logical scope | required, never empty |
| `kind` | memory type | required, never empty |
| `title` | short label | optional |
| `summary` | concise preview | optional |
| `content` | full durable content | required |
| `tags_text` | FTS helper text | derived from `memory_tags` |
| `source` | writing system | optional |
| `source_ref` | external idempotency key | optional |
| `confidence` | certainty of the memory | nullable decimal |
| `importance` | relative significance | integer 1..5 |
| `metadata_json` | extension payload | JSON object only |
| `valid_from` | not-before timestamp | nullable UTC string |
| `valid_until` | expiry/relevance end | nullable UTC string |
| `archived_at` | soft deletion marker | null means active |
| `last_accessed_at` | last time the memory was read by recall/get/search | nullable UTC string; null means never accessed |
| `access_count` | number of times the memory has been read | integer, default 0 |
| `created_at` | insert time | required UTC string |
| `updated_at` | last write time | required UTC string |

### Semantic rules

Dates supplied as `valid_from` or `valid_until` must be ISO-8601 dates or date-times (for example `2026-11-15` or `2026-11-15T12:00:00Z`); core remember and update reject unreadable values. Date-times use uppercase `T`, seconds below 60 and offsets within 14 hours so SQLite can interpret them.

- `content` is the only mandatory human payload field.
- `title` and `summary` are optional because some clients will store raw findings or notes.
- `metadata_json` must always decode to an object. Arrays and scalars are invalid.
- `valid_from` is advisory. `valid_until` is an expiry: once it has passed, the memory is left out of any read that asks to exclude expired rows. Resume briefs, the attention overview, link suggestions, ordinary recall, search, recent listings and context briefs exclude expired records by default. Desktop browse and archive lists include them. Expiry hides a memory; it never archives or deletes it, and clearing the field brings the memory back.
- Session distillation skips ordinary receipts and status notes. New completion evidence labelled `status` expires after 72 hours and temporary diagnoses labelled `debug` after 14 days. The review queue preserves the deadline in `metadata_json.valid_until`.
- For automatic current-state questions, optional `metadata_json.fact_key` groups competing records for the same fact. `evidence` declares the kind of source and `observed_at` gives its RFC 3339 timestamp. See [automatic briefs](../cli-reference.md#resume-pick-up-where-you-left-off).
- `source` and `source_ref` are optional individually, but only meaningful for upsert when both are set.

### Derived knowledge state

Reads derive `knowledge_state` from existing records, in the following order.
Neither this field nor the optional `superseded_by` requires a database column.

| State | Evidence |
|---|---|
| `archived` | The memory has an archive date. |
| `superseded` | At least one incoming `supersedes` link exists. Only a unique direct replacement is identified in `superseded_by`. |
| `disputed` | A `wrong` verdict applies to this revision, or a `contradicts` link connects it to another live, unexpired, unsuperseded memory. |
| `needs_verification` | A `stale` verdict applies, the record has expired or its consolidated summary is out of date. |
| `current` | None of the above apply. |

Default keyword, semantic, recent and linked reads exclude superseded records
before pagination. Direct ID reads and `include_archived` preserve history.
Expiry remains a separate filter.

### Recommended `kind` values

These are guidance, not a hard enum:

- `note`
- `fact`
- `decision`
- `summary`
- `task`
- `observation`
- `constraint`

## `memory_tags`

Normalised tags for filtering and FTS support.

```sql
CREATE TABLE memory_tags (
    memory_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (memory_id, tag),
    FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE,
    CHECK (length(tag) BETWEEN 1 AND 60)
);
```

### Tag rules

- tags are stored lowercase
- tags are trimmed
- tags are unique per memory
- tags are not globally registered in phase one

## `memory_links`

Typed edges between memory records.

```sql
CREATE TABLE memory_links (
    from_memory_id TEXT NOT NULL,
    to_memory_id TEXT NOT NULL,
    relationship TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    PRIMARY KEY (from_memory_id, to_memory_id, relationship),
    FOREIGN KEY (from_memory_id) REFERENCES memories(id) ON DELETE CASCADE,
    FOREIGN KEY (to_memory_id) REFERENCES memories(id) ON DELETE CASCADE,
    CHECK (length(relationship) BETWEEN 1 AND 60)
);
```

### Link semantics

- links are directional
- reciprocal links are not implied
- duplicate links of the same type between the same nodes are disallowed
- `metadata_json` allows future explanation or provenance of the edge
- graph reads preserve direction, relationship and metadata: linked recall
  returns each connected memory once with every edge context that reached it,
  and `repository::get_link_contexts` exposes both directions for one memory
- automatically persisted links always use the `auto:` prefix
  (`auto:relates_to`); typed relations are created by people (or accepted
  proposals), never silently by a model
- `supersedes` points from the replacement to the older memory. Both must be
  unarchived in the same namespace. The replacement must be current in the
  chain and unexpired. The older memory cannot have another replacement or
  an open or snoozed follow-up. Archiving the replacement keeps history hidden.
  Deletion fails if cascading the edge would revive a surviving predecessor.

The relationship vocabulary is open; these labels are documented and preferred:

- `relates_to`
- `same_as`
- `supports`
- `contradicts`
- `derived_from`
- `supersedes`
- `reverses`
- `references`
- `evidence_for`
- `follow_up_of`
- `blocks`
- `resolved_by`
- `implements`
- `continuation_of`

## `schema_migrations`

Tracks applied migrations.

```sql
CREATE TABLE schema_migrations (
    version TEXT PRIMARY KEY,
    applied_at TEXT NOT NULL
);
```

## `memory_embeddings`

Stores vector embeddings for semantic search. Added by migration `002_embeddings`.

```sql
CREATE TABLE memory_embeddings (
    memory_id TEXT PRIMARY KEY,
    model TEXT NOT NULL,
    dimensions INTEGER NOT NULL,
    embedding BLOB NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
);
```

### Field semantics

| Field | Meaning | Rules |
|---|---|---|
| `memory_id` | FK to `memories.id` | primary key, cascades on delete |
| `model` | embedding model name | e.g. `all-MiniLM-L6-v2`, `text-embedding-3-small` |
| `dimensions` | vector size | must match the model's output dimensionality |
| `embedding` | serialised f32 vector | little-endian 4 bytes per dimension |
| `created_at` | when the embedding was generated | ISO-8601 UTC string |

### Embedding rules

- exactly one embedding row per memory (INSERT OR REPLACE on re-embed)
- embedding is stored as a BLOB of little-endian f32 values (`dimensions × 4` bytes)
- the row is deleted automatically when the parent memory is deleted (`ON DELETE CASCADE`)
- a missing row means the memory has not been embedded yet; this is not an error
- the active backend is controlled by `clio-settings.json` alongside the database file
- semantic search and link suggestions compare only rows whose `model` and `dimensions` match the active backend
- after changing provider or model, restart MCP clients and run `clio embed backfill`; stale rows are ignored until replaced

### Semantic search query contract

Cosine similarity is computed in application code (no SQLite extension required):

```sql
SELECT e.memory_id, e.embedding
FROM memory_embeddings e
JOIN memories m ON m.id = e.memory_id
WHERE e.model = :active_model
  AND e.dimensions = :active_dimensions
  AND m.archived_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM memory_links s
                  WHERE s.to_memory_id = m.id AND s.relationship = 'supersedes')
  -- optionally: AND m.namespace = :namespace
;
```

All candidate rows are fetched and ranked in Rust. Results are sorted by cosine similarity descending before applying `LIMIT`.

## `working_memory_digests`

Migration `020_working_memory_digests` adds a derived cache with one row
per project. Working and long-term membership is computed at read time.
Moving between tiers leaves the original memory, FTS row and links intact.
Digest text stays outside the search index and uses no working slots.

| Column | Meaning |
|---|---|
| `namespace` | Project namespace, primary key |
| `generated_at` | UTC time of publication |
| `fingerprint` | SHA-256 of the ordered topics, member IDs and source revision timestamps |
| `model` | `local` or `gpt-4.1-mini` |
| `document_json` | Valid JSON containing sections and statements with source citations |

Clio rechecks the selected groups inside the publication transaction.
Reads verify the fingerprint against the current sources in one snapshot.
If the selection changed or disappeared, the read returns no digest.
On a delete or a change to content, summary, namespace, archive status or
metadata, triggers remove the old project's digest only if it contains
the affected memory ID.

## `working_memory_digest_runs`

Migration 020 also records the last scheduled hosted attempt per project.
An atomic insert or update reserves the primary key `namespace` and records
the UTC time in `claimed_at`. Another hosted `--if-due` run must wait
seven days even if the provider fails or a trigger removes the digest.
Manual runs without `--if-due` and local summaries skip this reservation.

## `distillation_receipts`

Migration 021 records direct capture results under the composite primary key
`(source, source_ref)`. The `results_json` field binds the selected positions
and stored or queued IDs to the original input. Retrying the same response
does not select more facts after a follow-up closes. Responses with more
than 64 raw items are rejected before the write transaction.

## `review_queue`

Holds captures awaiting human review before becoming durable memories. Added by migration `003_review_queue`; migration `008_review_source_ref` adds provenance-safe approval.

```sql
CREATE TABLE IF NOT EXISTS review_queue (
    id TEXT PRIMARY KEY,
    content TEXT NOT NULL,
    suggested_namespace TEXT NOT NULL DEFAULT 'global',
    suggested_kind TEXT NOT NULL DEFAULT 'note',
    suggested_title TEXT,
    suggested_summary TEXT,
    suggested_tags TEXT NOT NULL DEFAULT '',
    suggested_importance INTEGER NOT NULL DEFAULT 3,
    suggested_confidence REAL,
    source_route TEXT,
    source_ref TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'approved', 'rejected', 'edited')),
    created_at TEXT NOT NULL,
    reviewed_at TEXT,
    decision_receipt TEXT CHECK (decision_receipt IS NULL OR json_valid(decision_receipt))
);
CREATE INDEX IF NOT EXISTS idx_review_queue_status ON review_queue(status);
```

### Field semantics

| Field | Meaning | Rules |
|---|---|---|
| `id` | opaque review item id | UUIDv7 |
| `content` | original raw text | required |
| `suggested_namespace` | LLM-suggested namespace | default `global` |
| `suggested_kind` | LLM-suggested kind | default `note` |
| `suggested_title` | LLM-suggested title | optional |
| `suggested_summary` | LLM-suggested summary | optional |
| `suggested_tags` | space-separated suggested tags | default empty |
| `suggested_importance` | LLM-suggested importance | 1–5, default 3 |
| `suggested_confidence` | LLM classification confidence | nullable 0.0–1.0 |
| `source_route` | source preserved for the approved memory | optional (e.g. `capture`, `claude-code-session`) |
| `source_ref` | source reference preserved for approval | optional idempotency key |
| `metadata_json` | extension payload | JSON object |
| `status` | review state | `pending`, `approved`, `rejected`, `edited` |
| `created_at` | when the item was queued | ISO-8601 UTC |
| `reviewed_at` | when the item was reviewed | nullable ISO-8601 UTC |

### Review queue workflow

- Low confidence, inferred follow-ups, proposed revivals and possible changes to known facts can all trigger review.
- `groups` groups pending and edited rows by canonical namespace, kind and the current target of `metadata_json.possible_duplicate_of`. An ambiguous or circular chain keeps the original target key. Other proposals stand alone. No evidence rows are merged or removed.
- `proposal_revision` is derived from the proposal on read. An edit can compare it under the write lock even when there is no target memory.
- When a revival or canonical match has been deleted, `separate` checks the proposal revision and the missing match again. It creates an independent memory without upserting over another source match.
- Clio records completed comparisons in `decision_receipt` with the decision, revision and memory ID. Only this column permits retries. Older caller metadata cannot authorise a repeat decision.
- `same` records an occurrence and stores `confirmed_same_as` and `canonical_updated_at` in the approved review metadata. The approved wording applies only to that revision.
- `supersede` stores a replacement and links it to the older memory in the approval transaction. Both comparison actions recheck the proposal and current target before acting on one item.
- `approve` atomically converts the item to a memory via `repository::remember()` and sets status to `approved`
- approval preserves `source_route` as the memory's `source`, plus `source_ref` and metadata; it uses an upsert when both provenance fields are present
- approved memories are embedded when `auto_embed` is enabled
- `reject` sets status to `rejected` — the item remains in the table but is not converted
- `edit` updates suggested fields and sets status to `edited` — still requires approval
- An item whose `metadata_json` carries `revive_memory_id` is a revival proposal: a capture met content byte-identical to that archived memory. There is at most one open proposal per archived memory, whichever capture path saw it, and a follow-up seen with a later sighting is added to that proposal's metadata. `approve` un-archives the stored memory as it is, and clears its `valid_until` if that has already passed so the approved memory is visible; `edit` is refused with a message to approve and then update the memory. `reject` is final: later sightings are recorded as occurrences and nothing more is proposed for that memory, and no follow-up is opened on it
- A shared revival retains its original `resolves` target and distinct additional targets in `additional_resolves`. On approval, each eligible follow-up gets a reviewable candidate. None closes automatically.
- Setting `review_threshold` to `None` disables confidence-based routing only.

## `session_checkpoints`

Records the durable outcome of distilling one session delta exactly once. Added by migration `009_session_checkpoints`.

```sql
CREATE TABLE session_checkpoints (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    session_id TEXT NOT NULL,
    cursor INTEGER NOT NULL,
    namespace TEXT,
    branch TEXT,
    ticket TEXT,
    result_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_session_checkpoints_identity
    ON session_checkpoints(source, session_id, cursor);
```

### Field semantics

| Field | Meaning | Rules |
|---|---|---|
| `id` | opaque checkpoint id | UUIDv7 |
| `source` | capturing agent (e.g. `claude-session`) | required |
| `session_id` | client session identifier | required |
| `cursor` | monotonic transcript cursor for the delta's end | required, `>= 0` |
| `namespace` | requested namespace context | nullable |
| `branch` | git branch active during the session | nullable |
| `ticket` | ticket/issue identifier | nullable |
| `result_json` | Memory IDs, review-item IDs and completion evidence, including the compatibility fields `covered_targets` and `evidence_positions` | JSON without transcript text or secrets |
| `created_at` | when the checkpoint committed | ISO-8601 UTC |
| `model` | capture model that distilled this delta | nullable; added by `014_checkpoint_usage` |
| `input_tokens` | provider-reported prompt tokens | nullable; added by `014_checkpoint_usage` |
| `cached_input_tokens` | portion of `input_tokens` served from the provider's prompt cache | nullable; added by `014_checkpoint_usage` |
| `output_tokens` | provider-reported completion tokens | nullable; added by `014_checkpoint_usage` |
| `reasoning_tokens` | provider-reported hidden reasoning tokens | nullable; added by `014_checkpoint_usage` |

Usage columns are stamped best-effort after the checkpoint commits (fire-and-forget, like access tracking); `NULL` means the checkpoint predates recording, was replayed, or the stamp failed. Aggregate with `clio usage`.

### Checkpoint rules

- Each entry in `result_json.evidence` carries the follow-up memory ID in
  `target`, a zero-based item `position` and an optional review ID in
  `proposal`. A recount ignores rejected proposals before choosing the first
  surviving evidence for each target. Older envelopes without `evidence`
  use `covered_targets`, `evidence_positions` and the queued review IDs.
- The identity is `(source, session_id, cursor)`: a repeated or concurrently delivered key replays the stored `result_json` instead of storing new atoms.
- Normal capture rejects an unseen cursor older than the session's latest
  checkpoint. The CLI's explicit operator-recovery path may accept a retained
  older delta without changing the exact-key replay rule.
- The extracted memories, review items and checkpoint row commit in one transaction; any failure rolls back all of them. No partial session can persist.
- Model extraction and embedding happen strictly outside the write transaction; auto-embedding runs best-effort after commit.
- An intentionally empty extraction is a successful checkpoint and is never redistilled.
- Checkpoint rows are the replay proof — never delete them to tidy up.
- Per-atom provenance uses `source` plus `source_ref = {session_id}@{cursor}-{index}`, keeping the existing `UNIQUE(source, source_ref)` upsert rule intact.

## `attention_items`

One optional operational row per memory: something the user committed to, is waiting on, or must decide. Added by migration `010_attention_and_events`.

```sql
CREATE TABLE attention_items (
    id TEXT PRIMARY KEY,
    memory_id TEXT NOT NULL UNIQUE,
    namespace TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open'
        CHECK (status IN ('open', 'snoozed', 'resolved', 'cancelled')),
    owner TEXT,
    due_at TEXT,
    remind_at TEXT,
    trigger_kind TEXT,
    waiting_on TEXT,
    completion_condition TEXT,
    external_system TEXT,
    external_ref TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    resolved_at TEXT,
    FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
);

CREATE INDEX idx_attention_status ON attention_items(status, namespace);
```

### Attention rules

- Statuses are only `open`, `snoozed`, `resolved`, `cancelled`. Invalid transitions are validation errors, not no-ops; `resolved` and `cancelled` are terminal.
- Creation is idempotent per memory and commits atomically with its `attention_opened` event.
- New rows store `namespace` in canonical form (a bare `clio` becomes `project:clio`), and listing, eligibility and the overview accept a bare project name and treat it the same way. The overview also canonicalises a memory's namespace before matching it to the requested one, so a follow-up keeps its title when its memory still has the bare spelling. A pre-existing bare value that migration 018 did not rewrite keeps its spelling and is reached only by an unscoped listing.
- Completion never deletes or rewrites the source memory; it records a `resolved` event and, when evidence is supplied, a `resolved_by` link from the followed-up memory to the evidence memory.
- Resolving or cancelling a follow-up archives its memory in the same transaction when that memory's `kind` is `task`, so finished work stops ranking in recall. The attention row, its events and the `resolved_by` link are untouched and the memory is still fetched by ID. Memories of any other kind stay live.
- Eligibility (`overdue`, `reminder_due`, `project_session`, `dormant`) is a pure read returning a machine-readable reason; it mutates nothing, including access ranking.
- Existing `task`-kind memories remain valid without attention rows.

## `memory_events`

Append-only ledger of what happened to memories: surfaced, acknowledged, acted, snoozed, resolved. Added by migration `010_attention_and_events`.

```sql
CREATE TABLE memory_events (
    id TEXT PRIMARY KEY,
    idempotency_key TEXT,
    memory_id TEXT,
    namespace TEXT,
    actor TEXT,
    session_id TEXT,
    topic TEXT,
    event_type TEXT NOT NULL CHECK (length(event_type) BETWEEN 1 AND 40),
    reason TEXT,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_memory_events_idempotency
    ON memory_events(idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX idx_memory_events_memory ON memory_events(memory_id, created_at);
```

### Event rules

- `recall_missed` records a session's explicit report that a needed revision
  was absent. It stores no query and has no effect on ranking.
- `commitment_review` records a decision about a versioned task and its
  proposed evidence. A partial decision preserves the original task and
  stores the approved remaining wording. A full resolution uses the normal
  attention transition and evidence link in the same transaction.
- `lesson_approved` authorises one exact revision of a separately worded
  process in `topic:shared-lessons`. A normal edit cannot authorise a revision.

- Core validates `attention_opened`, `surfaced`, `acknowledged`, `acted`, `snoozed`, `dismissed`, `resolved`, `cancelled`, `external_attached`, `resolution_candidate`, `feedback`, `suggestion_rating`, `suggestion_reference` and `suggestion_preference`.
- A `suggestion_preference` event records `mute` or `unmute`. The latest preference for the memory ID applies across edits.
- Acknowledged `surfaced` events use actor `resume:ack`. New receipts carry `size_bytes` and `attention_updated_at` in metadata. Multiple reasons for the same delivery share one cost.
- Desktop ratings with a validated receipt store `metadata_json.delivery_id` to credit the exact delivery, even after another session receives the same revision.
- Numbered hook acknowledgements include `feedback_ref`, the original one-based `position` and delivery-time `importance` in metadata. A repeated delivery under a different number or receipt uses `suggestion_reference` to refer to its original acknowledgement. The delivery and agent rating still count once.
- `suggestion_rating` records desktop `unhelpful` or agent `useful` and `unhelpful` against `metadata_json.memory_updated_at` and `delivery_id`. Agent submissions use one idempotency key per delivery. This contributes to relevance reporting and leaves accuracy feedback unchanged.
- Feedback records `useful`, `wrong` or `stale` in `reason` and the reviewed revision in `metadata_json.memory_updated_at`. A session ID limits each memory to one verdict per session. Negative feedback invalidates the namespace's consolidated view.
- An `idempotency_key` makes a write a no-op when already recorded — automatic surfacing records at most one `surfaced` event per item, scope (session/topic), reason and item state.
- Events accompanying a state change share the state change's transaction; observational events are fire-and-forget and can never fail the parent operation.
- Events never mutate memories or their `access_count`/`last_accessed_at` ranking data.

## `memory_occurrences`

Append-only sightings of a canonical memory's content: repeated exact evidence strengthens one row instead of duplicating it, without losing provenance. Added by migration `011_occurrences_and_namespace_state`.

```sql
CREATE TABLE memory_occurrences (
    id TEXT PRIMARY KEY,
    memory_id TEXT NOT NULL,
    source TEXT,
    source_ref TEXT,
    session_id TEXT,
    occurred_at TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    FOREIGN KEY (memory_id) REFERENCES memories(id) ON DELETE CASCADE
);

CREATE INDEX idx_memory_occurrences_memory
    ON memory_occurrences(memory_id, occurred_at);

CREATE UNIQUE INDEX idx_memory_occurrences_provenance
    ON memory_occurrences(memory_id, source, source_ref)
    WHERE source IS NOT NULL AND source_ref IS NOT NULL;
```

### Occurrence rules

- The capture path records an occurrence for the first sighting and for every dedup hit, including a sighting of an archived memory; the partial unique index makes checkpoint replays and duplicate deliveries no-ops.
- Occurrence writes share their caller's capture/review transaction.
- `merge_memories` transfers occurrences to the kept memory before archiving the duplicate row; provenance collisions are dropped as duplicates.

## `namespace_state`

Per-namespace mutation generation, bumped by triggers on every memory, link, attention and occurrence write. Derived views (the consolidated singleton) store the generation as a freshness watermark; alternate adapters cannot forget invalidation because the triggers do it. Added by migration `011_occurrences_and_namespace_state`.

```sql
CREATE TABLE namespace_state (
    namespace TEXT PRIMARY KEY,
    generation INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
```

### Consolidation freshness

- The consolidated singleton's metadata carries `generation`, `consolidated_from`, `truncated` and the full structured `citations`.
- Every material statement must cite input memory IDs; invalid or uncited candidates are rejected and the previous view stays in place, visibly stale.
- `consolidation_is_stale` compares the stored watermark to the current generation; a pre-watermark (legacy) singleton always reads as stale.
- Consolidation uses current source memories only. Receipts, expired or superseded records and disputed or unverified claims are excluded.

## `delivery_outbox`

The state machine between one-tap approval and a *proved* external handoff (Things/Linear). Added by migration `012_delivery_outbox`.

```sql
CREATE TABLE delivery_outbox (
    id TEXT PRIMARY KEY,
    delivery_key TEXT NOT NULL UNIQUE,
    attention_id TEXT NOT NULL,
    destination TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'delivering', 'delivered', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    external_id TEXT,
    readback_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    delivered_at TEXT,
    FOREIGN KEY (attention_id) REFERENCES attention_items(id) ON DELETE CASCADE
);

CREATE INDEX idx_delivery_outbox_status ON delivery_outbox(status, destination);
```

### Delivery rules

- `delivery_key = {destination}:{attention_id}`: a duplicate approval replays the one record — never a second external item.
- `delivered` requires a verified read-back: the stable `external_id` plus `readback_json` evidence, stored atomically with the attention item's external reference.
- One verified external identity maps to one delivery: `(destination, external_id)` is unique (partial index), a conflicting confirmation is rejected with the colliding delivery named, and a replay is accepted only with the exact stored ID.
- Network/auth/create/read-back failure leaves the record retryable (`failed` → `retry` → `pending`) and the attention item open. A crash after the external create is visibly stuck in `delivering` and is NOT blindly retryable: reconcile with the destination first, then `confirm_delivery` with the found ID or `fail_delivery` with evidence nothing was created.
- External completion mirrors into Clio only by a stable external ID Clio itself recorded; a conflicting local terminal state is preserved and the disagreement recorded as an event.
- Credentials never enter this table, memory metadata, logs or payloads — adapters hold them in the user process.
- Destination adapters (the actual Things/Linear API code) are gated on proving each product's create + read-back contract live.

## Repair journal and store generation

Migration `015_memory_repair_journal` adds the private, operator-only repair
ledger. It exists for evidence-backed namespace corrections and archival, where
ordinary update commands would incorrectly advance the memory's semantic
`updated_at`.

`repair_transactions` stores one immutable header and the exact reviewed
manifest. `repair_journal_entries` stores ordered before/after state for every
memory, attention row and automatic link changed by that transaction. Update
and delete triggers reject changes to both tables. A rollback is a new linked
transaction; it never rewrites the forward journal.

```sql
CREATE TABLE repair_transactions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('repair', 'rollback')),
    manifest_digest TEXT NOT NULL,
    forward_transaction_id TEXT,
    manifest_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    committed_at TEXT NOT NULL,
    FOREIGN KEY (forward_transaction_id) REFERENCES repair_transactions(id)
);

CREATE TABLE repair_journal_entries (
    transaction_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    entity_type TEXT NOT NULL CHECK (entity_type IN ('memory', 'attention', 'link')),
    entity_key TEXT NOT NULL,
    operation TEXT NOT NULL CHECK (operation IN ('update', 'delete', 'insert')),
    before_json TEXT,
    after_json TEXT,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (transaction_id, sequence),
    UNIQUE (transaction_id, entity_type, entity_key),
    FOREIGN KEY (transaction_id) REFERENCES repair_transactions(id)
        ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED
);
```

The singleton `memory_store_state` generation is advanced by triggers for
memory, link and attention writes. Long-running adapters compare it before
serving a cached namespace list, so a write from another process cannot leave
that list stale until its time-to-live expires.

### Repair rules

- Manifest construction runs `PRAGMA quick_check` and captures exact target,
  attention and complete touching-link state from an online backup.
- Apply compares every captured entity before writing and uses one
  `BEGIN IMMEDIATE` transaction for mutation plus journal insertion.
- Namespace repair preserves content, tags, embeddings, occurrences,
  `created_at` and semantic `updated_at`.
- Only invalid `auto:relates_to` links may be removed; human-authored links are
  retained.
- Replay of the same manifest is a no-op; an identifier/content collision fails.
- Journal rows are inserted before their deferred-FK transaction header; the
  header closes the journal and a trigger rejects any later append.
- Rollback proceeds only when every affected entity still matches the committed
  after-state, and its inverse is itself journalled atomically.

## `work_runs` and `work_reports` (isolated proof)

Migration `016_work_reporting_proof` adds direct reporting storage for the
[disposable core proof](../work-reporting-proof.md). These records are independent
of memories, recall and acceptance authority. No installed adapter exposes them.

```sql
CREATE TABLE work_runs (
    source TEXT NOT NULL,
    run_id TEXT NOT NULL,
    project TEXT NOT NULL,
    task TEXT NOT NULL,
    session_id TEXT NOT NULL,
    worktree TEXT NOT NULL,
    previous_source TEXT,
    previous_run_id TEXT,
    PRIMARY KEY (source, run_id),
    UNIQUE (previous_source, previous_run_id),
    FOREIGN KEY (previous_source, previous_run_id) REFERENCES work_runs(source, run_id),
    CHECK ((previous_source IS NULL) = (previous_run_id IS NULL))
);

CREATE TABLE work_reports (
    id INTEGER PRIMARY KEY,
    source TEXT NOT NULL,
    run_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence >= 0),
    observed_at INTEGER NOT NULL CHECK (observed_at >= 0),
    received_at INTEGER NOT NULL CHECK (received_at >= observed_at),
    payload TEXT NOT NULL,
    UNIQUE (source, run_id, sequence),
    FOREIGN KEY (source, run_id) REFERENCES work_runs(source, run_id)
);
```

### Storage and read contract

- `(project, task)` groups task views; `(source, run_id)` identifies a reporting run.
- Sequence `0` registers a run. Its project, task, session and worktree cannot
  change. `previous_source` and `previous_run_id` retain its optional predecessor.
- A predecessor must already exist within the same project and task. The unique
  predecessor constraint permits one successor; previous reports remain readable.
- `payload` serialises the complete `WorkReport`, including title, revision,
  state, summary, next action, evidence references and evidence availability.
- `report` validates input, owns its write transaction and returns a receipt after
  commit. Caller-owned transactions are rejected; failed writes return no receipt.
- `(source, run_id, sequence)` is the report identity. Exact retries return the
  original receipt; changed duplicates fail. Core writes append reports without updates.
- History is ordered by sequence. The overview selects the highest sequence per
  run, including retained predecessors; arrival order cannot replace a newer sequence.
- These two report timestamps use **Unix seconds**, unlike Clio's text timestamps.
  Freshness uses `now - observed_at > stale_after_secs`; receipt replay cannot refresh it.
- Task freshness and evidence availability consider runs without successors.
  Disagreement in state, next actor or next step yields `conflict`, even when stale.
- A stale `running` report yields `reporting_missing`; `waiting` with next actor
  `user` yields `needs_user`. `implemented` is a reported claim, never human acceptance.

Core validation limits identifiers, title and revision to 240 characters, worktree
and each evidence reference to 2,000, summary and next step to 1,000, and evidence
to 32 references. Required text cannot be blank; text cannot contain NUL.
The primary and unique constraints provide the proof's indexes; no extra index is added.

## Indexes

Required indexes:

```sql
CREATE INDEX idx_memories_namespace ON memories(namespace);
CREATE INDEX idx_memories_kind ON memories(kind);
CREATE INDEX idx_memories_updated_at ON memories(updated_at DESC);
CREATE INDEX idx_memories_archived_at ON memories(archived_at);
CREATE INDEX idx_memories_source ON memories(source);

CREATE UNIQUE INDEX idx_memories_source_ref
    ON memories(source, source_ref)
    WHERE source IS NOT NULL AND source_ref IS NOT NULL;

CREATE INDEX idx_memories_last_accessed_at
    ON memories(last_accessed_at DESC)
    WHERE last_accessed_at IS NOT NULL;

CREATE INDEX idx_memory_tags_tag ON memory_tags(tag);
CREATE INDEX idx_memory_links_from ON memory_links(from_memory_id);
CREATE INDEX idx_memory_links_to ON memory_links(to_memory_id);

-- Migration 007: narrows the exact-content duplicate probe on the capture and
-- review paths by (namespace, content length) before the full comparison.
CREATE INDEX idx_memories_content_dedup ON memories(namespace, length(content));
```

### Index rationale

- `namespace`, `kind`, and `updated_at` support the most common recall filters
- `archived_at` supports the default active-only behaviour
- `source + source_ref` supports safe idempotent writes
- tag and link indexes support relationship and tag traversal later
- `(namespace, length(content))` prunes the content-dedup probe cheaply at scale
  without indexing full content

## Full-Text Search

Use FTS5 with the `memories` table as the content source.

```sql
CREATE VIRTUAL TABLE memory_fts USING fts5(
    title,
    summary,
    content,
    tags_text,
    content='memories',
    content_rowid='rowid',
    tokenize='porter unicode61'
);
```

### Why this FTS shape

- `title` carries strong intent
- `summary` improves short-result quality
- `content` is the main payload
- `tags_text` lets tags influence recall without complex joins

### Tokeniser behaviour

`tokenize='porter unicode61'` applies Porter stemming over Unicode-folded terms,
so queries match across inflections: `test` matches `tests`/`tested`/`testing`,
`run` matches `running`. The recall sanitiser quotes each term individually
(neutralising FTS operators), so multi-term queries are an implicit AND over
stemmed tokens. Boolean operators (`OR`, `NOT`) are not exposed to callers.

### Triggers

```sql
CREATE TRIGGER memories_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memory_fts(rowid, title, summary, content, tags_text)
    VALUES (new.rowid, new.title, new.summary, new.content, new.tags_text);
END;

CREATE TRIGGER memories_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memory_fts(memory_fts, rowid, title, summary, content, tags_text)
    VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_text);
END;

CREATE TRIGGER memories_au AFTER UPDATE ON memories BEGIN
    INSERT INTO memory_fts(memory_fts, rowid, title, summary, content, tags_text)
    VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_text);
    INSERT INTO memory_fts(rowid, title, summary, content, tags_text)
    VALUES (new.rowid, new.title, new.summary, new.content, new.tags_text);
END;
```

### Ranking guidance

Phase one should use BM25 or equivalent FTS5 ranking with a slight weighting preference toward:

1. title
2. summary
3. content
4. tags

Exact coefficients can vary slightly, but the implementation should document them and keep them consistent across interfaces.

## Query Contracts

These are behavioural expectations rather than the only allowed SQL.

## Search recall

Expected behaviour:

- search active memories by default
- allow filtering by namespace, kind, and tags
- sort primarily by relevance, secondarily by recency

Illustrative SQL:

```sql
SELECT m.*, bm25(memory_fts, 4.0, 2.0, 1.0, 0.5) AS rank
FROM memory_fts
JOIN memories m ON m.rowid = memory_fts.rowid
WHERE memory_fts MATCH :query
  AND m.archived_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM memory_links s
                  WHERE s.to_memory_id = m.id AND s.relationship = 'supersedes')

-- With temporal scoring enabled (default):
ORDER BY
  ((-bm25(memory_fts, 4.0, 2.0, 1.0, 0.5))
   * exp(-:decay * (julianday('now') - julianday(COALESCE(m.last_accessed_at, m.updated_at))))
   * (1.0 + min(0.5, :boost * ln(1.0 + CAST(m.access_count AS REAL))))
   * (CAST(m.importance AS REAL) / 3.0)
  ) DESC

-- With scoring disabled (decay_lambda = 0.0):
ORDER BY rank ASC, m.updated_at DESC

LIMIT :limit OFFSET :offset;
```

## Recent recall

Expected behaviour:

- no FTS query required
- active-only by default
- sorted by most recent update

```sql
SELECT *
FROM memories m
WHERE m.archived_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM memory_links s
                  WHERE s.to_memory_id = m.id AND s.relationship = 'supersedes')

-- With temporal scoring enabled:
ORDER BY
  (exp(-:decay * (julianday('now') - julianday(COALESCE(m.last_accessed_at, m.updated_at))))
   * (1.0 + min(0.5, :boost * ln(1.0 + CAST(m.access_count AS REAL))))
   * (CAST(m.importance AS REAL) / 3.0)
  ) DESC

-- With scoring disabled:
ORDER BY updated_at DESC

LIMIT :limit OFFSET :offset;
```

## Tag filtering

Match all tags:

```sql
SELECT m.*
FROM memories m
WHERE m.id IN (
    SELECT memory_id
    FROM memory_tags
    WHERE tag IN (:tag1, :tag2)
    GROUP BY memory_id
    HAVING COUNT(DISTINCT tag) = 2
);
```

Match any tags:

```sql
SELECT DISTINCT m.*
FROM memories m
JOIN memory_tags t ON t.memory_id = m.id
WHERE t.tag IN (:tag1, :tag2);
```

## Upsert Contract

When both `source` and `source_ref` are present and the caller requests upsert:

- use `idx_memories_source_ref` and SQLite conflict handling inside one write transaction
- if the key already exists, update that row in place
- preserve the original `id` and `created_at`
- replace tags and FTS state
- refresh `updated_at`

If no match exists:

- insert a new row

If only one of `source` or `source_ref` is present:

- do not attempt upsert
- treat the write as a normal insert unless the interface validation rejects it

## Archive Contract

Archive means:

- set `archived_at` to a UTC timestamp
- keep the record queryable when explicitly requested
- exclude it from default search and recent queries

Phase one should not expose hard delete in normal workflows.

## Timestamps

All timestamps should be stored as ISO-8601 UTC strings.

Format guidance:

```text
2026-03-02T19:15:00Z
```

Do not store local time zone offsets unless there is a strong reason to do so consistently everywhere.

## Namespace Rules

Namespaces are free-form strings but should follow these conventions:

- `global`
- `project:<slug>`
- `tool:<slug>`
- `person:<slug>`
- `topic:<slug>`

Guidance:

- namespaces must be explicit in user-facing tools
- interfaces may default to `global`
- code should not silently rewrite namespaces

## Export Contract

Phase one must support export to JSONL.

Each line represents one memory record:

```json
{
  "id": "01954d70-cf20-7d42-bb3b-ff2f0f0de123",
  "namespace": "project:ai",
  "kind": "decision",
  "title": "Use SQLite",
  "summary": "SQLite is the shared local store.",
  "content": "Shared memory should default to SQLite with WAL mode.",
  "tags": ["sqlite", "memory", "architecture"],
  "source": "codex",
  "source_ref": "design-001",
  "confidence": 0.93,
  "importance": 4,
  "metadata": {
    "origin": "planning-session"
  },
  "valid_from": null,
  "valid_until": null,
  "archived_at": null,
  "last_accessed_at": "2026-03-02T20:00:00Z",
  "access_count": 5,
  "created_at": "2026-03-02T19:15:00Z",
  "updated_at": "2026-03-02T19:15:00Z"
}
```

The export format should be easy for:

- backup
- migration
- test fixtures
- future sync

## Migration Policy

- every change ships as a new migration
- never edit an already-applied migration
- prefer additive changes
- document schema changes here before implementation
- if a breaking storage change becomes unavoidable, add a migration note and version bump

### Applied migrations

| Version | Contents |
|---|---|
| `001_initial` | `memories`, `memory_tags`, `memory_links`, all indexes, `memory_fts` virtual table, insert/update/delete triggers |
| `002_embeddings` | `memory_embeddings` table for vector embedding storage |
| `003_review_queue` | `review_queue` table for capture review workflow, `idx_review_queue_status` index |
| `004_access_tracking` | `last_accessed_at` and `access_count` columns on `memories`, partial index on `last_accessed_at` |
| `005_composite_indexes` | partial indexes for active namespace and kind filters |
| `006_scoped_recall_indexes` | active namespace/kind and review queue creation-time indexes |
| `007_content_dedup_index` | exact-content duplicate probe index |
| `008_review_source_ref` | `source_ref` column on `review_queue` |
| `009_session_checkpoints` | `session_checkpoints` table with unique `(source, session_id, cursor)` identity |
| `010_attention_and_events` | `attention_items` follow-up lifecycle table and append-only `memory_events` ledger |
| `011_occurrences_and_namespace_state` | `memory_occurrences` sightings, `namespace_state` mutation generation and its triggers |
| `012_delivery_outbox` | `delivery_outbox` verified external-handoff state machine |
| `013_delivery_external_identity` | unique `(destination, external_id)` on delivered outbox rows |
| `014_checkpoint_usage` | nullable model and token-usage columns on `session_checkpoints` |
| `015_memory_repair_journal` | immutable repair transaction/journal tables, rollback linkage and database-wide generation triggers |
| `016_work_reporting_proof` | isolated `work_runs` identities and `work_reports` receipts for direct reporting |
| `017_work_guidance` | receipt-scoped human acceptance and separately stored next-task recommendations |
| `018_canonical_attention_namespaces` | data only: rewrites a bare `attention_items.namespace` (`Scooda`) to `project:<slug>` when memories already exist under that project namespace, without changing `updated_at`; any other bare name is left as it is |
| `019_review_evidence_seek` | adds only `idx_review_evidence_seek` for paging pending and edited proposals with a text `possible_duplicate_of` by namespace, kind, target and creation order |
| `020_working_memory_digests` | adds the project digest cache, invalidation triggers and hosted attempt timestamps. No original memories are moved or rewritten. |
| `021_review_decisions` | adds decision receipts, indexes for pending reviews and legacy targets, and direct capture receipts. |

### Work guidance (migration 017)

`work_acceptances` stores one immutable JSON decision per implementation `receipt_id` (foreign key to `work_reports.id`). `work_recommendations` stores one JSON recommendation per `(project, parent_task)`, with `checked_at` guarding replacement order. Neither table rewrites agent receipts or registers a run. The local CLI owns these explicit writes; the core overview joins acceptance and filters recommendations whose proposed task already reports. See [work reporting](../work-reporting.md#human-acceptance-and-next-task-guidance-local-pilot).

## Invariants For Implementers

Any implementation is incorrect if it violates these rules:

- archived records appear in default recall
- tags and `tags_text` drift permanently out of sync
- CLI, MCP, and Tauri write different row shapes
- upsert creates duplicates when `source + source_ref` should match
- business logic lives outside the core and diverges by interface

## Testing Requirements

At minimum, the Rust implementation should test:

- migration bootstrap
- insert memory
- update via upsert
- FTS recall
- recent recall
- namespace filtering
- tag filtering with match-any and match-all
- archive hiding by default
- link creation
- JSONL export shape

## Future-Compatible Extensions

Reserved likely future tables:

- `memory_events` — edit history and change log
- `memory_sync_state` — checkpoint data for future sync
- `memory_collections` — named groupings across namespaces

These should not be added until a real use case exists.

## Acceptance Criteria

The schema is ready for coding agents when:

- it can be implemented directly as SQL migrations
- the core CRUD and recall flows are fully expressible
- the MCP contract can map to the stored entities without inventing new fields
- the Tauri app can browse and edit records using the same tables

---

## Related Documentation

- [MCP Contract](mcp-contract.md) — MCP tool and resource definitions
- [Settings Reference](settings.md) — configuration keys and defaults
- [Architecture](../../context/ARCHITECTURE.md) — system overview and crate boundaries
- [Documentation Index](../README.md) — all available documentation
