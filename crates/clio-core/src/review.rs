//! Review queue for low-confidence captures.
//!
//! Items that fall below the configured confidence threshold are held in
//! the review queue rather than being stored directly as memories. Users
//! can then approve, reject, or edit them before promotion to the main
//! memory store.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{ClioError, Result};
use crate::models::{Memory, new_id, now_utc};

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// A single item in the review queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewItem {
    pub id: String,
    pub content: String,
    pub suggested_namespace: String,
    pub suggested_kind: String,
    pub suggested_title: Option<String>,
    pub suggested_summary: Option<String>,
    pub suggested_tags: Vec<String>,
    pub suggested_importance: i32,
    pub suggested_confidence: Option<f64>,
    pub source_route: Option<String>,
    pub source_ref: Option<String>,
    pub metadata: serde_json::Value,
    pub status: String,
    pub created_at: String,
    pub reviewed_at: Option<String>,
}

/// Read-only comparison data. The original queue item remains the unit of approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewGroup {
    pub current: Option<ReviewTarget>,
    pub items: Vec<ReviewProposal>,
    /// Opaque key for joining pages even if the target is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Where the group's next page starts. Absent on its last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewTarget {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub title: Option<String>,
    pub content: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewProposal {
    #[serde(flatten)]
    pub item: ReviewItem,
    pub reason: Option<String>,
    pub revision: Option<String>,
}

/// Input for creating a review queue item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewInput {
    pub content: String,
    #[serde(default = "default_namespace")]
    pub suggested_namespace: String,
    #[serde(default = "default_kind")]
    pub suggested_kind: String,
    pub suggested_title: Option<String>,
    pub suggested_summary: Option<String>,
    #[serde(default)]
    pub suggested_tags: Vec<String>,
    #[serde(default = "default_importance")]
    pub suggested_importance: i32,
    pub suggested_confidence: Option<f64>,
    pub source_route: Option<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default = "default_metadata")]
    pub metadata: serde_json::Value,
}

/// Edits to apply to a review item. All fields are optional; only provided
/// fields are updated.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewEdits {
    pub namespace: Option<String>,
    pub kind: Option<String>,
    pub title: Option<Option<String>>,
    pub summary: Option<Option<String>>,
    pub tags: Option<Vec<String>>,
    pub importance: Option<i32>,
    pub confidence: Option<Option<f64>>,
}

/// Aggregated review queue statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewStats {
    pub pending: u32,
    pub approved: u32,
    pub rejected: u32,
    pub edited: u32,
    pub total: u32,
}

fn default_namespace() -> String {
    "global".into()
}

fn default_kind() -> String {
    "note".into()
}

fn default_importance() -> i32 {
    3
}

fn default_metadata() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

// ---------------------------------------------------------------------------
// Queue operations
// ---------------------------------------------------------------------------

/// Insert a new item into the review queue.
pub fn queue_for_review(conn: &Connection, input: &ReviewInput) -> Result<ReviewItem> {
    let id = new_id();
    let now = now_utc();
    let tags_text = input.suggested_tags.join(" ");
    // A duplicate decision receipt is issued only after an explicit decision.
    let mut metadata = input.metadata.clone();
    if let Some(fields) = metadata.as_object_mut() {
        fields.remove("resolution");
    }
    let metadata_str = serde_json::to_string(&metadata)?;

    conn.execute(
        "INSERT INTO review_queue (id, content, suggested_namespace, suggested_kind,
            suggested_title, suggested_summary, suggested_tags, suggested_importance,
            suggested_confidence, source_route, source_ref, metadata_json, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', ?13)",
        params![
            id,
            input.content,
            input.suggested_namespace,
            input.suggested_kind,
            input.suggested_title,
            input.suggested_summary,
            tags_text,
            input.suggested_importance,
            input.suggested_confidence,
            input.source_route,
            input.source_ref,
            metadata_str,
            now,
        ],
    )?;

    get_review(conn, &id)
}

/// List captures awaiting approval, including edited items (oldest first).
pub fn list_pending(conn: &Connection, limit: u32) -> Result<Vec<ReviewItem>> {
    let mut stmt = conn.prepare(
        "SELECT id, content, suggested_namespace, suggested_kind, suggested_title,
                suggested_summary, suggested_tags, suggested_importance, suggested_confidence,
                source_route, source_ref, metadata_json, status, created_at, reviewed_at
         FROM review_queue
         WHERE status IN ('pending', 'edited')
         ORDER BY rtrim(created_at, 'Z') ASC, id ASC
         LIMIT ?1",
    )?;

    let rows = stmt.query_map(params![limit], row_to_review_item)?;

    let mut items = Vec::new();
    for row_result in rows {
        items.push(parse_review_row(row_result?)?);
    }
    Ok(items)
}

/// Proposals returned per group unless the caller asks for another number,
/// and the most any caller can have in one reply.
pub const DEFAULT_PROPOSAL_LIMIT: u32 = 10;
pub const MAX_PROPOSAL_LIMIT: u32 = 100;

/// Assign each pending proposal to its group. Walk only unambiguous chains
/// before grouping. UNION stops cycles and a chain with no unique terminal
/// keeps its original key for manual review. `position` sorts by creation:
/// timestamps vary in precision, so without its `Z` the shorter of two that
/// agree so far is the earlier, and the space keeps the ID out of the digits.
const PENDING_CANDIDATES: &str = "WITH RECURSIVE candidates AS (
   SELECT id, created_at, suggested_namespace, suggested_kind,
     CASE WHEN json_type(metadata_json, '$.possible_duplicate_of') = 'text'
          THEN json_extract(metadata_json, '$.possible_duplicate_of') END AS target
   FROM review_queue WHERE status IN ('pending', 'edited')";
const PENDING_GROUPS: &str = "
 ), chain(original, current_id) AS (
   SELECT target, target FROM candidates WHERE target IS NOT NULL
   UNION
   SELECT c.original, s.from_memory_id FROM chain c JOIN memory_links s
     ON s.to_memory_id = c.current_id AND s.relationship = 'supersedes'
   WHERE NOT EXISTS (SELECT 1 FROM memory_links other
     WHERE other.to_memory_id = c.current_id AND other.relationship = 'supersedes'
       AND other.from_memory_id != s.from_memory_id)
 ), terminal AS (
   SELECT original, current_id FROM chain
   WHERE NOT EXISTS (SELECT 1 FROM memory_links s
     WHERE s.to_memory_id = current_id AND s.relationship = 'supersedes')
 ), pending AS (
   SELECT id, rtrim(created_at, 'Z') || ' ' || id AS position, CASE WHEN target IS NOT NULL
     THEN json_array(suggested_namespace, suggested_kind, COALESCE(current_id, target))
     ELSE id END AS group_id
   FROM candidates LEFT JOIN terminal ON target = original
 )";

const REVIEW_COLUMNS: &str = "id, content, suggested_namespace, suggested_kind, suggested_title,
    suggested_summary, suggested_tags, suggested_importance, suggested_confidence,
    source_route, source_ref, metadata_json, status, created_at, reviewed_at";

/// Compare the oldest groups of unresolved captures with their current
/// memories, returning the first proposals of each.
pub fn list_groups(conn: &Connection, limit: u32, proposal_limit: u32) -> Result<Vec<ReviewGroup>> {
    let size = page_size(proposal_limit)?;
    let mut stmt = conn.prepare(&format!(
        "{PENDING_CANDIDATES}{PENDING_GROUPS}, oldest AS (
           SELECT group_id, MIN(position) AS first_seen FROM pending
           GROUP BY group_id ORDER BY first_seen LIMIT ?1
         ), ranked AS (
           SELECT id, group_id, first_seen, position,
                  ROW_NUMBER() OVER (PARTITION BY group_id ORDER BY position) AS place
           FROM pending JOIN oldest USING (group_id)
         ), budget AS (
           SELECT MIN(?2, ?3 / COUNT(*)) AS page_size FROM oldest
         )
         SELECT {REVIEW_COLUMNS}, group_id, position, page_size FROM ranked JOIN review_queue USING (id)
         CROSS JOIN budget WHERE place <= page_size + 1 ORDER BY first_seen, group_id, place"
    ))?;
    // One extra row shows whether a group continues.
    read_groups(
        conn,
        stmt.query(params![
            limit.min(MAX_PROPOSAL_LIMIT),
            size,
            MAX_PROPOSAL_LIMIT
        ])?,
    )
}

/// The proposals of one group that follow `cursor`, a `next_cursor` from an
/// earlier page. It marks a place rather than a count, so a decision on an
/// earlier proposal cannot make the next page skip one. Empty when nothing
/// follows, and an error once the group itself has gone.
pub fn list_group_after(
    conn: &Connection,
    cursor: &str,
    proposal_limit: u32,
) -> Result<Vec<ReviewGroup>> {
    let size = page_size(proposal_limit)?;
    let (key, position): (String, String) = serde_json::from_str(cursor).map_err(|_| {
        ClioError::Validation("proposal cursor must be a next_cursor from inbox groups".into())
    })?;
    let (namespace, kind, target): (String, String, String) = serde_json::from_str(&key)
        .map_err(|_| ClioError::Validation("invalid proposal group cursor".into()))?;
    crate::db::read_snapshot(conn, || {
        let changed = || ClioError::Conflict("this group has changed. Refresh the inbox".into());
        // An ambiguous chain keeps its original key, just as on the first page.
        let originals = match crate::knowledge::current_replacement(conn, &target) {
            Ok(Some(_)) => return Err(changed()),
            Err(ClioError::Conflict(_)) => vec![target],
            Err(error) => return Err(error),
            Ok(None) => {
                let mut stmt = conn.prepare(
                    "WITH RECURSIVE predecessors(id) AS (
                       SELECT ?1 UNION
                       SELECT s.to_memory_id FROM predecessors p JOIN memory_links s
                         ON s.from_memory_id = p.id AND s.relationship = 'supersedes'
                       WHERE NOT EXISTS (SELECT 1 FROM memory_links other
                         WHERE other.to_memory_id = s.to_memory_id AND other.relationship = 'supersedes'
                           AND other.from_memory_id != s.from_memory_id)
                     ) SELECT id FROM predecessors",
                )?;
                stmt.query_map([target], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?
            }
        };
        // Seek into each original target's index range. Only the first page
        // of keys from each range can contribute to this merged page.
        let mut seek = conn.prepare(SEEK_EVIDENCE)?;
        let mut page = std::collections::BTreeMap::new();
        for original in &originals {
            let mut rows = seek.query(params![namespace, kind, original, position, size + 1])?;
            while let Some(row) = rows.next()? {
                page.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
                if page.len() > size + 1 {
                    page.pop_last();
                }
            }
        }
        if page.is_empty() {
            for original in originals {
                if seek.exists(params![namespace, kind, original, "", 1])? {
                    return Ok(vec![]);
                }
            }
            return Err(changed());
        }
        let ids = serde_json::to_string(&page.into_values().collect::<Vec<_>>())?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {REVIEW_COLUMNS}, ?1 AS group_id, rtrim(created_at, 'Z') || ' ' || id AS position, ?3
             FROM review_queue WHERE id IN (SELECT value FROM json_each(?2)) ORDER BY position"
        ))?;
        read_groups(conn, stmt.query(params![key, ids, size])?)
    })
}

const SEEK_EVIDENCE: &str = "SELECT rtrim(created_at, 'Z') || ' ' || id AS position, id
    FROM review_queue WHERE status IN ('pending', 'edited') AND json_valid(metadata_json)
      AND json_type(metadata_json, '$.possible_duplicate_of') = 'text'
      AND suggested_namespace = ?1 AND suggested_kind = ?2
      AND json_extract(metadata_json, '$.possible_duplicate_of') = ?3
      AND (rtrim(created_at, 'Z') || ' ' || id) > ?4
    ORDER BY position LIMIT ?5";

/// Refresh a single edited capture even if it moved outside the oldest groups.
pub fn group_for_review(conn: &Connection, id: &str) -> Result<Vec<ReviewGroup>> {
    let mut stmt = conn.prepare(&format!(
        "{PENDING_CANDIDATES} AND id = ?1{PENDING_GROUPS}
         SELECT {REVIEW_COLUMNS}, group_id, position, 1
         FROM pending JOIN review_queue USING (id)"
    ))?;
    read_groups(conn, stmt.query([id])?)
}

fn page_size(proposal_limit: u32) -> Result<usize> {
    if proposal_limit == 0 {
        return Err(ClioError::Validation(
            "proposal limit must be positive".into(),
        ));
    }
    Ok(proposal_limit.min(MAX_PROPOSAL_LIMIT) as usize)
}

fn read_groups(conn: &Connection, mut rows: rusqlite::Rows) -> Result<Vec<ReviewGroup>> {
    let mut groups: Vec<ReviewGroup> = Vec::new();
    let mut previous = None;
    let mut last = String::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(15)?;
        if previous.as_ref() == Some(&key) {
            let group = groups.last_mut().expect("group created on first row");
            if group.items.len() == row.get::<_, usize>(17)? {
                group.next_cursor = Some(serde_json::to_string(&(&key, &last))?);
                continue;
            }
        }
        let item = parse_review_row(row_to_review_item(row)?)?;
        last = row.get(16)?;
        if previous.as_ref() != Some(&key) {
            groups.push(ReviewGroup {
                current: comparison_target(conn, &item)?,
                items: Vec::new(),
                group_id: Some(format!("{:x}", Sha256::digest(key.as_bytes()))),
                next_cursor: None,
            });
            previous = Some(key);
        }
        let group = groups.last_mut().expect("group created on first row");
        let (reason, revision) = match &group.current {
            Some(target) => (
                Some(crate::capture::review_reason(&target.content, &item.content).to_string()),
                Some(comparison_revision(target, &item)?),
            ),
            None => (None, None),
        };
        group.items.push(ReviewProposal {
            item,
            reason,
            revision,
        });
    }
    Ok(groups)
}

fn comparison_target(conn: &Connection, item: &ReviewItem) -> Result<Option<ReviewTarget>> {
    let Some(id) = item.metadata["possible_duplicate_of"].as_str() else {
        return Ok(None);
    };
    let current = match crate::knowledge::current_replacement(conn, id) {
        Ok(next) => next.unwrap_or_else(|| id.to_owned()),
        // Leave a stale or ambiguous proposal individually reviewable.
        Err(ClioError::Conflict(_) | ClioError::NotFound(_) | ClioError::Validation(_)) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    Ok(conn
        .query_row(
            "SELECT id, title, content, updated_at, summary FROM memories
         WHERE id = ?1 AND namespace = ?2 AND kind = ?3 AND archived_at IS NULL
           AND (valid_until IS NULL OR datetime(valid_until) > datetime('now'))",
            params![current, item.suggested_namespace, item.suggested_kind],
            |r| {
                Ok(ReviewTarget {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    content: r.get(2)?,
                    updated_at: r.get(3)?,
                    summary: r.get(4)?,
                })
            },
        )
        .optional()?)
}

// Bind the decision to both sides of the comparison, including unsynchronised
// edits to suggestions (the queue has no separate modification timestamp).
fn comparison_revision(target: &ReviewTarget, item: &ReviewItem) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(target, item))?)
    ))
}

/// Fetch a single review item by ID.
pub fn get_review(conn: &Connection, id: &str) -> Result<ReviewItem> {
    let mut stmt = conn.prepare(
        "SELECT id, content, suggested_namespace, suggested_kind, suggested_title,
                suggested_summary, suggested_tags, suggested_importance, suggested_confidence,
                source_route, source_ref, metadata_json, status, created_at, reviewed_at
         FROM review_queue
         WHERE id = ?1",
    )?;

    let raw = stmt
        .query_row(params![id], row_to_review_item)
        .optional()?
        .ok_or_else(|| ClioError::NotFound(format!("review item {id}")))?;

    parse_review_row(raw)
}

/// Approve a review item: create a Memory from the suggested fields, then
/// mark the review item as approved.
pub fn approve_review(
    conn: &Connection,
    id: &str,
    settings: &crate::settings::Settings,
) -> Result<Memory> {
    approve(conn, id, settings, None)
}

/// Explicitly accept one sighting or replace one fact with a linked successor.
pub fn resolve_duplicate(
    conn: &Connection,
    id: &str,
    decision: &str,
    revision: &str,
    settings: &crate::settings::Settings,
) -> Result<Memory> {
    if !matches!(decision, "same" | "supersede") {
        return Err(ClioError::Validation("expected same or supersede".into()));
    }
    approve(conn, id, settings, Some((decision, revision)))
}

fn approve(
    conn: &Connection,
    id: &str,
    settings: &crate::settings::Settings,
    resolution: Option<(&str, &str)>,
) -> Result<Memory> {
    let owns_transaction = conn.is_autocommit();
    conn.execute_batch(if owns_transaction {
        "BEGIN IMMEDIATE"
    } else {
        "SAVEPOINT approve_review"
    })?;
    // The flag says whether the approval stored text that needs an embedding.
    let result = (|| -> Result<(Memory, bool)> {
        let mut item = get_review(conn, id)?;
        // The reply to a committed decision can be lost. Repeating exactly
        // that decision returns its result instead of reporting a conflict.
        if let Some((decision, revision)) = resolution.filter(|_| item.status == "approved") {
            let accepted = &item.metadata["resolution"];
            if accepted["decision"] == decision && accepted["revision"] == revision {
                if let Some(memory_id) = accepted["memory_id"].as_str() {
                    return Ok((crate::repository::get_raw(conn, memory_id)?, false));
                }
            }
        }
        let comparison = if let Some((_, revision)) = resolution {
            if item.metadata.get("canonical_memory_id").is_some()
                || item.metadata.get("revive_memory_id").is_some()
            {
                return Err(ClioError::Validation(
                    "this item requires ordinary review".into(),
                ));
            }
            let target = comparison_target(conn, &item)?
                .ok_or_else(|| ClioError::Conflict("no current match. Refresh the inbox".into()))?;
            if comparison_revision(&target, &item)? != revision {
                return Err(ClioError::Conflict(
                    "comparison changed. Refresh the inbox".into(),
                ));
            }
            Some(target)
        } else {
            None
        };
        // Older pending rows may predate the reservation of this field.
        if let Some(fields) = item.metadata.as_object_mut() {
            fields.remove("resolution");
        }
        let now = now_utc();
        let changed = conn.execute(
            "UPDATE review_queue SET status = 'approved', reviewed_at = ?1, metadata_json = ?3
             WHERE id = ?2 AND status IN ('pending', 'edited')",
            params![now, id, serde_json::to_string(&item.metadata)?],
        )?;
        if changed == 0 {
            let current = get_review(conn, id)?;
            return Err(ClioError::Validation(format!(
                "cannot approve review item with status '{}'",
                current.status
            )));
        }
        let upsert = item.source_route.is_some() && item.source_ref.is_some();
        // Provenance-backed items must reach remember() so source/source_ref
        // idempotency is preserved. Unprovenanced duplicates can reuse the
        // existing memory without creating a second row.
        // Attention data queued with the item (e.g. an inferred follow-up from
        // a checkpoint) opens attention atomically with the approval.
        let attention_data = item
            .metadata
            .get("attention")
            .filter(|value| value.is_object())
            .cloned();

        if let (Some(target), Some((decision, _))) = (&comparison, resolution) {
            if decision == "same" {
                let memory = crate::repository::get_raw(conn, &target.id)?;
                crate::occurrences::record_occurrence(
                    conn,
                    &target.id,
                    item.source_route.as_deref(),
                    item.source_ref.as_deref(),
                    None,
                )?;
                conn.execute(
                    "UPDATE review_queue SET metadata_json = json_set(metadata_json,
                       '$.confirmed_same_as', ?1, '$.canonical_updated_at', ?2) WHERE id = ?3",
                    params![target.id, target.updated_at, id],
                )?;
                open_attention_from_metadata(conn, &memory, attention_data.as_ref())?;
                return Ok((memory, false));
            }
            if crate::repository::find_content_duplicate(
                conn,
                &item.suggested_namespace,
                &item.content,
            )?
            .is_some()
            {
                return Err(ClioError::Conflict(
                    "this content is already stored. Review the existing fact".into(),
                ));
            }
        }

        // A capture that met an archived memory again was queued as a
        // proposal to bring it back. Approval is the explicit decision that
        // un-archives it; the sighting itself was recorded at capture time.
        if let Some(archived) = item
            .metadata
            .get("revive_memory_id")
            .and_then(|value| value.as_str())
        {
            validate_review_twin(conn, &item, archived, true)?;
            // A person has just decided this should be seen again, so an
            // expiry that has already passed goes too; otherwise the
            // approved memory would still be hidden.
            conn.execute(
                "UPDATE memories SET valid_until = NULL
                     WHERE id = ?1 AND datetime(valid_until) <= datetime('now')",
                params![archived],
            )?;
            let memory = crate::repository::unarchive(conn, archived)?;
            open_attention_from_metadata(conn, &memory, attention_data.as_ref())?;
            return Ok((memory, true));
        }

        // A queued suggestion whose content already had a canonical memory at
        // capture time attaches to that memory rather than storing a
        // duplicate row (the checkpoint stamped its ID into the metadata).
        if let Some(canonical) = item
            .metadata
            .get("canonical_memory_id")
            .and_then(|value| value.as_str())
        {
            validate_review_twin(conn, &item, canonical, false)?;
            crate::capture::revive_expired_twin(conn, canonical, &item.metadata)?;
            let memory = crate::repository::get_raw(conn, canonical)?;
            crate::occurrences::record_occurrence(
                conn,
                &memory.id,
                item.source_route.as_deref(),
                item.source_ref.as_deref(),
                None,
            )?;
            open_attention_from_metadata(conn, &memory, attention_data.as_ref())?;
            return Ok((memory, true));
        }

        if !upsert {
            if let Some(existing_id) = crate::repository::find_content_duplicate(
                conn,
                &item.suggested_namespace,
                &item.content,
            )? {
                crate::capture::revive_expired_twin(conn, &existing_id, &item.metadata)?;
                let memory = crate::repository::get(conn, &existing_id)?;
                crate::occurrences::record_occurrence(
                    conn,
                    &memory.id,
                    item.source_route.as_deref(),
                    item.source_ref.as_deref(),
                    None,
                )?;
                open_attention_from_metadata(conn, &memory, attention_data.as_ref())?;
                return Ok((memory, true));
            }
        }

        let valid_until = crate::capture::expiry_from_metadata(&item.metadata);
        let input = crate::models::RememberInput {
            namespace: item.suggested_namespace,
            kind: item.suggested_kind,
            title: item.suggested_title,
            summary: item.suggested_summary,
            content: item.content,
            tags: item.suggested_tags,
            source: item.source_route,
            source_ref: item.source_ref,
            confidence: item.suggested_confidence,
            importance: item.suggested_importance,
            valid_from: None,
            valid_until,
            // A replacement must never mutate its predecessor, even when
            // another writer has already used this provenance pair.
            upsert: upsert && item.metadata.get("possible_duplicate_of").is_none(),
            metadata: item.metadata,
        };

        let memory = crate::repository::remember(conn, &input, settings)?;
        if let Some(target) = comparison {
            crate::repository::link(
                conn,
                &crate::models::LinkInput {
                    from_memory_id: memory.id.clone(),
                    to_memory_id: target.id,
                    relationship: "supersedes".into(),
                    metadata: serde_json::json!({"review_id": id}),
                },
            )?;
        }
        crate::occurrences::record_occurrence(
            conn,
            &memory.id,
            memory.source.as_deref(),
            memory.source_ref.as_deref(),
            None,
        )?;
        open_attention_from_metadata(conn, &memory, attention_data.as_ref())?;
        Ok((memory, true))
    })()
    .and_then(|(memory, changed)| {
        let item = get_review(conn, id)?;
        if let Some((decision, revision)) = resolution {
            conn.execute(
                "UPDATE review_queue SET metadata_json = json_set(metadata_json, '$.resolution',
                   json_object('decision', ?1, 'revision', ?2, 'memory_id', ?3)) WHERE id = ?4",
                params![decision, revision, memory.id, id],
            )?;
        }
        if let Some(target) = item.metadata["resolves"].as_str() {
            crate::checkpoint::record_resolution_candidate(
                conn,
                target,
                &memory.id,
                item.source_route.as_deref().unwrap_or("review"),
                &memory.namespace,
            );
        }
        Ok((memory, changed))
    });

    let (memory, changed) = match result {
        Ok(outcome) => {
            crate::db::finish_transaction(conn, owns_transaction, "approve_review")?;
            outcome
        }
        Err(e) => {
            crate::db::rollback_transaction(conn, owns_transaction, "approve_review");
            return Err(e);
        }
    };

    if changed && settings.auto_embed {
        if let Ok(backend) = crate::embeddings::create_backend(&settings.embeddings) {
            if let Err(e) = crate::embeddings::embed_and_store(conn, backend.as_ref(), &memory) {
                tracing::warn!("review approval auto-embed failed: {e}");
            }
        }
    }

    Ok(memory)
}

// A queued ID is evidence of an earlier match, not permission to act on
// changed content, another workspace or a superseded version.
fn validate_review_twin(
    conn: &Connection,
    item: &ReviewItem,
    id: &str,
    archived: bool,
) -> Result<()> {
    let current = crate::repository::get_raw(conn, id)?;
    if current.content != item.content
        || current.namespace != crate::context::canonical_namespace(&item.suggested_namespace)
        || current.archived_at.is_some() != archived
        || crate::knowledge::current_replacement(conn, id)?.is_some()
    {
        return Err(ClioError::Conflict(
            "the original match changed. Review the current memory before acting".into(),
        ));
    }
    Ok(())
}

/// Open attention on an approved memory when the review item's metadata
/// carries an `attention` object. Shares the approval transaction.
fn open_attention_from_metadata(
    conn: &Connection,
    memory: &Memory,
    attention: Option<&serde_json::Value>,
) -> Result<()> {
    let Some(value) = attention else {
        return Ok(());
    };
    let parsed: crate::capture::DistilledAttention =
        serde_json::from_value(value.clone()).unwrap_or_default();
    crate::attention::create_attention(
        conn,
        &crate::attention::AttentionInput {
            memory_id: memory.id.clone(),
            owner: parsed.owner,
            due_at: parsed.due_at,
            remind_at: parsed.remind_at,
            trigger: parsed.trigger,
            waiting_on: parsed.waiting_on,
            completion_condition: parsed.completion_condition,
            actor: Some("review".into()),
        },
    )?;
    Ok(())
}

/// Reject a review item.
pub fn reject_review(conn: &Connection, id: &str) -> Result<ReviewItem> {
    let now = now_utc();
    let changed = conn.execute(
        "UPDATE review_queue SET status = 'rejected', reviewed_at = ?1
         WHERE id = ?2 AND status IN ('pending', 'edited')",
        params![now, id],
    )?;
    if changed == 0 {
        let current = get_review(conn, id)?;
        return Err(ClioError::Validation(format!(
            "cannot reject review item with status '{}'",
            current.status
        )));
    }

    get_review(conn, id)
}

/// Edit the suggested fields of a review item. Only provided fields are
/// updated; the status is set to 'edited'.
pub fn edit_review(conn: &Connection, id: &str, edits: &ReviewEdits) -> Result<ReviewItem> {
    // Approving a revival proposal un-archives the stored memory as it is;
    // edits made here would be accepted and then thrown away.
    if let Some(archived) = get_review(conn, id)?
        .metadata
        .get("revive_memory_id")
        .and_then(|value| value.as_str())
    {
        return Err(ClioError::Validation(format!(
            "review item {id} proposes un-archiving memory {archived} and cannot be edited; \
             approve it, then update that memory"
        )));
    }

    if let Some(importance) = edits.importance {
        if !(1..=5).contains(&importance) {
            return Err(ClioError::Validation(format!(
                "importance must be between 1 and 5, got {importance}"
            )));
        }
    }

    // Build dynamic UPDATE query from provided edits.
    let mut set_clauses = Vec::new();
    let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

    if let Some(ref ns) = edits.namespace {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_namespace = ?{idx}"));
        param_values.push(Box::new(ns.clone()));
    }

    if let Some(ref kind) = edits.kind {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_kind = ?{idx}"));
        param_values.push(Box::new(kind.clone()));
    }

    if let Some(ref title) = edits.title {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_title = ?{idx}"));
        param_values.push(Box::new(title.clone()));
    }

    if let Some(ref summary) = edits.summary {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_summary = ?{idx}"));
        param_values.push(Box::new(summary.clone()));
    }

    if let Some(ref tags) = edits.tags {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_tags = ?{idx}"));
        param_values.push(Box::new(tags.join(" ")));
    }

    if let Some(importance) = edits.importance {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_importance = ?{idx}"));
        param_values.push(Box::new(importance));
    }

    if let Some(ref confidence) = edits.confidence {
        let idx = param_values.len() + 1;
        set_clauses.push(format!("suggested_confidence = ?{idx}"));
        param_values.push(Box::new(*confidence));
    }

    // Always set status to 'edited'.
    let idx = param_values.len() + 1;
    set_clauses.push(format!("status = ?{idx}"));
    param_values.push(Box::new("edited".to_string()));

    let idx = param_values.len() + 1;
    let sql = format!(
        "UPDATE review_queue SET {} WHERE id = ?{idx} AND status IN ('pending', 'edited')",
        set_clauses.join(", ")
    );
    param_values.push(Box::new(id.to_string()));

    let param_refs: Vec<&dyn rusqlite::types::ToSql> =
        param_values.iter().map(|p| p.as_ref()).collect();
    let changed = conn.execute(&sql, param_refs.as_slice())?;
    if changed == 0 {
        let current = get_review(conn, id)?;
        return Err(ClioError::Validation(format!(
            "cannot edit review item with status '{}'",
            current.status
        )));
    }

    get_review(conn, id)
}

/// Count review items by status.
pub fn review_stats(conn: &Connection) -> Result<ReviewStats> {
    let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM review_queue GROUP BY status")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
    })?;

    let mut pending = 0u32;
    let mut approved = 0u32;
    let mut rejected = 0u32;
    let mut edited = 0u32;

    for row_result in rows {
        let (status, count) = row_result?;
        match status.as_str() {
            "pending" => pending = count,
            "approved" => approved = count,
            "rejected" => rejected = count,
            "edited" => edited = count,
            _ => {}
        }
    }

    Ok(ReviewStats {
        pending,
        approved,
        rejected,
        edited,
        total: pending + approved + rejected + edited,
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Raw row from the review_queue table before tag parsing.
struct ReviewItemRow {
    id: String,
    content: String,
    suggested_namespace: String,
    suggested_kind: String,
    suggested_title: Option<String>,
    suggested_summary: Option<String>,
    suggested_tags: String,
    suggested_importance: i32,
    suggested_confidence: Option<f64>,
    source_route: Option<String>,
    source_ref: Option<String>,
    metadata_json: String,
    status: String,
    created_at: String,
    reviewed_at: Option<String>,
}

fn row_to_review_item(row: &rusqlite::Row) -> rusqlite::Result<ReviewItemRow> {
    Ok(ReviewItemRow {
        id: row.get(0)?,
        content: row.get(1)?,
        suggested_namespace: row.get(2)?,
        suggested_kind: row.get(3)?,
        suggested_title: row.get(4)?,
        suggested_summary: row.get(5)?,
        suggested_tags: row.get(6)?,
        suggested_importance: row.get(7)?,
        suggested_confidence: row.get(8)?,
        source_route: row.get(9)?,
        source_ref: row.get(10)?,
        metadata_json: row.get(11)?,
        status: row.get(12)?,
        created_at: row.get(13)?,
        reviewed_at: row.get(14)?,
    })
}

/// Parse a raw row into the public `ReviewItem`, splitting tags and parsing
/// metadata JSON.
fn parse_review_row(raw: ReviewItemRow) -> Result<ReviewItem> {
    let tags: Vec<String> = raw
        .suggested_tags
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect();

    let metadata: serde_json::Value = serde_json::from_str(&raw.metadata_json)?;

    Ok(ReviewItem {
        id: raw.id,
        content: raw.content,
        suggested_namespace: raw.suggested_namespace,
        suggested_kind: raw.suggested_kind,
        suggested_title: raw.suggested_title,
        suggested_summary: raw.suggested_summary,
        suggested_tags: tags,
        suggested_importance: raw.suggested_importance,
        suggested_confidence: raw.suggested_confidence,
        source_route: raw.source_route,
        source_ref: raw.source_ref,
        metadata,
        status: raw.status,
        created_at: raw.created_at,
        reviewed_at: raw.reviewed_at,
    })
}

#[cfg(test)]
mod comparison_tests {
    use super::*;
    use crate::{db, repository, settings::Settings};
    use serde_json::json;

    fn setup() -> (Connection, Memory) {
        let conn = db::open_in_memory().unwrap();
        let existing = repository::remember(
            &conn,
            &serde_json::from_value(json!({
                "namespace": "project:example", "kind": "fact", "title": "Polling",
                "content": "Poll every 5 minutes.", "source": "agent", "source_ref": "original"
            }))
            .unwrap(),
            &Settings::default(),
        )
        .unwrap();
        (conn, existing)
    }

    fn queue(conn: &Connection, target: &Memory, content: &str, source_ref: &str) -> ReviewItem {
        queue_for_review(
            conn,
            &serde_json::from_value(json!({
                "content": content, "suggested_title": "Polling",
                "suggested_namespace": target.namespace, "suggested_kind": target.kind,
                "source_route": "agent", "source_ref": source_ref,
                "metadata": {"possible_duplicate_of": target.id}
            }))
            .unwrap(),
        )
        .unwrap()
    }

    fn set_proposal_order(conn: &Connection) {
        // Variable precision timestamps from a fast loop can sort out of
        // insertion order. Give the fixture a fixed, strictly increasing clock.
        conn.execute(
            "UPDATE review_queue SET created_at = printf('2026-01-01T00:00:00.%06dZ', rowid)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn page_contains_the_whole_oldest_group_including_edited_evidence() {
        let (conn, old) = setup();
        let first = queue(&conn, &old, "Poll every 10 minutes.", "a");
        queue_for_review(
            &conn,
            &serde_json::from_value(json!({"content": "unrelated"})).unwrap(),
        )
        .unwrap();
        let last = queue(&conn, &old, "Poll every 5 minutes on the server.", "b");
        set_proposal_order(&conn);
        edit_review(
            &conn,
            &last.id,
            &serde_json::from_value(json!({"importance": 4})).unwrap(),
        )
        .unwrap();
        let page = list_groups(&conn, 1, 10).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].items.len(), 2);
        assert_eq!(page[0].current.as_ref().unwrap().id, old.id);
        assert_eq!(page[0].items[0].item.id, first.id);
        assert_eq!(
            page[0].items[0].reason.as_deref(),
            Some("possible_conflict")
        );
        assert_eq!(page[0].items[1].item.status, "edited");
        assert_eq!(page[0].items[1].reason.as_deref(), Some("possible_update"));
        assert_eq!(list_pending(&conn, 1).unwrap().len(), 1);
        assert_eq!(list_groups(&conn, 10, 10).unwrap().len(), 2);
        assert_eq!(repository::get_raw(&conn, &old.id).unwrap().access_count, 0);
        let encoded = serde_json::to_value(&page).unwrap();
        assert_eq!(encoded[0]["items"][0]["id"], first.id);
        assert!(encoded[0].get("next_cursor").is_none());
        serde_json::from_value::<Vec<ReviewGroup>>(encoded).unwrap();
    }

    #[test]
    fn pages_of_a_group_continue_after_the_last_proposal_whatever_was_decided() {
        let (conn, old) = setup();
        let mut expected = Vec::new();
        for i in 0..31 {
            expected.push(queue(&conn, &old, "Polling proposal", &format!("p-{i}")).id);
            if i == 0 {
                queue_for_review(
                    &conn,
                    &serde_json::from_value(json!({"content": "unrelated"})).unwrap(),
                )
                .unwrap();
            }
        }
        set_proposal_order(&conn);
        assert!(list_groups(&conn, 2, 0).is_err());
        assert!(list_group_after(&conn, "10", 10).is_err());
        let first = list_groups(&conn, 2, 10).unwrap();
        assert_eq!(first.len(), 2);
        assert!(first[1].next_cursor.is_none());
        let mut seen = Vec::new();
        let mut page = first;
        loop {
            assert_eq!(page[0].current.as_ref().unwrap().id, old.id);
            seen.extend(page[0].items.iter().map(|p| p.item.id.clone()));
            let Some(next) = page[0].next_cursor.clone() else {
                break;
            };
            assert_eq!(page[0].items.len(), 10);
            // Deciding one that was already read must not hide one that was not.
            reject_review(&conn, seen.last().unwrap()).unwrap();
            let group_id = page[0].group_id.clone();
            page = list_group_after(&conn, &next, 10).unwrap();
            assert_eq!(page[0].group_id, group_id);
        }
        assert_eq!(seen, expected);

        let cursor = list_groups(&conn, 1, 27).unwrap()[0].next_cursor.clone().unwrap();
        reject_review(&conn, expected.last().unwrap()).unwrap();
        assert!(list_group_after(&conn, &cursor, 10).unwrap().is_empty());
        conn.execute("UPDATE review_queue SET status = 'rejected'", []).unwrap();
        assert!(matches!(
            list_group_after(&conn, &cursor, 10),
            Err(ClioError::Conflict(_))
        ));
    }

    #[test]
    fn one_reply_never_holds_more_than_the_largest_page() {
        let (conn, old) = setup();
        for i in 0..=MAX_PROPOSAL_LIMIT {
            queue(&conn, &old, "Polling proposal", &format!("p-{i}"));
        }
        let groups = list_groups(&conn, 1, u32::MAX).unwrap();
        assert_eq!(groups[0].items.len(), MAX_PROPOSAL_LIMIT as usize);
        assert!(groups[0].next_cursor.is_some());
    }

    #[test]
    fn all_groups_share_the_budget_and_can_continue_by_index() {
        let (conn, target) = setup();
        for group in 0..20 {
            let mut old = target.clone();
            old.id = format!("old-{group}");
            for n in 0..6 {
                queue(&conn, &old, "Proposal", &format!("p-{group}-{n}"));
            }
        }
        set_proposal_order(&conn);
        let page = list_groups(&conn, 20, 100).unwrap();
        assert_eq!(page.len(), 20);
        let mut seen = std::collections::HashSet::new();
        for group in page {
            assert_eq!(group.items.len(), 5);
            let next = list_group_after(&conn, group.next_cursor.as_deref().unwrap(), 10).unwrap();
            assert_eq!(next[0].group_id, group.group_id);
            assert_eq!(next[0].items.len(), 1);
            for row in group.items.iter().chain(&next[0].items) {
                assert!(seen.insert(row.item.id.clone()));
            }
        }
        assert_eq!(seen.len(), 120);
        let plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {SEEK_EVIDENCE}"))
            .unwrap()
            .query_map(
                params!["project:example", "fact", "old-0", "stamp", 11],
                |r| r.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join(" ");
        assert!(plan.contains("idx_review_evidence_seek"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }

    #[test]
    fn continuing_a_group_merges_all_older_targets_in_creation_order() {
        let (conn, old) = setup();
        let first = queue(&conn, &old, "Replace this", "replace");
        let page = list_groups(&conn, 1, 1).unwrap();
        let replacement = resolve_duplicate(
            &conn,
            &first.id,
            "supersede",
            page[0].items[0].revision.as_deref().unwrap(),
            &Settings::default(),
        )
        .unwrap();
        for i in 0..9 {
            let target = if i < 5 { &old } else { &replacement };
            queue(&conn, target, &format!("Suggestion {i}"), &format!("p-{i}"));
        }
        set_proposal_order(&conn);
        let page = list_groups(&conn, 1, 1).unwrap();
        let cursor = page[0].next_cursor.as_deref().unwrap();
        let next = list_group_after(&conn, cursor, 3).unwrap();
        let content: Vec<_> = next[0]
            .items
            .iter()
            .map(|row| row.item.content.as_str())
            .collect();
        assert_eq!(content, ["Suggestion 1", "Suggestion 2", "Suggestion 3"]);
        assert!(next[0].next_cursor.is_some());
    }

    #[test]
    fn focused_comparison_follows_an_edit_outside_the_first_groups() {
        let (conn, old) = setup();
        queue(&conn, &old, "First", "one");
        let item = queue(&conn, &old, "Later", "two");
        set_proposal_order(&conn);
        let first = list_groups(&conn, 1, 1).unwrap();
        let cursor = first[0].next_cursor.as_deref().unwrap();
        let focused = group_for_review(&conn, &item.id).unwrap();
        assert_eq!(focused[0].items.len(), 1);
        assert_eq!(focused[0].group_id, first[0].group_id);
        assert!(focused[0].next_cursor.is_none());
        assert_eq!(
            focused[0].items[0].revision,
            list_group_after(&conn, cursor, 1).unwrap()[0].items[0].revision
        );
        edit_review(
            &conn,
            &item.id,
            &serde_json::from_value(json!({"kind":"decision"})).unwrap(),
        )
        .unwrap();
        let moved = group_for_review(&conn, &item.id).unwrap();
        assert_ne!(moved[0].group_id, first[0].group_id);
        assert_eq!(moved[0].items[0].item.id, item.id);
        assert!(moved[0].current.is_none());
        reject_review(&conn, &item.id).unwrap();
        assert!(group_for_review(&conn, &item.id).unwrap().is_empty());
    }

    #[test]
    fn caller_metadata_cannot_forge_a_duplicate_receipt() {
        let (conn, old) = setup();
        let receipt = json!({"decision":"same", "revision":"invented", "memory_id":old.id});
        let metadata = json!({"resolution":receipt, "other":"retained"});
        let item = queue_for_review(
            &conn,
            &serde_json::from_value(json!({
                "content":"New fact", "metadata":metadata
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(item.metadata.get("resolution").is_none());
        // Simulate a proposal from before the key was reserved.
        conn.execute(
            "UPDATE review_queue SET metadata_json = ?1 WHERE id = ?2",
            params![metadata.to_string(), item.id],
        )
        .unwrap();
        let memory = approve_review(&conn, &item.id, &Settings::default()).unwrap();
        assert_eq!(memory.metadata, json!({"other":"retained"}));
        assert_eq!(
            get_review(&conn, &item.id).unwrap().metadata,
            memory.metadata
        );
        assert!(
            resolve_duplicate(&conn, &item.id, "same", "invented", &Settings::default()).is_err()
        );
    }

    #[test]
    fn creation_order_survives_timestamps_of_different_precision() {
        let (conn, _) = setup();
        let stamps = ["00", "00.1", "00.101", "00.11", "01"];
        let mut expected = Vec::new();
        for stamp in stamps {
            let item = queue_for_review(
                &conn,
                &serde_json::from_value(json!({"content": stamp})).unwrap(),
            )
            .unwrap();
            conn.execute(
                "UPDATE review_queue SET created_at = ?1 WHERE id = ?2",
                params![format!("2026-01-01T00:00:{stamp}Z"), item.id],
            )
            .unwrap();
            expected.push(stamp);
        }
        let groups = list_groups(&conn, 10, 10).unwrap();
        let order: Vec<_> = groups.iter().map(|g| g.items[0].item.content.as_str()).collect();
        assert_eq!(order, expected);
        let listed = list_pending(&conn, 10).unwrap();
        assert!(listed.iter().map(|i| i.content.as_str()).eq(expected));
    }

    #[test]
    fn approval_checks_the_final_evidence_namespace_against_the_open_target() {
        use crate::attention::{AttentionInput, create_attention};
        let (conn, target) = setup();
        let attention = create_attention(
            &conn,
            &AttentionInput {
                memory_id: target.id.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        for (namespace, valid) in [("project:other", false), ("example", true)] {
            let input = serde_json::from_value(json!({
                "content": format!("Work completed in {namespace}"),
                "suggested_namespace": target.namespace,
                "metadata": {"resolves": attention.id}
            }))
            .unwrap();
            let item = queue_for_review(&conn, &input).unwrap();
            edit_review(
                &conn,
                &item.id,
                &serde_json::from_value(json!({"namespace": namespace})).unwrap(),
            )
            .unwrap();
            let approved = approve_review(&conn, &item.id, &Settings::default()).unwrap();
            assert_eq!(
                approved.namespace,
                crate::context::canonical_namespace(namespace)
            );
            let key = format!("resolution-candidate:{}:{}", target.id, approved.id);
            assert_eq!(crate::events::event_exists(&conn, &key).unwrap(), valid);
        }
    }

    #[test]
    fn same_records_one_sighting_and_retains_its_revision() {
        let (conn, old) = setup();
        let entry = queue(&conn, &old, "Polling runs every 5 minutes.", "a");
        let page = list_groups(&conn, 1, 10).unwrap();
        let revision = page[0].items[0].revision.as_deref().unwrap();
        let resolve =
            || resolve_duplicate(&conn, &entry.id, "same", revision, &Settings::default());
        assert_eq!(resolve().unwrap().id, old.id);
        // Exactly the same decision again is a lost reply, not a conflict.
        assert_eq!(resolve().unwrap().id, old.id);
        for (decision, revision) in [("supersede", revision), ("same", "other")] {
            assert!(matches!(
                resolve_duplicate(&conn, &entry.id, decision, revision, &Settings::default()),
                Err(ClioError::Conflict(_) | ClioError::Validation(_))
            ));
        }
        assert_eq!(
            crate::occurrences::count_occurrences(&conn, &old.id).unwrap(),
            1
        );
        let approved = get_review(&conn, &entry.id).unwrap();
        assert_eq!(approved.status, "approved");
        assert_eq!(approved.metadata["confirmed_same_as"], old.id);
        assert_eq!(approved.metadata["canonical_updated_at"], old.updated_at);
        assert_eq!(
            repository::get_raw(&conn, &old.id).unwrap().content,
            old.content
        );
    }

    #[test]
    fn replacement_retargets_remaining_proposals_and_rejects_stale_decisions() {
        let (conn, old) = setup();
        let first = queue(&conn, &old, "Poll every 10 minutes.", "a");
        let second = queue(&conn, &old, "Poll every 15 minutes.", "b");
        let page = list_groups(&conn, 1, 10).unwrap();
        let resolve = |item: &ReviewItem, index: usize| {
            resolve_duplicate(
                &conn,
                &item.id,
                "supersede",
                page[0].items[index].revision.as_deref().unwrap(),
                &Settings::default(),
            )
        };
        let replacement = resolve(&first, 0).unwrap();
        assert_eq!(resolve(&first, 0).unwrap().id, replacement.id);
        assert_eq!(replacement.content, first.content);
        assert_eq!(
            repository::get_raw(&conn, &old.id).unwrap().content,
            old.content
        );
        assert!(matches!(resolve(&second, 1), Err(ClioError::Conflict(_))));
        let third = queue(&conn, &replacement, "Poll every 20 minutes.", "c");
        let remaining = list_groups(&conn, 1, 10).unwrap();
        assert_eq!(remaining[0].current.as_ref().unwrap().id, replacement.id);
        assert_eq!(remaining[0].items.len(), 2);
        assert_eq!(remaining[0].items[0].item.id, second.id);
        assert_eq!(remaining[0].items[0].item.status, "pending");
        assert_eq!(remaining[0].items[1].item.id, third.id);
        let updated = resolve_duplicate(
            &conn,
            &third.id,
            "supersede",
            remaining[0].items[1].revision.as_deref().unwrap(),
            &Settings::default(),
        )
        .unwrap();
        queue(&conn, &updated, "Poll every 25 minutes.", "d");
        let page = list_groups(&conn, 1, 10).unwrap();
        assert_eq!(page[0].current.as_ref().unwrap().id, updated.id);
        assert_eq!(page[0].items.len(), 2);
        assert_eq!(page[0].items[0].item.id, second.id);
        repository::archive(&conn, &updated.id).unwrap();
        let first = list_groups(&conn, 1, 1).unwrap();
        let next = list_group_after(&conn, first[0].next_cursor.as_ref().unwrap(), 1).unwrap();
        assert!(first[0].current.is_none() && next[0].current.is_none());
        assert!(first[0].group_id.is_some());
        assert_eq!(first[0].group_id, next[0].group_id);
    }

    #[test]
    fn old_follow_up_and_revival_targets_cannot_bypass_a_replacement() {
        let (conn, old) = setup();
        let entry = queue(&conn, &old, "Poll every 12 minutes.", "a");
        let groups = list_groups(&conn, 1, 10).unwrap();
        resolve_duplicate(
            &conn,
            &entry.id,
            "supersede",
            groups[0].items[0].revision.as_deref().unwrap(),
            &Settings::default(),
        )
        .unwrap();
        for key in ["canonical_memory_id", "revive_memory_id"] {
            if key == "revive_memory_id" {
                repository::archive(&conn, &old.id).unwrap();
            }
            let input = serde_json::from_value(json!({
                "content": old.content, "suggested_namespace": old.namespace,
                "metadata": {(key): old.id, "attention": {}}
            }))
            .unwrap();
            let item = queue_for_review(&conn, &input).unwrap();
            assert!(matches!(
                approve_review(&conn, &item.id, &Settings::default()),
                Err(ClioError::Conflict(_))
            ));
            assert_eq!(get_review(&conn, &item.id).unwrap().status, "pending");
        }
        assert!(
            repository::get_raw(&conn, &old.id)
                .unwrap()
                .archived_at
                .is_some()
        );
    }

    #[test]
    fn conflicting_provenance_edited_namespace_and_archive_cannot_overwrite_a_memory() {
        let (conn, old) = setup();
        let entry = queue(&conn, &old, "Poll every 10 minutes.", "original");
        let page = list_groups(&conn, 1, 10).unwrap();
        let revision = page[0].items[0].revision.as_deref().unwrap();
        let replace = || {
            resolve_duplicate(
                &conn,
                &entry.id,
                "supersede",
                revision,
                &Settings::default(),
            )
        };
        assert!(replace().is_err());
        assert_eq!(get_review(&conn, &entry.id).unwrap().status, "pending");
        assert_eq!(
            repository::get_raw(&conn, &old.id).unwrap().content,
            old.content
        );
        edit_review(
            &conn,
            &entry.id,
            &serde_json::from_value(json!({"namespace": "project:other"})).unwrap(),
        )
        .unwrap();
        assert!(list_groups(&conn, 1, 10).unwrap()[0].current.is_none());
        assert!(matches!(replace(), Err(ClioError::Conflict(_))));
        repository::archive(&conn, &old.id).unwrap();
        queue(&conn, &old, "Should not reveal archived content.", "c");
        assert!(
            list_groups(&conn, 5, 10)
                .unwrap()
                .iter()
                .all(|g| g.current.is_none())
        );
    }
}
