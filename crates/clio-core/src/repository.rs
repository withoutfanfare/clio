use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{ClioError, Result};
use crate::models::*;
use crate::validate;

// ---------------------------------------------------------------------------
// Remember (insert / upsert)
// ---------------------------------------------------------------------------

/// Store a new memory or upsert an existing one.
///
/// The insert (or update) and tag writes are wrapped in a savepoint so that
/// a failure in any step rolls back the entire operation atomically.
pub fn remember(
    conn: &Connection,
    input: &RememberInput,
    settings: &crate::settings::Settings,
) -> Result<Memory> {
    // Store bare names under `project:` so one project never splits in two.
    let canonical;
    let input = match crate::context::canonical_namespace(&input.namespace) {
        ns if ns != input.namespace => {
            canonical = RememberInput {
                namespace: ns,
                ..input.clone()
            };
            &canonical
        }
        _ => input,
    };
    validate::remember_input(input)?;

    let tags = normalise_tags(&input.tags);
    let tags_text = tags.join(" ");
    let metadata_str = serde_json::to_string(&input.metadata)?;
    let now = now_utc();

    // Resolve the title: explicit > AI-generated > string-based extraction.
    let title = crate::title::resolve_title(input.title.clone(), &input.content, settings);

    // Let SQLite arbitrate source/reference conflicts atomically. A separate
    // SELECT-then-INSERT races when two MCP processes create the same source
    // reference at once.
    if input.upsert && input.source.is_some() && input.source_ref.is_some() {
        let proposed_id = new_id();
        let owns_transaction = conn.is_autocommit();
        conn.execute_batch(if owns_transaction {
            "BEGIN IMMEDIATE"
        } else {
            "SAVEPOINT remember_upsert"
        })?;
        let result = (|| -> Result<Memory> {
            let stored_id: String = conn.query_row(
                "INSERT INTO memories (id, namespace, kind, title, summary, content, tags_text,
                    source, source_ref, confidence, importance, metadata_json,
                    valid_from, valid_until, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT DO UPDATE SET
                    namespace = excluded.namespace,
                    kind = excluded.kind,
                    title = excluded.title,
                    summary = excluded.summary,
                    content = excluded.content,
                    tags_text = excluded.tags_text,
                    source = excluded.source,
                    source_ref = excluded.source_ref,
                    confidence = excluded.confidence,
                    importance = excluded.importance,
                    metadata_json = excluded.metadata_json,
                    valid_from = excluded.valid_from,
                    valid_until = excluded.valid_until,
                    updated_at = excluded.updated_at
                 RETURNING id",
                params![
                    proposed_id,
                    input.namespace,
                    input.kind,
                    title,
                    input.summary,
                    input.content,
                    tags_text,
                    input.source,
                    input.source_ref,
                    input.confidence,
                    input.importance,
                    metadata_str,
                    input.valid_from,
                    input.valid_until,
                    now,
                    now,
                ],
                |row| row.get(0),
            )?;

            conn.execute(
                "DELETE FROM memory_tags WHERE memory_id = ?1",
                params![stored_id],
            )?;
            insert_tags(conn, &stored_id, &tags, &now)?;
            get_raw(conn, &stored_id)
        })();

        return match result {
            Ok(memory) => {
                crate::db::finish_transaction(conn, owns_transaction, "remember_upsert")?;
                Ok(memory)
            }
            Err(e) => {
                crate::db::rollback_transaction(conn, owns_transaction, "remember_upsert");
                Err(e)
            }
        };
    }

    let id = new_id();

    conn.execute_batch("SAVEPOINT remember_insert")?;
    let result = (|| -> Result<()> {
        conn.execute(
            "INSERT INTO memories (id, namespace, kind, title, summary, content, tags_text,
                source, source_ref, confidence, importance, metadata_json,
                valid_from, valid_until, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                id,
                input.namespace,
                input.kind,
                title,
                input.summary,
                input.content,
                tags_text,
                input.source,
                input.source_ref,
                input.confidence,
                input.importance,
                metadata_str,
                input.valid_from,
                input.valid_until,
                now,
                now,
            ],
        )?;
        insert_tags(conn, &id, &tags, &now)?;
        Ok(())
    })();

    match result {
        Ok(()) => crate::db::finish_transaction(conn, false, "remember_insert")?,
        Err(e) => {
            crate::db::rollback_transaction(conn, false, "remember_insert");
            return Err(e);
        }
    }

    get_raw(conn, &id)
}

#[allow(clippy::too_many_arguments)]
fn update_existing(
    conn: &Connection,
    id: &str,
    input: &RememberInput,
    tags: &[String],
    tags_text: &str,
    metadata_str: &str,
    now: &str,
    expected_updated_at: Option<&str>,
) -> Result<Memory> {
    let changed = conn.execute(
        "UPDATE memories SET namespace = ?1, kind = ?2, title = ?3, summary = ?4,
            content = ?5, tags_text = ?6, source = ?7, source_ref = ?8,
            confidence = ?9, importance = ?10, metadata_json = ?11,
            valid_from = ?12, valid_until = ?13, updated_at = ?14
         WHERE id = ?15 AND (?16 IS NULL OR updated_at = ?16)",
        params![
            input.namespace,
            input.kind,
            input.title,
            input.summary,
            input.content,
            tags_text,
            input.source,
            input.source_ref,
            input.confidence,
            input.importance,
            metadata_str,
            input.valid_from,
            input.valid_until,
            now,
            id,
            expected_updated_at,
        ],
    )?;
    if changed == 0 {
        return Err(ClioError::Conflict(format!(
            "memory {id} changed after it was read; fetch the latest record and retry"
        )));
    }

    // Replace tags after the guarded record update succeeds.
    conn.execute("DELETE FROM memory_tags WHERE memory_id = ?1", params![id])?;
    insert_tags(conn, id, tags, now)?;
    get_raw(conn, id)
}

pub(crate) fn find_by_source_ref(conn: &Connection, source: &str, source_ref: &str) -> Result<Option<String>> {
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM memories WHERE source = ?1 AND source_ref = ?2",
            params![source, source_ref],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id)
}

/// Fetch a memory by its `(source, source_ref)` provenance pair, if present.
pub fn get_by_source_ref(
    conn: &Connection,
    source: &str,
    source_ref: &str,
) -> Result<Option<Memory>> {
    match find_by_source_ref(conn, source, source_ref)? {
        Some(id) => Ok(Some(get(conn, &id)?)),
        None => Ok(None),
    }
}

fn insert_tags(conn: &Connection, memory_id: &str, tags: &[String], now: &str) -> Result<()> {
    if tags.is_empty() {
        return Ok(());
    }

    // Single multi-row INSERT instead of per-tag loop.
    let row_placeholders: Vec<String> = (0..tags.len())
        .map(|i| {
            let base = i * 3 + 1;
            format!("(?{}, ?{}, ?{})", base, base + 1, base + 2)
        })
        .collect();

    let sql = format!(
        "INSERT OR IGNORE INTO memory_tags (memory_id, tag, created_at) VALUES {}",
        row_placeholders.join(", ")
    );

    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::with_capacity(tags.len() * 3);
    for tag in tags {
        param_values.push(Box::new(memory_id.to_string()));
        param_values.push(Box::new(tag.clone()));
        param_values.push(Box::new(now.to_string()));
    }

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();

    conn.execute(&sql, param_refs.as_slice())?;

    Ok(())
}

fn normalise_tags(tags: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<String> = tags
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty() && seen.insert(t.clone()))
        .collect();
    out.sort_unstable();
    out
}

// ---------------------------------------------------------------------------
// Update
// ---------------------------------------------------------------------------

/// Update an existing memory by ID with the provided fields.
pub fn update(
    conn: &Connection,
    id: &str,
    patch: &UpdateInput,
    _settings: &crate::settings::Settings,
) -> Result<Memory> {
    let owns_transaction = conn.is_autocommit();
    conn.execute_batch(if owns_transaction {
        "BEGIN IMMEDIATE"
    } else {
        "SAVEPOINT memory_patch"
    })?;

    let result = (|| -> Result<Memory> {
        let existing = get_raw(conn, id)?;
        if patch
            .expected_updated_at
            .as_deref()
            .is_some_and(|expected| expected != existing.updated_at)
        {
            return Err(ClioError::Conflict(format!(
                "memory {id} changed after it was read; fetch the latest record and retry"
            )));
        }
        if patch.namespace.is_none()
            && patch.kind.is_none()
            && patch.title.is_none()
            && patch.summary.is_none()
            && patch.content.is_none()
            && patch.tags.is_none()
            && patch.source.is_none()
            && patch.source_ref.is_none()
            && patch.confidence.is_none()
            && patch.importance.is_none()
            && patch.metadata.is_none()
            && patch.valid_from.is_none()
            && patch.valid_until.is_none()
        {
            return Ok(existing);
        }

        let input = RememberInput {
            // Canonical, as `remember` stores it, so an update cannot move a
            // memory to a bare name that recall will not look under.
            namespace: patch
                .namespace
                .as_deref()
                .map(crate::context::canonical_namespace)
                .unwrap_or_else(|| existing.namespace.clone()),
            kind: patch.kind.clone().unwrap_or_else(|| existing.kind.clone()),
            title: patch.title.clone().unwrap_or(existing.title),
            summary: patch.summary.clone().unwrap_or(existing.summary),
            content: patch
                .content
                .clone()
                .unwrap_or_else(|| existing.content.clone()),
            tags: patch.tags.clone().unwrap_or(existing.tags),
            source: patch.source.clone().unwrap_or(existing.source),
            source_ref: patch.source_ref.clone().unwrap_or(existing.source_ref),
            confidence: patch.confidence.unwrap_or(existing.confidence),
            importance: patch.importance.unwrap_or(existing.importance),
            metadata: patch.metadata.clone().unwrap_or(existing.metadata),
            valid_from: patch.valid_from.clone().unwrap_or(existing.valid_from),
            valid_until: patch.valid_until.clone().unwrap_or(existing.valid_until),
            upsert: false,
        };
        validate::remember_input(&input)?;

        let tags = normalise_tags(&input.tags);
        let tags_text = tags.join(" ");
        let metadata_str = serde_json::to_string(&input.metadata)?;
        update_existing(
            conn,
            id,
            &input,
            &tags,
            &tags_text,
            &metadata_str,
            &now_utc(),
            patch.expected_updated_at.as_deref(),
        )
    })();

    match result {
        Ok(memory) => {
            crate::db::finish_transaction(conn, owns_transaction, "memory_patch")?;
            Ok(memory)
        }
        Err(error) => {
            crate::db::rollback_transaction(conn, owns_transaction, "memory_patch");
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Get
// ---------------------------------------------------------------------------

/// Fetch a single memory by id.
/// Return the id of a non-archived memory in `namespace` with byte-identical
/// content, if one exists. Used to suppress duplicate writes on the capture and
/// review-approval paths. Archived memories are excluded here; the capture path
/// handles an archived twin via [`find_archived_duplicate`], proposing revival
/// for review while keeping the original hidden.
pub fn find_content_duplicate(
    conn: &Connection,
    namespace: &str,
    content: &str,
) -> Result<Option<String>> {
    // `length(content) = length(?2)` lets the (namespace, length(content)) index
    // prune candidates before the full content comparison.
    let id = conn
        .query_row(
            &format!("SELECT id FROM memories m
             WHERE namespace = ?1 AND length(content) = length(?2) AND content = ?2
               AND archived_at IS NULL {}
             ORDER BY created_at ASC LIMIT 1", crate::knowledge::CURRENT_SQL),
            params![namespace, content],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(id)
}

/// A historical claim seen again needs review against its replacement.
pub(crate) fn find_superseded_duplicate(
    conn: &Connection,
    namespace: &str,
    content: &str,
) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT m.id FROM memories m
         WHERE m.namespace = ?1 AND length(m.content) = length(?2) AND m.content = ?2
           AND EXISTS (SELECT 1 FROM memory_links s WHERE s.to_memory_id = m.id
                       AND s.relationship = 'supersedes')
         ORDER BY m.updated_at DESC, m.id LIMIT 1",
        params![namespace, content], |row| row.get(0),
    ).optional()?)
}

/// Return the id of an **archived** memory in `namespace` with byte-identical
/// content, if one exists (and no live twin does). The capture path uses this to
/// propose revival for review while leaving the archived duplicate hidden.
pub fn find_archived_duplicate(
    conn: &Connection,
    namespace: &str,
    content: &str,
) -> Result<Option<String>> {
    let id = conn
        .query_row(
            "SELECT id FROM memories
             WHERE namespace = ?1 AND length(content) = length(?2) AND content = ?2
               AND archived_at IS NOT NULL
             ORDER BY created_at ASC LIMIT 1",
            params![namespace, content],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(id)
}

pub fn get(conn: &Connection, id: &str) -> Result<Memory> {
    let memory = get_raw(conn, id)?;

    // Fire-and-forget access tracking.
    if let Err(e) = touch_accessed(conn, &[id]) {
        tracing::warn!("access tracking failed in get: {e}");
    }

    Ok(memory)
}

/// Fetch a single memory by id without triggering access tracking.
///
/// Use this for internal lookups (existence checks, linked memory resolution)
/// where we don't want to inflate access_count.
/// A live memory in `namespace` with the same kind and title (ignoring case
/// and surrounding spaces), if one exists.
pub fn find_title_duplicate(
    conn: &Connection,
    namespace: &str,
    kind: &str,
    title: &str,
) -> Result<Option<String>> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!("SELECT id FROM memories m
             WHERE namespace = ?1 AND kind = ?2 AND archived_at IS NULL
               AND lower(trim(title)) = lower(?3) {}
             ORDER BY updated_at DESC LIMIT 1", crate::knowledge::CURRENT_SQL),
            params![namespace, kind, title],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn get_raw(conn: &Connection, id: &str) -> Result<Memory> {
    crate::db::read_snapshot(conn, || get_raw_rows(conn, id))
}

fn get_raw_rows(conn: &Connection, id: &str) -> Result<Memory> {
    let mut stmt = conn.prepare(
        "SELECT id, namespace, kind, title, summary, content, tags_text,
                source, source_ref, confidence, importance, metadata_json,
                valid_from, valid_until, archived_at, created_at, updated_at,
                last_accessed_at, access_count
         FROM memories WHERE id = ?1",
    )?;

    let raw = stmt
        .query_row(params![id], row_to_memory_raw)
        .optional()?
        .ok_or_else(|| ClioError::NotFound(id.to_string()))?;

    let mut memory = row_to_memory(raw)?;
    crate::knowledge::annotate(conn, [&mut memory])?;
    Ok(memory)
}

/// Check whether a memory exists by ID. Lightweight — no row parsing.
fn exists(conn: &Connection, id: &str) -> Result<bool> {
    let found: Option<i32> = conn
        .query_row("SELECT 1 FROM memories WHERE id = ?1", params![id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(found.is_some())
}

/// Verify a memory exists, returning NotFound if it doesn't.
fn require_exists(conn: &Connection, id: &str) -> Result<()> {
    if exists(conn, id)? {
        Ok(())
    } else {
        Err(ClioError::NotFound(id.to_string()))
    }
}

/// Internal row struct matching the DB columns before tag resolution.
struct MemoryRow {
    id: String,
    namespace: String,
    kind: String,
    title: Option<String>,
    summary: Option<String>,
    content: String,
    tags_text: String,
    source: Option<String>,
    source_ref: Option<String>,
    confidence: Option<f64>,
    importance: i32,
    metadata_json: String,
    valid_from: Option<String>,
    valid_until: Option<String>,
    archived_at: Option<String>,
    created_at: String,
    updated_at: String,
    last_accessed_at: Option<String>,
    access_count: i32,
}

fn row_to_memory_raw(row: &rusqlite::Row) -> rusqlite::Result<MemoryRow> {
    Ok(MemoryRow {
        id: row.get(0)?,
        namespace: row.get(1)?,
        kind: row.get(2)?,
        title: row.get(3)?,
        summary: row.get(4)?,
        content: row.get(5)?,
        tags_text: row.get(6)?,
        source: row.get(7)?,
        source_ref: row.get(8)?,
        confidence: row.get(9)?,
        importance: row.get(10)?,
        metadata_json: row.get(11)?,
        valid_from: row.get(12)?,
        valid_until: row.get(13)?,
        archived_at: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        last_accessed_at: row.get(17)?,
        access_count: row.get(18)?,
    })
}

fn row_to_memory(raw: MemoryRow) -> Result<Memory> {
    // Parse tags from the denormalised tags_text column — avoids a per-row query.
    let tags: Vec<String> = if raw.tags_text.is_empty() {
        Vec::new()
    } else {
        let mut t: Vec<String> = raw.tags_text.split_whitespace().map(String::from).collect();
        t.sort();
        t
    };
    let metadata: serde_json::Value = serde_json::from_str(&raw.metadata_json)?;
    Ok(Memory {
        id: raw.id,
        namespace: raw.namespace,
        kind: raw.kind,
        title: raw.title,
        summary: raw.summary,
        content: raw.content,
        tags,
        source: raw.source,
        source_ref: raw.source_ref,
        confidence: raw.confidence,
        importance: raw.importance,
        metadata,
        valid_from: raw.valid_from,
        valid_until: raw.valid_until,
        archived_at: raw.archived_at,
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        last_accessed_at: raw.last_accessed_at,
        access_count: raw.access_count,
        knowledge_state: Default::default(),
        superseded_by: None,
        useful: false,
    })
}

// ---------------------------------------------------------------------------
// Recall (FTS + recent + filters)
// ---------------------------------------------------------------------------

/// Ordinary recall retries an empty multi-word search with any-word matching.
/// A scoped retry considers the combined project and global result first.
/// The boolean reports widening without changing the serialised result contract.
pub fn recall_ordinary(
    conn: &Connection,
    query: &RecallQuery,
    scope: Option<&str>,
) -> Result<(RecallResult, bool)> {
    let run = |q: &RecallQuery| match scope {
        Some(namespace) => recall_scoped(conn, q, namespace),
        None => recall(conn, q),
    };
    let result = run(query)?;
    let widened = result.total == 0 && !query.match_any_term
        && query.query.as_deref().is_some_and(|q| q.split_whitespace().nth(1).is_some() && sanitise_fts_query_any(q) != sanitise_fts_query(q));
    if widened {
        // Loose any-word matches are not evidence of use; counting them
        // would feed junk into the access signal that ranking reads.
        Ok((run(&RecallQuery { match_any_term: true, skip_access_tracking: true, ..query.clone() })?, true))
    } else {
        Ok((result, false))
    }
}

/// Search or list memories according to the query parameters.
///
/// When `include_links` is true, linked memories are appended to the results
/// with a `linked_from` indicator showing which result memory they are linked from.
pub fn recall(conn: &Connection, query: &RecallQuery) -> Result<RecallResult> {
    // A bare project name finds the same memories as its `project:` form.
    let canonical;
    let query = match query.namespace.as_deref().map(crate::context::canonical_namespace) {
        Some(ns) if Some(ns.as_str()) != query.namespace.as_deref() => {
            canonical = RecallQuery {
                namespace: Some(ns),
                ..query.clone()
            };
            &canonical
        }
        _ => query,
    };
    // Warnings are derived from the stored row, so they must describe the same
    // version of it. Access tracking writes, and stays outside the snapshot.
    let result = crate::db::read_snapshot(conn, || {
        let mut result = if let Some(ref fts_query) = query.query {
            recall_fts(conn, fts_query, query)?
        } else {
            recall_recent(conn, query)?
        };
        crate::knowledge::annotate(conn, result.items.iter_mut().map(|item| &mut item.memory))?;
        if query.include_links {
            append_linked_memories(conn, &mut result, query)?;
        }
        Ok(result)
    })?;

    // Fire-and-forget access tracking for all returned items. Automatic
    // surfacing (resume briefs) opts out so it cannot train its own ranking.
    if !query.skip_access_tracking && query.query.as_deref().is_some_and(|q| !q.trim().is_empty()) {
        let ids: Vec<&str> = result.items.iter().map(|i| i.memory.id.as_str()).collect();
        if let Err(e) = touch_accessed(conn, &ids) {
            tracing::warn!("access tracking failed in recall: {e}");
        }
    }

    Ok(result)
}

// ---------------------------------------------------------------------------
// Access tracking
// ---------------------------------------------------------------------------

/// Record access for the given memory IDs. Updates `last_accessed_at` and
/// increments `access_count`. Throttled: skips the update if the memory was
/// accessed within the last 60 seconds.
pub fn touch_accessed(conn: &Connection, ids: &[&str]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }

    // Process in chunks of 500 to avoid oversized SQL parameter lists.
    for chunk in ids.chunks(500) {
        touch_accessed_chunk(conn, chunk)?;
    }

    Ok(())
}

fn touch_accessed_chunk(conn: &Connection, ids: &[&str]) -> Result<()> {
    let now = now_utc();

    // Batch update: single UPDATE with IN clause and throttle check in WHERE.
    let placeholders: String = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let now_idx = ids.len() + 1;

    let sql = format!(
        "UPDATE memories \
         SET last_accessed_at = ?{now_idx}, access_count = access_count + 1 \
         WHERE id IN ({placeholders}) \
           AND (last_accessed_at IS NULL \
                OR (julianday(?{now_idx}) - julianday(last_accessed_at)) * 86400.0 > 60.0)"
    );

    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = ids
        .iter()
        .map(|id| -> Box<dyn rusqlite::types::ToSql> { Box::new(id.to_string()) })
        .collect();
    params.push(Box::new(now));

    let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();

    conn.execute(&sql, param_refs.as_slice())?;

    Ok(())
}

/// Fetch all outgoing links for multiple memory IDs in a single query.
fn get_links_bulk(conn: &Connection, memory_ids: &[String]) -> Result<Vec<MemoryLink>> {
    get_links_bulk_directed(conn, memory_ids, false)
}

/// Fetch all incoming links for multiple memory IDs in a single query.
fn get_links_bulk_incoming(conn: &Connection, memory_ids: &[String]) -> Result<Vec<MemoryLink>> {
    get_links_bulk_directed(conn, memory_ids, true)
}

fn get_links_bulk_directed(
    conn: &Connection,
    memory_ids: &[String],
    incoming: bool,
) -> Result<Vec<MemoryLink>> {
    if memory_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders: String = (1..=memory_ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let column = if incoming {
        "to_memory_id"
    } else {
        "from_memory_id"
    };
    let sql = format!(
        "SELECT from_memory_id, to_memory_id, relationship, metadata_json, created_at
         FROM memory_links WHERE {column} IN ({placeholders}) ORDER BY created_at"
    );
    let params: Vec<Box<dyn rusqlite::types::ToSql>> = memory_ids
        .iter()
        .map(|id| -> Box<dyn rusqlite::types::ToSql> { Box::new(id.clone()) })
        .collect();
    let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        Ok(MemoryLinkRow {
            from_memory_id: row.get(0)?,
            to_memory_id: row.get(1)?,
            relationship: row.get(2)?,
            metadata_json: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;

    let mut links = Vec::new();
    for row in rows {
        let r = row?;
        let metadata: serde_json::Value = serde_json::from_str(&r.metadata_json)?;
        links.push(MemoryLink {
            from_memory_id: r.from_memory_id,
            to_memory_id: r.to_memory_id,
            relationship: r.relationship,
            metadata,
            created_at: r.created_at,
        });
    }
    Ok(links)
}

/// Append linked memories to a recall result: every memory connected to a
/// direct result by an edge in either direction, each carrying the full set
/// of edge contexts (direction, relationship, metadata) that reached it.
///
/// Linked targets reapply the parent query's archive and expiry eligibility so
/// hidden records cannot re-enter recall through graph expansion. Target
/// memories are deduplicated; their edge contexts are not.
///
/// Uses batch fetching to avoid N+1 queries.
fn append_linked_memories(
    conn: &Connection,
    result: &mut RecallResult,
    q: &RecallQuery,
) -> Result<()> {
    use std::collections::{HashMap, HashSet};

    let existing_ids: HashSet<String> = result.items.iter().map(|i| i.memory.id.clone()).collect();
    let anchor_ids: Vec<String> = result.items.iter().map(|i| i.memory.id.clone()).collect();

    let outgoing = get_links_bulk(conn, &anchor_ids)?;
    let incoming = get_links_bulk_incoming(conn, &anchor_ids)?;

    // linked id -> (first anchor, every edge context that reached it),
    // preserving first-seen order for stable output.
    let mut order: Vec<String> = Vec::new();
    let mut contexts: HashMap<String, (String, Vec<LinkContext>)> = HashMap::new();

    let mut add_edge = |linked_id: &str, anchor_id: &str, direction: &str, link: MemoryLink| {
        if existing_ids.contains(linked_id) {
            return;
        }
        let entry = contexts.entry(linked_id.to_string()).or_insert_with(|| {
            order.push(linked_id.to_string());
            (anchor_id.to_string(), Vec::new())
        });
        entry.1.push(LinkContext {
            from_memory_id: link.from_memory_id,
            to_memory_id: link.to_memory_id,
            direction: direction.to_string(),
            relationship: link.relationship,
            metadata: link.metadata,
            created_at: link.created_at,
        });
    };

    for link in outgoing {
        let (linked, anchor) = (link.to_memory_id.clone(), link.from_memory_id.clone());
        add_edge(&linked, &anchor, "outgoing", link);
    }
    for link in incoming {
        let (linked, anchor) = (link.from_memory_id.clone(), link.to_memory_id.clone());
        add_edge(&linked, &anchor, "incoming", link);
    }

    if order.is_empty() {
        return Ok(());
    }

    // Links can cross project boundaries. Check each target in its own pool.
    if let Some(filter) = crate::working_memory::linked_filter(q) {
        let mut stmt = conn.prepare(&format!(
            "SELECT m.id FROM json_each(?1) ids CROSS JOIN memories m ON m.id=ids.value WHERE 1=1 {filter}"
        ))?;
        let allowed = stmt.query_map([serde_json::to_string(&order)?], |row| row.get(0))?
            .collect::<rusqlite::Result<std::collections::HashSet<String>>>()?;
        order.retain(|id| allowed.contains(id));
    }

    // Batch-fetch all linked memories in one query, reapplying the parent
    // query's archive/expiry eligibility.
    let fetched = get_many_eligible(
        conn,
        &order,
        q.include_archived || q.archived_only,
        q.exclude_expired,
    )?;
    let mut fetched_map: HashMap<String, Memory> =
        fetched.into_iter().map(|m| (m.id.clone(), m)).collect();

    let mut linked_items: Vec<RecallItem> = Vec::new();
    for id in &order {
        let Some(memory) = fetched_map.remove(id) else {
            continue; // hidden by eligibility
        };
        if q.archived_only && memory.archived_at.is_none() {
            continue;
        }
        let (linked_from, link_context) = contexts.remove(id).expect("context recorded");
        linked_items.push(RecallItem {
            memory,
            rank: None,
            linked_from: Some(linked_from),
            link_context,
        });
    }

    if !linked_items.is_empty() {
        let added = linked_items.len() as u32;
        result.items.extend(linked_items);
        result.count += added;
        result.total += added;
    }

    Ok(())
}

/// Every edge touching one memory, in both directions, with relationship and
/// metadata preserved. Direction is relative to the given memory.
pub fn get_link_contexts(conn: &Connection, memory_id: &str) -> Result<Vec<LinkContext>> {
    require_exists(conn, memory_id)?;
    let ids = vec![memory_id.to_string()];
    let mut contexts = Vec::new();
    for link in get_links_bulk(conn, &ids)? {
        contexts.push(LinkContext {
            from_memory_id: link.from_memory_id,
            to_memory_id: link.to_memory_id,
            direction: "outgoing".into(),
            relationship: link.relationship,
            metadata: link.metadata,
            created_at: link.created_at,
        });
    }
    for link in get_links_bulk_incoming(conn, &ids)? {
        contexts.push(LinkContext {
            from_memory_id: link.from_memory_id,
            to_memory_id: link.to_memory_id,
            direction: "incoming".into(),
            relationship: link.relationship,
            metadata: link.metadata,
            created_at: link.created_at,
        });
    }
    contexts.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(contexts)
}

/// Sanitise a user-supplied FTS query. Each whitespace-separated term is quoted
/// individually to neutralise FTS operators (`NOT`, `OR`, column filters) while
/// joining with spaces so multi-term queries match documents containing all terms
/// (FTS5 implicit AND), preserving BM25 ranking.
fn sanitise_fts_query(raw: &str) -> String {
    let terms: Vec<String> = raw
        .split_whitespace()
        .map(|t| t.replace('"', " "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\""))
        .collect();

    if terms.is_empty() {
        // Preserve previous behaviour for an empty query: a quoted empty phrase
        // (matches nothing rather than raising an FTS syntax error).
        return "\"\"".to_string();
    }
    terms.join(" ")
}

/// Words too common to carry meaning in a natural-language prompt. Dropping
/// them from an any-term query stops every memory matching on "the" or "how".
pub(crate) const FTS_STOPWORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at",
    "be", "because", "been", "before", "being", "both", "but", "by", "can", "could", "did", "do",
    "does", "doing", "done", "down", "each", "else", "few", "for", "from", "get", "got", "had",
    "has", "have", "having", "he", "her", "here", "hers", "him", "his", "how", "i", "if", "in",
    "into", "is", "it", "its", "just", "let", "like", "make", "many", "may", "me", "might", "more",
    "most", "much", "must", "my", "need", "no", "not", "now", "of", "off", "on", "once", "one",
    "only", "or", "other", "our", "out", "over", "own", "per", "please", "same", "shall", "she",
    "should", "so", "some", "still", "such", "than", "that", "the", "their", "them", "then",
    "there", "these", "they", "thing", "things", "this", "those", "through", "to", "too", "try",
    "under", "until", "up", "us", "use", "used", "using", "very", "via", "want", "was", "way",
    "we", "were", "what", "when", "where", "which", "while", "who", "whom", "why", "will", "with",
    "would", "yes", "you", "your",
];

/// Sanitise a natural-language query for any-term matching. Each surviving
/// term is quoted as in [`sanitise_fts_query`] but the terms are joined with
/// `OR`, so a prompt such as "why does the sidebar resize feel laggy" matches
/// memories about the sidebar *or* resizing, ranked by BM25. Stopwords, tokens
/// shorter than two characters and duplicates are dropped, and the term count
/// is capped to keep the query cheap. Falls back to the all-terms form when
/// nothing survives filtering, so short technical queries keep working.
fn sanitise_fts_query_any(raw: &str) -> String {
    let terms = any_terms(raw);
    if terms.is_empty() {
        return sanitise_fts_query(raw);
    }
    terms.join(" OR ")
}

/// The quoted terms an any-term query matches on.
pub(crate) fn any_terms(raw: &str) -> Vec<String> {
    const MAX_TERMS: usize = 12;

    let mut seen = std::collections::HashSet::new();
    raw.split_whitespace()
        .map(|t| {
            t.trim_matches(|c: char| !c.is_alphanumeric())
                .replace('"', " ")
                .trim()
                .to_lowercase()
        })
        .filter(|t| t.chars().count() >= 2 && !FTS_STOPWORDS.contains(&t.as_str()))
        .filter(|t| seen.insert(t.clone()))
        .take(MAX_TERMS)
        .map(|t| format!("\"{t}\""))
        .collect()
}

/// Ticket and code identifiers, such as `SCO-123`, `touch_accessed` or
/// `fusion::search`. Dates and plain hyphenated words are not.
pub(crate) fn is_identifier(term: &str) -> bool {
    let term = term.trim_matches('"');
    term.chars().next().is_some_and(|c| c.is_alphabetic())
        && (term.contains('_')
            || term.contains("::")
            || (term.contains('-') && term.chars().any(|c| c.is_ascii_digit())))
}

/// Append "kind is none of these" to a query over `memories m`.
pub(crate) fn append_kind_exclusion(
    sql: &mut String,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    kinds: &[String],
) {
    if kinds.is_empty() {
        return;
    }
    let placeholders: Vec<String> = (0..kinds.len())
        .map(|i| format!("?{}", params.len() + 1 + i))
        .collect();
    sql.push_str(&format!(" AND m.kind NOT IN ({})", placeholders.join(", ")));
    for kind in kinds {
        params.push(Box::new(kind.clone()));
    }
}

/// Any-word recall that also returns the quoted terms it matched on, so a
/// caller can weigh the matches without choosing the terms a second time.
/// `exclude_kinds` are left out before the limit is applied. Untracked, and
/// `q.namespace` must already be canonical.
pub(crate) fn recall_any_terms(
    conn: &Connection,
    q: &RecallQuery,
    exclude_kinds: &[String],
) -> Result<(Vec<RecallItem>, Vec<String>)> {
    let raw = q.query.as_deref().unwrap_or_default();
    let scoped = q.scoring.as_ref().is_none_or(|s| s.scoped_terms);
    let terms = any_terms(&informative_query(conn, raw, scoped.then_some(q))?);
    let safe_query = if terms.is_empty() {
        sanitise_fts_query(raw)
    } else {
        terms.join(" OR ")
    };
    crate::db::read_snapshot(conn, || {
        let mut matches = recall_fts_matching(conn, safe_query, q, exclude_kinds)?;
        crate::knowledge::annotate(conn, matches.items.iter_mut().map(|item| &mut item.memory))?;
        Ok((matches.items, terms))
    })
}

/// For each of `ids` that matches any of `terms`: how many of them it
/// matches, and whether one of those is an identifier. The count says how far
/// a query's words agree on one memory, as opposed to each turning up
/// somewhere.
pub(crate) fn term_evidence(
    conn: &Connection,
    q: &RecallQuery,
    terms: &[String],
    ids: &[&str],
) -> Result<std::collections::HashMap<String, (usize, bool)>> {
    let mut matched = std::collections::HashMap::new();
    if terms.is_empty() || ids.is_empty() {
        return Ok(matched);
    }
    let mut sql = String::from(
        "SELECT m.id FROM memory_fts CROSS JOIN memories m ON m.rowid = memory_fts.rowid \
         WHERE memory_fts MATCH ?1",
    );
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(String::new())];
    append_filters(&mut sql, &mut params, q);
    // Only the candidates' rows are joined and read. Reading every match of a
    // common word took 61 ms for twelve terms in a namespace of 7,700
    // memories; this takes 14 ms.
    let first = params.len() + 1;
    let marks: Vec<String> = (first..first + ids.len())
        .map(|i| format!("?{i}"))
        .collect();
    sql.push_str(&format!(
        " AND memory_fts.rowid IN (SELECT rowid FROM memories WHERE id IN ({}))",
        marks.join(", ")
    ));
    for id in ids {
        params.push(Box::new(id.to_string()));
    }
    let mut stmt = conn.prepare(&sql)?;
    for term in terms {
        let identifier = is_identifier(term);
        params[0] = Box::new(term.clone());
        let refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), |row| row.get::<_, String>(0))?;
        for id in rows {
            let entry: &mut (usize, bool) = matched.entry(id?).or_default();
            entry.0 += 1;
            entry.1 |= identifier;
        }
    }
    Ok(matched)
}

/// Select across a bounded prompt, retaining identifiers and rare corpus terms.
/// Rarity is counted across the whole index: it measures how distinctive a
/// word is. With `scope`, a word that matches none of the memories that query
/// covers is dropped first, so filler that is rare everywhere but absent from
/// the project cannot push out the project's own vocabulary.
fn informative_query(conn: &Connection, raw: &str, scope: Option<&RecallQuery>) -> Result<String> {
    let bounded: String = raw.chars().take(1000).collect();
    let bounded = bounded
        .split_whitespace()
        .filter(|t| !t.contains('/'))
        .collect::<Vec<_>>()
        .join(" ");
    let mut seen = std::collections::HashSet::new();
    let mut terms: Vec<String> = bounded
        .split_whitespace()
        .map(|t| {
            t.trim_matches(|c: char| !c.is_alphanumeric())
                .replace('"', " ")
                .trim()
                .to_lowercase()
        })
        .filter(|t| t.chars().count() >= 2 && !FTS_STOPWORDS.contains(&t.as_str()))
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if terms.len() <= 12 {
        return Ok(bounded);
    }
    let mut counts =
        conn.prepare_cached("SELECT count(*) FROM memory_fts WHERE memory_fts MATCH ?1")?;
    // CROSS JOIN pins the full-text index as the outer loop.
    let mut in_scope = String::from(
        "SELECT 1 FROM memory_fts CROSS JOIN memories m ON m.rowid = memory_fts.rowid \
         WHERE memory_fts MATCH ?1",
    );
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = vec![Box::new(String::new())];
    if let Some(q) = scope {
        append_filters(&mut in_scope, &mut params, q);
    }
    in_scope.push_str(" LIMIT 1");
    let mut in_scope = conn.prepare_cached(&in_scope)?;
    let mut ranked = Vec::new();
    for (position, term) in terms.drain(..).enumerate() {
        let safe = sanitise_fts_query(&term);
        let count: i64 = counts.query_row([&safe], |r| r.get(0))?;
        if scope.is_some() {
            params[0] = Box::new(safe);
            let refs: Vec<&dyn rusqlite::types::ToSql> =
                params.iter().map(|p| p.as_ref()).collect();
            if count == 0 || !in_scope.exists(refs.as_slice())? {
                continue;
            }
        }
        let identifier = is_identifier(&term);
        // A term that occurs nowhere matches nothing, identifier or not, so
        // it goes last; among the rest, identifiers lead, then rarer terms.
        ranked.push((count == 0, !identifier, count, position, term));
    }
    ranked.sort_by(|a, b| (&a.0, &a.1, &a.2, &a.3).cmp(&(&b.0, &b.1, &b.2, &b.3)));
    Ok(ranked
        .into_iter()
        .take(12)
        .map(|r| r.4)
        .collect::<Vec<_>>()
        .join(" "))
}

fn recall_fts(conn: &Connection, fts_query: &str, q: &RecallQuery) -> Result<RecallResult> {
    let safe_query = if q.match_any_term {
        let scoped = q.scoring.as_ref().is_none_or(|s| s.scoped_terms);
        sanitise_fts_query_any(&informative_query(conn, fts_query, scoped.then_some(q))?)
    } else {
        sanitise_fts_query(fts_query)
    };
    recall_fts_matching(conn, safe_query, q, &[])
}

/// Run an already sanitised full-text expression with `q`'s filters, scoring
/// and paging, leaving out `exclude_kinds`.
fn recall_fts_matching(
    conn: &Connection,
    safe_query: String,
    q: &RecallQuery,
    exclude_kinds: &[String],
) -> Result<RecallResult> {
    // CROSS JOIN pins the full-text index as the outer loop. Left to choose,
    // the planner walks the namespace's rows for the count query below and
    // restarts the match for each one: 1.4 s of a 1.45 s resume in a
    // namespace of 7,500 memories.
    let mut sql = String::from(
        "SELECT m.id, m.namespace, m.kind, m.title, m.summary, m.content, m.tags_text,
                m.source, m.source_ref, m.confidence, m.importance, m.metadata_json,
                m.valid_from, m.valid_until, m.archived_at, m.created_at, m.updated_at,
                m.last_accessed_at, m.access_count,
                bm25(memory_fts, 4.0, 2.0, 1.0, 0.5) AS rank
         FROM memory_fts
         CROSS JOIN memories m ON m.rowid = memory_fts.rowid
         WHERE memory_fts MATCH ?1",
    );

    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    param_values.push(Box::new(safe_query));

    append_filters(&mut sql, &mut param_values, q);
    append_kind_exclusion(&mut sql, &mut param_values, exclude_kinds);

    // Count query (without LIMIT/OFFSET) — kept separate for FTS because
    // bm25() is incompatible with window functions like COUNT(*) OVER().
    let count_sql = format!("SELECT COUNT(*) FROM ({sql})");

    // Composite scoring when decay_lambda > 0.0, otherwise fall back to plain BM25.
    let scoring_opt = q.scoring.as_ref().filter(|s| s.decay_lambda > 0.0);

    if let Some(scoring) = scoring_opt {
        let decay_idx = param_values.len() + 1;
        let boost_idx = param_values.len() + 2;
        let importance = crate::scoring::importance_sql(scoring);
        sql.push_str(&format!(
            " ORDER BY \
             ((-bm25(memory_fts, 4.0, 2.0, 1.0, 0.5)) \
              * exp(-?{decay_idx} * (julianday('now') - julianday(COALESCE(m.last_accessed_at, m.updated_at)))) \
              * (1.0 + min(0.5, ?{boost_idx} * ln(1.0 + CAST(m.access_count AS REAL)))) \
              * {importance} \
             ) DESC"
        ));
        param_values.push(Box::new(scoring.decay_lambda));
        param_values.push(Box::new(scoring.access_boost_weight));
    } else {
        sql.push_str(" ORDER BY rank ASC, m.updated_at DESC");
    }

    sql.push_str(", m.id ASC");
    let next_idx = param_values.len() + 1;
    sql.push_str(&format!(" LIMIT ?{next_idx}"));
    param_values.push(Box::new(q.limit));

    let next_idx = param_values.len() + 1;
    sql.push_str(&format!(" OFFSET ?{next_idx}"));
    param_values.push(Box::new(q.offset));

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();

    // Total count (uses params without LIMIT/OFFSET and scoring params).
    let count_param_end = if scoring_opt.is_some() {
        param_values.len() - 4 // skip decay, boost, limit, offset
    } else {
        param_values.len() - 2 // skip limit, offset
    };
    let count_refs: Vec<&dyn rusqlite::types::ToSql> = param_values[..count_param_end]
        .iter()
        .map(|p| p.as_ref())
        .collect();
    let total: u32 = conn.query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))?;

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let raw = row_to_memory_raw(row)?;
        let rank: f64 = row.get(19)?;
        Ok((raw, rank))
    })?;

    let mut items = Vec::new();
    for row_result in rows {
        let (raw, rank) = row_result?;
        let memory = row_to_memory(raw)?;
        items.push(RecallItem {
            memory,
            rank: Some(rank),
            linked_from: None,
            link_context: Vec::new(),
        });
    }

    let count = items.len() as u32;
    Ok(RecallResult {
        archived_only: q.archived_only,
        total,
        count,
        offset: q.offset,
        limit: q.limit,
        items,
    })
}

fn recall_recent(conn: &Connection, q: &RecallQuery) -> Result<RecallResult> {
    let mut sql = String::from(
        "SELECT m.id, m.namespace, m.kind, m.title, m.summary, m.content, m.tags_text,
                m.source, m.source_ref, m.confidence, m.importance, m.metadata_json,
                m.valid_from, m.valid_until, m.archived_at, m.created_at, m.updated_at,
                m.last_accessed_at, m.access_count,
                COUNT(*) OVER () AS total_count
         FROM memories m WHERE 1=1",
    );

    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    append_filters(&mut sql, &mut param_values, q);

    // Explicit sort_by takes priority; fall back to composite scoring or plain recency.
    if let Some(ref sort) = q.sort_by {
        sql.push_str(&format!(" ORDER BY {}", sort.sql_fragment()));
    } else if let Some(scoring) = q.scoring.as_ref().filter(|s| s.decay_lambda > 0.0) {
        let decay_idx = param_values.len() + 1;
        let boost_idx = param_values.len() + 2;
        let importance = crate::scoring::importance_sql(scoring);
        sql.push_str(&format!(
            " ORDER BY \
             (exp(-?{decay_idx} * (julianday('now') - julianday(COALESCE(m.last_accessed_at, m.updated_at)))) \
              * (1.0 + min(0.5, ?{boost_idx} * ln(1.0 + CAST(m.access_count AS REAL)))) \
              * {importance} \
             ) DESC"
        ));
        param_values.push(Box::new(scoring.decay_lambda));
        param_values.push(Box::new(scoring.access_boost_weight));
    } else {
        sql.push_str(" ORDER BY m.updated_at DESC");
    }

    sql.push_str(", m.id ASC");
    let next_idx = param_values.len() + 1;
    sql.push_str(&format!(" LIMIT ?{next_idx}"));
    param_values.push(Box::new(q.limit));

    let next_idx = param_values.len() + 1;
    sql.push_str(&format!(" OFFSET ?{next_idx}"));
    param_values.push(Box::new(q.offset));

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(param_refs.as_slice(), |row| {
        let raw = row_to_memory_raw(row)?;
        let total_count: u32 = row.get(19)?;
        Ok((raw, total_count))
    })?;

    let mut total: u32 = 0;
    let mut items = Vec::new();
    for row_result in rows {
        let (raw, total_count) = row_result?;
        if items.is_empty() {
            total = total_count;
        }
        let memory = row_to_memory(raw)?;
        items.push(RecallItem {
            memory,
            rank: None,
            linked_from: None,
            link_context: Vec::new(),
        });
    }

    // An empty page still reports the filtered collection total.
    if items.is_empty() {
        let mut count_sql = String::from("SELECT COUNT(*) FROM memories m WHERE 1=1");
        let mut count_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        append_filters(&mut count_sql, &mut count_params, q);
        let refs: Vec<&dyn rusqlite::types::ToSql> =
            count_params.iter().map(|p| p.as_ref()).collect();
        total = conn.query_row(&count_sql, refs.as_slice(), |row| row.get(0))?;
    }

    let count = items.len() as u32;
    Ok(RecallResult {
        archived_only: q.archived_only,
        total,
        count,
        offset: q.offset,
        limit: q.limit,
        items,
    })
}

fn append_filters(
    sql: &mut String,
    params: &mut Vec<Box<dyn rusqlite::types::ToSql>>,
    q: &RecallQuery,
) {
    if q.archived_only {
        sql.push_str(" AND m.archived_at IS NOT NULL");
    } else if !q.include_archived {
        sql.push_str(" AND m.archived_at IS NULL");
        sql.push_str(crate::knowledge::CURRENT_SQL);
    }

    if q.exclude_expired {
        sql.push_str(" AND (m.valid_until IS NULL OR datetime(m.valid_until) > datetime('now'))");
    }

    if let Some(ref ns) = q.namespace {
        let idx = params.len() + 1;
        sql.push_str(&format!(" AND m.namespace = ?{idx}"));
        params.push(Box::new(ns.clone()));
    }

    if let Some(filter) = crate::working_memory::filter(q, q.namespace.as_ref().map(|_| params.len())) {
        sql.push_str(&filter);
    }

    if let Some(ref kind) = q.kind {
        let idx = params.len() + 1;
        sql.push_str(&format!(" AND m.kind = ?{idx}"));
        params.push(Box::new(kind.clone()));
    }

    if let Some(min) = q.importance_min {
        let idx = params.len() + 1;
        sql.push_str(&format!(" AND m.importance >= ?{idx}"));
        params.push(Box::new(min));
    }

    if let Some(max) = q.importance_max {
        let idx = params.len() + 1;
        sql.push_str(&format!(" AND m.importance <= ?{idx}"));
        params.push(Box::new(max));
    }

    if !q.tags.is_empty() {
        let tags = normalise_tags(&q.tags);
        if q.match_all_tags {
            // Match ALL tags.
            let placeholders: Vec<String> = tags
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", params.len() + 1 + i))
                .collect();
            sql.push_str(&format!(
                " AND m.id IN (SELECT memory_id FROM memory_tags WHERE tag IN ({}) GROUP BY memory_id HAVING COUNT(DISTINCT tag) = {})",
                placeholders.join(", "),
                tags.len()
            ));
            for tag in &tags {
                params.push(Box::new(tag.clone()));
            }
        } else {
            // Match ANY tag.
            let placeholders: Vec<String> = tags
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", params.len() + 1 + i))
                .collect();
            sql.push_str(&format!(
                " AND m.id IN (SELECT DISTINCT memory_id FROM memory_tags WHERE tag IN ({}))",
                placeholders.join(", ")
            ));
            for tag in &tags {
                params.push(Box::new(tag.clone()));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scoped recall (project namespace first, then global fallback)
// ---------------------------------------------------------------------------

/// Recall within the detected namespace, then fill any remaining slots from `global`.
///
/// The detected namespace takes priority; any remaining slots are filled from
/// `global`. The two passes query disjoint namespaces (a memory has exactly one
/// namespace), so `total` is the sum of both passes with each memory counted
/// once. Paging is applied in-process across the merged set, so `offset > 0`
/// pages meaningfully across the combined result.
pub fn recall_scoped(
    conn: &Connection,
    query: &RecallQuery,
    detected_namespace: &str,
) -> Result<RecallResult> {
    let detected_namespace = &crate::context::canonical_namespace(detected_namespace);
    // If detection falls back to "global", keep default recall global-only.
    // Callers use the explicit global flag for an all-namespace search.
    if detected_namespace == "global" {
        return recall(
            conn,
            &RecallQuery {
                namespace: Some("global".to_string()),
                ..query.clone()
            },
        );
    }

    // Fetch a full window (offset + limit) from each namespace at offset 0, then
    // merge and page in-process — a single namespace's offset can't be trusted
    // to line up with the merged ordering.
    let window = query.offset.saturating_add(query.limit);

    // Access is tracked once below, for the page actually returned: tracking
    // inside each window counted memories the caller never saw, and access
    // count feeds ranking.
    let scoped = recall(
        conn,
        &RecallQuery {
            namespace: Some(detected_namespace.to_string()),
            limit: window,
            offset: 0,
            skip_access_tracking: true,
            ..query.clone()
        },
    )?;
    let global = recall(
        conn,
        &RecallQuery {
            namespace: Some("global".to_string()),
            limit: window,
            offset: 0,
            skip_access_tracking: true,
            ..query.clone()
        },
    )?;

    // Merge scoped-first, deduplicating by id (scoped results take priority).
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut merged_items = Vec::new();
    for item in scoped.items.into_iter().chain(global.items) {
        if seen.insert(item.memory.id.clone()) {
            merged_items.push(item);
        }
    }

    // Disjoint namespaces, so total matches = sum of both, each counted once.
    let total = scoped.total + global.total;

    // Apply the caller's offset/limit across the merged set.
    let paged: Vec<_> = merged_items
        .into_iter()
        .skip(query.offset as usize)
        .take(query.limit as usize)
        .collect();

    if !query.skip_access_tracking && query.query.as_deref().is_some_and(|q| !q.trim().is_empty()) {
        let ids: Vec<&str> = paged.iter().map(|i| i.memory.id.as_str()).collect();
        if let Err(e) = touch_accessed(conn, &ids) {
            tracing::warn!("access tracking failed in scoped recall: {e}");
        }
    }

    Ok(RecallResult {
        archived_only: query.archived_only,
        total,
        count: paged.len() as u32,
        offset: query.offset,
        limit: query.limit,
        items: paged,
    })
}

// ---------------------------------------------------------------------------
// Recent (convenience wrapper)
// ---------------------------------------------------------------------------

/// Return recent memories, optionally scoped to a namespace.
pub fn recent(conn: &Connection, namespace: Option<&str>, limit: u32) -> Result<RecallResult> {
    recall(
        conn,
        &RecallQuery {
            namespace: namespace.map(String::from),
            limit,
            ..Default::default()
        },
    )
}

// ---------------------------------------------------------------------------
// Archive
// ---------------------------------------------------------------------------

/// Soft-archive a memory. Idempotent.
pub fn archive(conn: &Connection, id: &str) -> Result<Memory> {
    require_exists(conn, id)?;

    let now = now_utc();
    conn.execute(
        "UPDATE memories SET archived_at = COALESCE(archived_at, ?1), updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;

    get_raw(conn, id)
}

/// Soft-archive the exact memory identified by its stable provenance.
///
/// A missing identity is a successful no-op so derived projections can retire
/// idempotently even when their optional Clio write never succeeded.
pub fn archive_by_source_ref(
    conn: &Connection,
    source: &str,
    source_ref: &str,
) -> Result<Option<Memory>> {
    if source.trim().is_empty() || source_ref.trim().is_empty() {
        return Err(ClioError::Validation(
            "source and source_ref are required to archive by provenance".into(),
        ));
    }

    crate::db::with_savepoint(conn, "archive_by_source_ref", || {
        let Some(id) = find_by_source_ref(conn, source, source_ref)? else {
            return Ok(None);
        };
        let current = get_raw(conn, &id)?;
        if current.archived_at.is_some() {
            return Ok(Some(current));
        }
        let now = now_utc();
        conn.execute(
            "UPDATE memories SET archived_at = ?1, updated_at = ?1
             WHERE id = ?2 AND archived_at IS NULL",
            params![now, id],
        )?;
        Ok(Some(get_raw(conn, &id)?))
    })
}

// ---------------------------------------------------------------------------
// Unarchive
// ---------------------------------------------------------------------------

/// Remove the archive flag from a memory. Idempotent.
pub fn unarchive(conn: &Connection, id: &str) -> Result<Memory> {
    require_exists(conn, id)?;

    let now = now_utc();
    conn.execute(
        "UPDATE memories SET archived_at = NULL, updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;

    get_raw(conn, id)
}

// ---------------------------------------------------------------------------
// Move namespace
// ---------------------------------------------------------------------------

/// Move a single memory to a different namespace. Returns the updated memory.
pub fn move_namespace(conn: &Connection, id: &str, namespace: &str) -> Result<Memory> {
    let namespace = &crate::context::canonical_namespace(namespace);
    if namespace.is_empty() || namespace.len() > 120 {
        return Err(ClioError::Validation(
            "namespace must be between 1 and 120 characters.".into(),
        ));
    }

    require_exists(conn, id)?;

    let now = now_utc();
    conn.execute(
        "UPDATE memories SET namespace = ?1, updated_at = ?2 WHERE id = ?3",
        params![namespace, now, id],
    )?;

    get_raw(conn, id)
}

/// Move all memories in one namespace to another. Returns the number of
/// memories moved.
pub fn move_namespace_bulk(conn: &Connection, from: &str, to: &str) -> Result<usize> {
    let to = &crate::context::canonical_namespace(to);
    if to.is_empty() || to.len() > 120 {
        return Err(ClioError::Validation(
            "namespace must be between 1 and 120 characters.".into(),
        ));
    }

    let now = now_utc();
    let count = conn.execute(
        "UPDATE memories SET namespace = ?1, updated_at = ?2 WHERE namespace = ?3",
        params![to, now, from],
    )?;

    Ok(count)
}

// ---------------------------------------------------------------------------
// Delete
// ---------------------------------------------------------------------------

/// Permanently delete a memory by ID. Returns the deleted memory. Cascades to
/// tags, links, and embeddings via ON DELETE CASCADE.
pub fn delete(conn: &Connection, id: &str) -> Result<Memory> {
    crate::db::with_savepoint(conn, "delete_one", || {
        let memory = get_raw(conn, id)?;
        crate::knowledge::protect_history(conn, std::slice::from_ref(&memory.id))?;
        conn.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        Ok(memory)
    })
}

// ---------------------------------------------------------------------------
// List namespaces
// ---------------------------------------------------------------------------

/// Return a sorted list of distinct namespaces in use.
pub fn list_namespaces(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT namespace FROM memories ORDER BY namespace")?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Return namespace details: name, memory count, and last activity date.
pub fn namespace_details(conn: &Connection) -> Result<Vec<NamespaceInfo>> {
    let mut stmt = conn.prepare(
        "SELECT namespace, COUNT(*) as cnt,
                MAX(COALESCE(archived_at, updated_at)) as last_activity
         FROM memories
         GROUP BY namespace
         ORDER BY namespace",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(NamespaceInfo {
            name: row.get(0)?,
            memory_count: row.get(1)?,
            last_activity: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Delete a namespace if it has no memories. Returns true if deleted.
pub fn delete_empty_namespace(conn: &Connection, namespace: &str) -> Result<bool> {
    let count: u32 = conn.query_row(
        "SELECT COUNT(*) FROM memories WHERE namespace = ?1",
        params![namespace],
        |row| row.get(0),
    )?;
    if count > 0 {
        return Err(ClioError::Validation(format!(
            "cannot delete namespace '{}': still has {} memories",
            namespace, count
        )));
    }
    // Namespace only exists as a value on memories — no separate table.
    // If count is 0, the namespace is already effectively deleted.
    Ok(true)
}

/// Delete a namespace and all its memories. Returns count of deleted memories.
pub fn delete_namespace_with_memories(conn: &Connection, namespace: &str) -> Result<usize> {
    if namespace.is_empty() || namespace == "global" {
        return Err(ClioError::Validation(
            "cannot delete the global namespace".into(),
        ));
    }
    crate::db::with_savepoint(conn, "delete_namespace", || {
        let mut stmt = conn.prepare("SELECT id FROM memories WHERE namespace = ?1")?;
        let ids = stmt.query_map([namespace], |row| row.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        crate::knowledge::protect_history(conn, &ids)?;
        Ok(conn.execute("DELETE FROM memories WHERE namespace = ?1", params![namespace])?)
    })
}

/// Rename a namespace: update all memories from old name to new name.
pub fn rename_namespace(conn: &Connection, from: &str, to: &str) -> Result<usize> {
    if to.is_empty() || to.len() > 120 {
        return Err(ClioError::Validation(
            "namespace must be between 1 and 120 characters.".into(),
        ));
    }
    let now = now_utc();
    let count = conn.execute(
        "UPDATE memories SET namespace = ?1, updated_at = ?2 WHERE namespace = ?3",
        params![to, now, from],
    )?;
    Ok(count)
}

/// Bulk archive multiple memories in a single transaction.
pub fn archive_bulk(conn: &Connection, ids: &[String]) -> Result<u32> {
    if ids.is_empty() {
        return Ok(0);
    }
    let now = now_utc();
    crate::db::with_savepoint(conn, "bulk_archive", || {
        let mut count = 0u32;
        for id in ids {
            let affected = conn.execute(
                "UPDATE memories SET archived_at = COALESCE(archived_at, ?1), updated_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            count += affected as u32;
        }
        Ok(count)
    })
}

/// Bulk delete multiple memories in a single transaction.
pub fn delete_bulk(conn: &Connection, ids: &[String]) -> Result<u32> {
    if ids.is_empty() {
        return Ok(0);
    }
    crate::db::with_savepoint(conn, "bulk_delete", || {
        crate::knowledge::protect_history(conn, ids)?;
        let mut count = 0u32;
        for id in ids {
            let affected = conn.execute("DELETE FROM memories WHERE id = ?1", params![id])?;
            count += affected as u32;
        }
        Ok(count)
    })
}

/// Bulk add a tag to multiple memories.
pub fn add_tag_bulk(conn: &Connection, ids: &[String], tag: &str) -> Result<u32> {
    if ids.is_empty() || tag.is_empty() {
        return Ok(0);
    }
    let normalised = tag.trim().to_lowercase();
    let now = now_utc();
    crate::db::with_savepoint(conn, "bulk_tag_add", || {
        let mut count = 0u32;
        for id in ids {
            // Insert tag if not already present
            let affected = conn.execute(
                "INSERT OR IGNORE INTO memory_tags (memory_id, tag, created_at) VALUES (?1, ?2, ?3)",
                params![id, normalised, now],
            )?;
            if affected > 0 {
                // Update tags_text
                let tags: Vec<String> = {
                    let mut stmt = conn
                        .prepare("SELECT tag FROM memory_tags WHERE memory_id = ?1 ORDER BY tag")?;
                    let rows = stmt.query_map(params![id], |row| row.get(0))?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                let tags_text = tags.join(" ");
                conn.execute(
                    "UPDATE memories SET tags_text = ?1, updated_at = ?2 WHERE id = ?3",
                    params![tags_text, now, id],
                )?;
                count += 1;
            }
        }
        Ok(count)
    })
}

/// Bulk remove a tag from multiple memories.
pub fn remove_tag_bulk(conn: &Connection, ids: &[String], tag: &str) -> Result<u32> {
    if ids.is_empty() || tag.is_empty() {
        return Ok(0);
    }
    let normalised = tag.trim().to_lowercase();
    let now = now_utc();
    crate::db::with_savepoint(conn, "bulk_tag_remove", || {
        let mut count = 0u32;
        for id in ids {
            let affected = conn.execute(
                "DELETE FROM memory_tags WHERE memory_id = ?1 AND tag = ?2",
                params![id, normalised],
            )?;
            if affected > 0 {
                let tags: Vec<String> = {
                    let mut stmt = conn
                        .prepare("SELECT tag FROM memory_tags WHERE memory_id = ?1 ORDER BY tag")?;
                    let rows = stmt.query_map(params![id], |row| row.get(0))?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                let tags_text = tags.join(" ");
                conn.execute(
                    "UPDATE memories SET tags_text = ?1, updated_at = ?2 WHERE id = ?3",
                    params![tags_text, now, id],
                )?;
                count += 1;
            }
        }
        Ok(count)
    })
}

// ---------------------------------------------------------------------------
// Link
// ---------------------------------------------------------------------------

/// Create a typed link between two memories. Idempotent.
pub fn link(conn: &Connection, input: &LinkInput) -> Result<MemoryLink> {
    if input.relationship == "supersedes" {
        return crate::db::with_savepoint(conn, "supersede", || {
            // A lost response can be retried even after the chain advances.
            // Changed metadata is a new write and still needs validation.
            let replay = conn
                .query_row(
                    "SELECT created_at FROM memory_links WHERE from_memory_id = ?1
                     AND to_memory_id = ?2 AND relationship = 'supersedes' AND metadata_json = ?3",
                    params![
                        input.from_memory_id,
                        input.to_memory_id,
                        serde_json::to_string(&input.metadata)?
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(created_at) = replay {
                return Ok(MemoryLink {
                    from_memory_id: input.from_memory_id.clone(),
                    to_memory_id: input.to_memory_id.clone(),
                    relationship: input.relationship.clone(),
                    metadata: input.metadata.clone(),
                    created_at,
                });
            }
            crate::knowledge::validate_replacement(conn, input)?;
            insert_link(conn, input)
        });
    }
    insert_link(conn, input)
}

fn insert_link(conn: &Connection, input: &LinkInput) -> Result<MemoryLink> {
    // Verify both memories exist (lightweight — no row parsing or access tracking).
    require_exists(conn, &input.from_memory_id)?;
    if !exists(conn, &input.to_memory_id)? {
        return Err(ClioError::Validation(
            "cannot create link: target memory does not exist.".into(),
        ));
    }

    if input.relationship.is_empty() || input.relationship.len() > 60 {
        return Err(ClioError::Validation(
            "relationship must be between 1 and 60 characters.".into(),
        ));
    }

    if !input.metadata.is_object() {
        return Err(ClioError::Validation(
            "link metadata must be a JSON object.".into(),
        ));
    }

    let now = now_utc();
    let metadata_str = serde_json::to_string(&input.metadata)?;

    conn.execute(
        "INSERT OR REPLACE INTO memory_links (from_memory_id, to_memory_id, relationship, metadata_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            input.from_memory_id,
            input.to_memory_id,
            input.relationship,
            metadata_str,
            now,
        ],
    )?;

    Ok(MemoryLink {
        from_memory_id: input.from_memory_id.clone(),
        to_memory_id: input.to_memory_id.clone(),
        relationship: input.relationship.clone(),
        metadata: input.metadata.clone(),
        created_at: now,
    })
}

/// Get all links originating from a memory.
pub fn get_links(conn: &Connection, memory_id: &str) -> Result<Vec<MemoryLink>> {
    let mut stmt = conn.prepare(
        "SELECT from_memory_id, to_memory_id, relationship, metadata_json, created_at
         FROM memory_links WHERE from_memory_id = ?1 ORDER BY created_at",
    )?;

    let rows = stmt.query_map(params![memory_id], |row| {
        Ok(MemoryLinkRow {
            from_memory_id: row.get(0)?,
            to_memory_id: row.get(1)?,
            relationship: row.get(2)?,
            metadata_json: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;

    let mut links = Vec::new();
    for row in rows {
        let r = row?;
        let metadata: serde_json::Value = serde_json::from_str(&r.metadata_json)?;
        links.push(MemoryLink {
            from_memory_id: r.from_memory_id,
            to_memory_id: r.to_memory_id,
            relationship: r.relationship,
            metadata,
            created_at: r.created_at,
        });
    }
    Ok(links)
}

struct MemoryLinkRow {
    from_memory_id: String,
    to_memory_id: String,
    relationship: String,
    metadata_json: String,
    created_at: String,
}

// ---------------------------------------------------------------------------
// Graph neighbours
// ---------------------------------------------------------------------------

/// Traverse the link graph starting from `memory_id` up to `depth` hops.
///
/// Returns unique memories found through the graph, excluding the starting
/// memory itself. Links are followed bidirectionally (both from and to).
pub fn get_neighbours(conn: &Connection, memory_id: &str, depth: u32) -> Result<Vec<Memory>> {
    use std::collections::HashSet;

    // Cap depth to prevent excessive graph traversal.
    let depth = depth.min(5);

    // Verify the root memory exists (lightweight check).
    require_exists(conn, memory_id)?;

    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(memory_id.to_string());

    let mut frontier: Vec<String> = vec![memory_id.to_string()];

    for _ in 0..depth {
        if frontier.is_empty() {
            break;
        }

        // Batch link traversal: single UNION query for the entire frontier.
        // SQLite UNION shares the parameter namespace, so ?1 in both SELECTs
        // refers to the same bound value — no need to duplicate params.
        let placeholders: String = (1..=frontier.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");

        let sql = format!(
            "SELECT to_memory_id FROM memory_links WHERE from_memory_id IN ({placeholders}) \
             UNION \
             SELECT from_memory_id FROM memory_links WHERE to_memory_id IN ({placeholders})"
        );

        let params: Vec<Box<dyn rusqlite::types::ToSql>> = frontier
            .iter()
            .map(|id| -> Box<dyn rusqlite::types::ToSql> { Box::new(id.clone()) })
            .collect();

        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            params.iter().map(|p| p.as_ref()).collect();

        let mut stmt = conn.prepare(&sql)?;
        let id_rows = stmt.query_map(param_refs.as_slice(), |row| row.get::<_, String>(0))?;

        let mut next_frontier = Vec::new();
        for id_result in id_rows {
            let id = id_result?;
            if visited.insert(id.clone()) {
                next_frontier.push(id);
            }
        }

        frontier = next_frontier;
    }

    // Collect all discovered memories (excluding the root) in a single batch.
    let discovered: Vec<String> = visited.into_iter().filter(|id| id != memory_id).collect();
    get_many(conn, &discovered)
}

/// Fetch multiple memories by ID in a single query. Public entry point
/// for cross-module batch lookups (e.g. semantic recall).
pub fn get_many_pub(conn: &Connection, ids: &[String]) -> Result<Vec<Memory>> {
    get_many(conn, ids)
}

/// Fetch multiple memories by ID in a single query.
fn get_many(conn: &Connection, ids: &[String]) -> Result<Vec<Memory>> {
    get_many_eligible(conn, ids, true, false)
}

/// Fetch multiple memories by ID, applying archive/expiry eligibility in SQL.
/// The eligibility clauses mirror `append_filters` exactly.
pub(crate) fn get_many_eligible(
    conn: &Connection,
    ids: &[String],
    include_archived: bool,
    exclude_expired: bool,
) -> Result<Vec<Memory>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders: String = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!(
        "SELECT id, namespace, kind, title, summary, content, tags_text,
                source, source_ref, confidence, importance, metadata_json,
                valid_from, valid_until, archived_at, created_at, updated_at,
                last_accessed_at, access_count
         FROM memories m WHERE id IN ({placeholders})"
    );
    if !include_archived {
        sql.push_str(" AND m.archived_at IS NULL");
        sql.push_str(crate::knowledge::CURRENT_SQL);
    }
    if exclude_expired {
        sql.push_str(" AND (valid_until IS NULL OR datetime(valid_until) > datetime('now'))");
    }
    let params: Vec<Box<dyn rusqlite::types::ToSql>> = ids
        .iter()
        .map(|id| -> Box<dyn rusqlite::types::ToSql> { Box::new(id.clone()) })
        .collect();
    let param_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    crate::db::read_snapshot(conn, || {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(param_refs.as_slice(), row_to_memory_raw)?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row_to_memory(row?)?);
        }
        crate::knowledge::annotate(conn, &mut result)?;
        Ok(result)
    })
}

// ---------------------------------------------------------------------------
// Schema info
// ---------------------------------------------------------------------------

/// Return a human-readable summary of the database schema.
pub fn schema_info(conn: &Connection) -> Result<String> {
    let versions = crate::migrations::applied_versions(conn)?;

    let table_count: u32 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'memory_fts%'",
        [],
        |row| row.get(0),
    )?;

    // Single query for both total and active counts.
    let (memory_count, active_count): (u32, u32) = conn.query_row(
        "SELECT COUNT(*), COUNT(CASE WHEN archived_at IS NULL THEN 1 END) FROM memories",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    let mut info = String::new();
    info.push_str("# Clio Database Schema\n\n");
    info.push_str(&format!("Tables: {table_count}\n"));
    info.push_str(&format!("Total memories: {memory_count}\n"));
    info.push_str(&format!("Active memories: {active_count}\n"));
    info.push_str(&format!(
        "Archived memories: {}\n",
        memory_count - active_count
    ));
    info.push_str(&format!("Migrations applied: {}\n", versions.join(", ")));

    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validity_dates_are_validated_on_remember_and_update() {
        let conn = crate::db::open_in_memory().unwrap();
        let settings = crate::settings::Settings::default();
        for field in ["valid_from", "valid_until"] {
            for value in ["never", "next Friday", "2999/01/01", "2026-02-30",
                "2999-01-01t12:00:00z", "2999-01-01T12:00:00+23:00", "2999-01-01T12:00:60Z"] {
                let mut input = serde_json::json!({"content": "date validation"});
                input[field] = value.into();
                let error = remember(&conn, &serde_json::from_value(input).unwrap(), &settings)
                    .unwrap_err();
                assert!(error.to_string().contains("2026-11-15"));
            }
            for value in [
                "2999-01-01",
                "2999-01-01T12:30:00",
                "2999-01-01T12:30:00.123",
                "2999-01-01T12:30:00Z",
                "2999-01-01T12:30:00+01:00",
            ] {
                let mut input = serde_json::json!({"content": "valid date"});
                input[field] = value.into();
                let memory =
                    remember(&conn, &serde_json::from_value(input).unwrap(), &settings).unwrap();
                let mut patch = serde_json::json!({});
                patch[field] = "never".into();
                assert!(
                    update(
                        &conn,
                        &memory.id,
                        &serde_json::from_value(patch).unwrap(),
                        &settings
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn expired_retrieval_preserves_history_and_export() {
        let conn = crate::db::open_in_memory().unwrap();
        let input = serde_json::from_value::<RememberInput>(serde_json::json!({
            "content": "expired release procedure", "valid_until": "2000-01-01T00:00:00Z"
        })).unwrap();
        let memory = remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        let query = RecallQuery { query: Some("release".into()), exclude_expired: true, ..Default::default() };
        assert_eq!(recall_ordinary(&conn, &query, None).unwrap().0.total, 0);
        assert_eq!(recall_ordinary(&conn, &RecallQuery { exclude_expired: false, ..query }, None).unwrap().0.total, 1);
        crate::embeddings::store_embedding(&conn, &memory.id, "test", 2, &[1.0, 0.0]).unwrap();
        assert!(crate::embeddings::semantic_recall(&conn, "release", &[1.0, 0.0], "test", None, false, true, None, 10).unwrap().is_empty());
        let mut exported = Vec::new();
        assert_eq!(crate::export::export_jsonl(&conn, &mut exported, None, false).unwrap(), 1);
        assert!(String::from_utf8(exported).unwrap().contains(&memory.id));
        assert_eq!(get(&conn, &memory.id).unwrap().id, memory.id);
    }

    #[test]
    fn ordinary_recall_widens_only_empty_totals() {
        let conn = crate::db::open_in_memory().unwrap();
        remember(&conn, &serde_json::from_value::<RememberInput>(serde_json::json!({
            "namespace": "global", "content": "release procedure"
        })).unwrap(), &crate::settings::Settings::default()).unwrap();
        let query = RecallQuery { query: Some("release missing".into()), ..Default::default() };
        let (result, widened) = recall_ordinary(&conn, &query, Some("demo")).unwrap();
        assert!(widened);
        assert_eq!(result.total, 1);
        let query = RecallQuery {
            query: Some("release procedure".into()),
            offset: 10,
            ..query
        };
        let (result, widened) = recall_ordinary(&conn, &query, Some("demo")).unwrap();
        assert!(!widened);
        assert_eq!(result.total, 1);
        assert!(result.items.is_empty());
        let query = RecallQuery { query: Some("is it on".into()), ..Default::default() };
        assert!(!recall_ordinary(&conn, &query, None).unwrap().1);
    }

    #[test]
    fn importance_clamp_reaches_the_recall_ordering() {
        let conn = crate::db::open_in_memory().unwrap();
        let store = |content: &str, importance: i32| {
            let input = serde_json::from_value::<RememberInput>(serde_json::json!({
                "content": content, "importance": importance
            }))
            .unwrap();
            remember(&conn, &input, &crate::settings::Settings::default()).unwrap()
        };
        // The better text match is rated low, the weaker one high.
        let better = store("lease expiry", 1);
        let weaker = store("lease expiry and a good deal of other words besides", 5);
        let first = |clamp: f64, decay_lambda: f64| {
            let query = RecallQuery {
                query: Some("lease expiry".into()),
                scoring: Some(crate::settings::ScoringConfig {
                    decay_lambda,
                    importance_clamp: clamp,
                    ..Default::default()
                }),
                skip_access_tracking: true,
                ..Default::default()
            };
            recall(&conn, &query).unwrap().items[0].memory.id.clone()
        };
        assert_eq!(first(3.0, 0.01), weaker.id, "full weight: importance wins");
        assert_eq!(first(1.0, 0.01), better.id, "off: the text match wins");
        assert_eq!(
            first(3.0, 0.0),
            better.id,
            "decay off keeps plain BM25 order"
        );
    }

    #[test]
    fn any_term_query_drops_stopwords_and_joins_with_or() {
        let q = sanitise_fts_query_any("why does the sidebar resize drag feel laggy");
        assert_eq!(
            q,
            "\"sidebar\" OR \"resize\" OR \"drag\" OR \"feel\" OR \"laggy\""
        );
    }

    #[test]
    fn any_term_query_dedupes_and_strips_punctuation() {
        let q = sanitise_fts_query_any("Spool, spool! (durability)");
        assert_eq!(q, "\"spool\" OR \"durability\"");
    }

    #[test]
    fn any_term_query_falls_back_to_all_terms_when_nothing_survives() {
        assert_eq!(
            sanitise_fts_query_any("the it"),
            sanitise_fts_query("the it"),
            "short or stopword-only queries keep the all-terms form"
        );
    }
}

#[cfg(test)]
mod delivery_query_tests {
    #[test]
    fn term_counts_use_stemming_and_accents_on_read_only_connections() {
        let conn = crate::db::open_in_memory().unwrap();
        for i in 0..4 {
            let input = serde_json::from_value(serde_json::json!({"content":format!("common ordinary generic frequent repeated broad general context request implementation memory system {i}")})).unwrap();
            super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        }
        let input =
            serde_json::from_value(serde_json::json!({"content":"verifications cafe CLIO-123"})).unwrap();
        super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let query = super::informative_query(&conn, "common ordinary generic frequent repeated broad general context request implementation memory system verification café /tmp/fix-123/code.rs 2026-11-14 CLIO-123", None).unwrap();
        assert!(query.contains("verification"));
        assert!(query.contains("café"));
        assert!(query.contains("clio-123"));
        assert!(!query.contains("system"));
        assert!(!query.contains("/"));
        assert!(!query.contains("2026-11-14"));
        assert_eq!(
            super::informative_query(&conn, "/tmp/code.rs atomic", None).unwrap(),
            "atomic"
        );
    }

    #[test]
    fn scoped_term_selection_ignores_filler_absent_from_the_project() {
        let conn = crate::db::open_in_memory().unwrap();
        let store = |namespace: &str, content: &str| {
            let input = serde_json::from_value(
                serde_json::json!({"namespace": namespace, "content": content}),
            )
            .unwrap();
            super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap()
        };
        // The project's own words are common in the project; the filler is
        // rare across the store and absent from the project.
        let lease = store("project:ledger", "leases never expire for agents");
        store("project:ledger", "leases and expiry for agents");
        let filler = "perhaps increasingly tightly certainly properly really seemingly \
                      somewhat thought finding stuck allowed";
        store("project:other", filler);
        let prompt = format!("{filler} leases expire agents");
        let prompt = prompt.as_str();
        let scoped = crate::models::RecallQuery {
            query: Some(prompt.into()),
            namespace: Some("project:ledger".into()),
            match_any_term: true,
            scoring: Some(crate::settings::ScoringConfig::default()),
            ..Default::default()
        };
        let mut kept: Vec<String> = super::informative_query(&conn, prompt, Some(&scoped))
            .unwrap()
            .split(' ')
            .map(String::from)
            .collect();
        kept.sort();
        assert_eq!(kept, ["agents", "expire", "leases"]);
        let found = super::recall(&conn, &scoped).unwrap();
        assert!(found.items.iter().any(|i| i.memory.id == lease.id));

        // Counting across the whole store keeps the filler and loses the topic.
        let unscoped = crate::models::RecallQuery {
            scoring: Some(crate::settings::ScoringConfig {
                scoped_terms: false,
                ..Default::default()
            }),
            ..scoped
        };
        assert_eq!(super::recall(&conn, &unscoped).unwrap().total, 0);
    }

    #[test]
    fn queryless_recall_and_scoped_recall_do_not_track_access() {
        let conn = crate::db::open_in_memory().unwrap();
        let input = serde_json::from_value(serde_json::json!({"namespace":"project:read", "kind":"fact", "content":"Browsing fixture"})).unwrap();
        let m = super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        let q = crate::models::RecallQuery {
            kind: Some("fact".into()),
            ..Default::default()
        };
        super::recall(&conn, &q).unwrap();
        super::recall_scoped(&conn, &q, "project:read").unwrap();
        let after = super::get_raw(&conn, &m.id).unwrap();
        assert_eq!(after.access_count, 0);
        assert!(after.last_accessed_at.is_none());
    }

    #[test]
    fn long_queries_keep_identifiers_and_rare_terms() {
        let conn = crate::db::open_in_memory().unwrap();
        for i in 0..3 {
            let input = serde_json::from_value(serde_json::json!({"content":format!("common ordinary generic frequent repeated broad general context request implementation memory system {i}")})).unwrap();
            super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        }
        let input = serde_json::from_value(
            serde_json::json!({"content":"rareword CLIO-123 touch_accessed"}),
        )
        .unwrap();
        super::remember(&conn, &input, &crate::settings::Settings::default()).unwrap();
        let query = super::informative_query(&conn, "common ordinary generic frequent repeated broad general context request implementation memory system rareword CLIO-123 touch_accessed", None).unwrap();
        assert!(query.contains("rareword"));
        assert!(query.contains("clio-123"));
        assert!(query.contains("touch_accessed"));
        // A pasted log full of identifiers that occur nowhere must not push
        // out the one prose term that does.
        let pasted = "request_id trace_id span_id build_id job_id run_id user_id org_id \
                      node_id pod_id shard_id lease_id batch_id rareword";
        let query = super::informative_query(&conn, pasted, None).unwrap();
        assert!(query.contains("rareword"), "{query}");
        assert_eq!(
            super::informative_query(&conn, "spool atomic rename", None).unwrap(),
            "spool atomic rename"
        );
    }
}
