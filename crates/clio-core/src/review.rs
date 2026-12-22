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
    /// Snapshot of the proposal alone, including captures without a match.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proposal_revision: String,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing_target: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed_target: bool,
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
            crate::context::canonical_namespace(&input.suggested_namespace),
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

/// Resolve each replacement edge at most once per listing. A cycle or
/// ambiguity leaves every affected proposal with its own original target.
#[derive(Default)]
struct Terminals(std::collections::HashMap<String, Option<String>>);

impl Terminals {
    fn resolve(&mut self, conn: &Connection, original: &str) -> Result<String> {
        let mut path = Vec::new();
        let mut cursor = original.to_owned();
        let mut next = conn.prepare_cached(
            "SELECT from_memory_id FROM memory_links WHERE to_memory_id=?1
             AND relationship='supersedes' LIMIT 2",
        )?;
        let result = loop {
            if let Some(known) = self.0.get(&cursor) {
                break known.clone();
            }
            // A second visit before completion detects a cycle.
            self.0.insert(cursor.clone(), None);
            path.push(cursor.clone());
            let mut rows = next.query([&cursor])?;
            let Some(row) = rows.next()? else {
                break Some(cursor);
            };
            let successor = row.get(0)?;
            if rows.next()?.is_some() {
                break None;
            }
            cursor = successor;
        };
        for id in path {
            self.0.insert(id, result.clone());
        }
        Ok(result.unwrap_or_else(|| original.to_owned()))
    }
}

const REVIEW_COLUMNS: &str = "id, content, suggested_namespace, suggested_kind, suggested_title,
    suggested_summary, suggested_tags, suggested_importance, suggested_confidence,
    source_route, source_ref, metadata_json, status, created_at, reviewed_at";

/// Compare the oldest groups of unresolved captures with their current
/// memories, returning the first proposals of each.
pub fn list_groups(conn: &Connection, limit: u32, proposal_limit: u32) -> Result<Vec<ReviewGroup>> {
    first_page(
        conn,
        limit.min(MAX_PROPOSAL_LIMIT) as usize,
        page_size(proposal_limit)?,
        None,
    )
}

fn first_page(
    conn: &Connection,
    limit: usize,
    size: usize,
    focus: Option<&str>,
) -> Result<Vec<ReviewGroup>> {
    crate::db::read_snapshot(conn, || {
        let (index, focus_filter) = if focus.is_some() {
            ("", " AND id=?1")
        } else {
            (" INDEXED BY idx_review_pending_order", "")
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT id, suggested_namespace, suggested_kind,
                CASE WHEN json_type(metadata_json, '$.possible_duplicate_of')='text'
                THEN json_extract(metadata_json, '$.possible_duplicate_of') END
             FROM review_queue{index} WHERE status IN ('pending','edited'){focus_filter}
             ORDER BY rtrim(created_at, 'Z') || ' ' || id"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(focus))?;
        let mut terminals = Terminals::default();
        let mut seen = std::collections::HashSet::new();
        let mut groups = Vec::new();
        while groups.len() < limit {
            let Some(row) = rows.next()? else { break };
            let id: String = row.get(0)?;
            let target = row.get::<_, Option<String>>(3)?;
            let key = if let Some(target) = &target {
                let namespace = crate::context::canonical_namespace(&row.get::<_, String>(1)?);
                let kind: String = row.get(2)?;
                serde_json::to_string(&(namespace, kind, terminals.resolve(conn, target)?))?
            } else {
                id.clone()
            };
            if seen.insert(key.clone()) {
                groups.push((key, id, target.is_some()));
            }
        }
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        // Only seek evidence for selected groups. A focused refresh returns
        // the requested proposal itself, even if it isn't first in its group.
        let size = size.min(MAX_PROPOSAL_LIMIT as usize / groups.len());
        let mut wanted = Vec::new();
        for (key, id, matched) in &groups {
            if *matched && focus.is_none() {
                let (ns, kind, target): (String, String, String) = serde_json::from_str(key)?;
                let ids = evidence_ids(conn, &ns, &kind, &target, "", size)?;
                wanted.extend(ids.into_iter().map(|id| (id, key)));
            } else {
                wanted.push((id.clone(), key));
            }
        }
        let mut hydrate = conn.prepare(&format!(
            "WITH wanted(ordinal,proposal,group_key) AS (
               SELECT key, json_extract(value,'$[0]'), json_extract(value,'$[1]') FROM json_each(?1)
             )
             SELECT {REVIEW_COLUMNS}, group_key, rtrim(created_at,'Z') || ' ' || id, ?2
             FROM wanted JOIN review_queue ON id=proposal ORDER BY ordinal"
        ))?;
        read_groups(
            conn,
            hydrate.query(params![serde_json::to_string(&wanted)?, size])?,
        )
    })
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
        let canonical = crate::context::canonical_namespace(&namespace);
        let key = serde_json::to_string(&(&canonical, &kind, &target))?;
        let ids = serde_json::to_string(&evidence_ids(
            conn, &canonical, &kind, &target, &position, size,
        )?)?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {REVIEW_COLUMNS}, ?1 AS group_id, rtrim(created_at, 'Z') || ' ' || id AS position, ?3
             FROM review_queue WHERE id IN (SELECT value FROM json_each(?2)) ORDER BY position"
        ))?;
        read_groups(conn, stmt.query(params![key, ids, size])?)
    })
}

fn evidence_ids(
    conn: &Connection,
    canonical: &str,
    kind: &str,
    target: &str,
    position: &str,
    size: usize,
) -> Result<Vec<String>> {
    let changed = || ClioError::Conflict("this group has changed. Refresh the inbox".into());
    // An ambiguous chain keeps its original key, just as on the first page.
    let originals = match crate::knowledge::current_replacement(conn, target) {
        Ok(Some(_)) => return Err(changed()),
        Err(ClioError::Conflict(_)) => vec![target.to_owned()],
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
    let mut legacy = conn.prepare_cached(
        "SELECT DISTINCT suggested_namespace FROM review_queue
             WHERE status IN ('pending','edited') AND json_valid(metadata_json)
               AND json_type(metadata_json, '$.possible_duplicate_of') = 'text'
               AND instr(suggested_namespace, ':')=0
               AND json_extract(metadata_json, '$.possible_duplicate_of')=?1
               AND suggested_kind=?2 AND suggested_namespace != ?3",
    )?;
    let mut seek = conn.prepare_cached(SEEK_EVIDENCE)?;
    let mut found = false;
    let mut page = std::collections::BTreeMap::new();
    for original in &originals {
        let mut aliases = vec![canonical.to_owned()];
        for spelling in legacy.query_map(params![original, kind, canonical], |r| {
            r.get::<_, String>(0)
        })? {
            let spelling = spelling?;
            if crate::context::canonical_namespace(&spelling) == canonical {
                aliases.push(spelling);
            }
        }
        for alias in &aliases {
            if !found && !position.is_empty() {
                found = seek.exists(params![alias, kind, original, "", 1])?;
            }
            let mut rows = seek.query(params![alias, kind, original, position, size + 1])?;
            while let Some(row) = rows.next()? {
                page.insert(row.get::<_, String>(0)?, row.get::<_, String>(1)?);
                if page.len() > size + 1 {
                    page.pop_last();
                }
            }
        }
    }
    if page.is_empty() && !found {
        return Err(changed());
    }
    Ok(page.into_values().collect())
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
    first_page(conn, 1, 1, Some(id))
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
        let twin = twin_status(conn, &item)?;
        let revision = displayed_revision(&item, &twin, group.current.as_ref())?;
        let reason = match twin {
            TwinStatus::Changed(_) => Some("possible_conflict".into()),
            TwinStatus::Missing => None,
            _ => group.current.as_ref().map(|target| {
                crate::capture::review_reason(&target.content, &item.content).to_string()
            }),
        };
        group.items.push(ReviewProposal {
            missing_target: matches!(twin, TwinStatus::Missing),
            changed_target: matches!(twin, TwinStatus::Changed(_)),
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
            "SELECT id, title, content, updated_at, summary, namespace FROM memories
         WHERE id = ?1 AND kind = ?2 AND archived_at IS NULL
           AND (valid_from IS NULL OR julianday(valid_from) <= julianday('now'))
           AND (valid_until IS NULL OR julianday(valid_until) > julianday('now'))",
            params![current, item.suggested_kind],
            |r| {
                if crate::context::canonical_namespace(&r.get::<_, String>(5)?)
                    != item.suggested_namespace
                {
                    return Ok(None);
                }
                Ok(Some(ReviewTarget {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    content: r.get(2)?,
                    updated_at: r.get(3)?,
                    summary: r.get(4)?,
                }))
            },
        )
        .optional()?
        .flatten())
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
    approve(conn, id, settings, None, None)
}

/// Approve only the proposal displayed to the reviewer.
pub fn approve_review_checked(
    conn: &Connection,
    id: &str,
    settings: &crate::settings::Settings,
    expected_revision: &str,
) -> Result<Memory> {
    approve(conn, id, settings, None, Some(expected_revision))
}

/// Explicitly accept one sighting, replace one fact or recover a deleted match.
pub fn resolve_duplicate(
    conn: &Connection,
    id: &str,
    decision: &str,
    revision: &str,
    settings: &crate::settings::Settings,
) -> Result<Memory> {
    if !matches!(decision, "same" | "supersede" | "separate") {
        return Err(ClioError::Validation(
            "expected same, supersede or separate".into(),
        ));
    }
    approve(conn, id, settings, Some((decision, revision)), None)
}

fn approve(
    conn: &Connection,
    id: &str,
    settings: &crate::settings::Settings,
    resolution: Option<(&str, &str)>,
    expected_revision: Option<&str>,
) -> Result<Memory> {
    let owns_transaction = conn.is_autocommit();
    conn.execute_batch(if owns_transaction {
        "BEGIN IMMEDIATE"
    } else {
        "SAVEPOINT approve_review"
    })?;
    let mut replayed = false;
    // The result flag says whether the approval stored text that needs an embedding.
    let result = (|| -> Result<(Memory, bool)> {
        let mut item = get_review(conn, id)?;
        if expected_revision.is_some_and(|expected| expected != item.proposal_revision) {
            return Err(ClioError::Conflict(
                "The capture changed. Refresh before approving it.".into(),
            ));
        }
        // The reply to a committed decision can be lost. Repeating exactly
        // that decision returns its result instead of reporting a conflict.
        if let Some((decision, revision)) = resolution.filter(|_| item.status == "approved") {
            let receipt = conn
                .query_row(
                    "SELECT json_extract(decision_receipt, '$.memory_id') FROM review_queue
                 WHERE id=?1 AND json_extract(decision_receipt, '$.decision')=?2
                   AND json_extract(decision_receipt, '$.revision')=?3",
                    params![id, decision, revision],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(memory_id) = receipt {
                replayed = true;
                return Ok((crate::repository::get_raw(conn, &memory_id)?, false));
            }
        }
        let separate = matches!(resolution, Some(("separate", _)));
        let comparison = if let Some(("separate", revision)) = resolution {
            let twin = twin_status(conn, &item)?;
            let expected = match twin {
                TwinStatus::Missing => Some(item.proposal_revision.clone()),
                TwinStatus::Changed(_) => displayed_revision(&item, &twin, None)?,
                TwinStatus::Other
                    if item.metadata.get("canonical_memory_id").is_none()
                        && item.metadata.get("revive_memory_id").is_none()
                        && item.metadata["possible_duplicate_of"].is_string() =>
                {
                    displayed_revision(&item, &twin, comparison_target(conn, &item)?.as_ref())?
                        .or_else(|| Some(item.proposal_revision.clone()))
                }
                _ => None,
            };
            if expected.as_deref() != Some(revision) {
                return Err(ClioError::Conflict(
                    "The capture or its match changed. Refresh before keeping it separately."
                        .into(),
                ));
            }
            None
        } else if let Some((_, revision)) = resolution {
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
        if separate {
            // Independent storage must never revive or modify the earlier match.
            if let Some(fields) = item.metadata.as_object_mut() {
                fields.remove("revive_memory_id");
                fields.remove("canonical_memory_id");
                fields.insert("review_id".into(), id.into());
            }
        }
        // Preserve occupied provenance on the proposal alone. Replacement
        // decisions must still fail rather than claim an occupied source.
        if separate || (resolution.is_none() && item.metadata["possible_duplicate_of"].is_string())
        {
            if let (Some(source), Some(reference)) = (&item.source_route, &item.source_ref) {
                if crate::repository::find_by_source_ref(conn, source, reference)?.is_some() {
                    item.source_ref = None;
                }
            }
        }
        let upsert = !separate && item.source_route.is_some() && item.source_ref.is_some();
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
            // Historical copies must neither block nor be revived by a correction.
            let duplicate: bool = conn.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM memories m
                    WHERE namespace = ?1 AND length(content) = length(?2) AND content = ?2
                    AND archived_at IS NULL
                    AND (valid_from IS NULL OR julianday(valid_from) <= julianday('now'))
                    AND (valid_until IS NULL OR julianday(valid_until) > julianday('now')) {})",
                    crate::knowledge::CURRENT_SQL
                ),
                params![item.suggested_namespace, item.content],
                |row| row.get(0),
            )?;
            if duplicate {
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
            validate_review_twin(conn, &item)?;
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
            validate_review_twin(conn, &item)?;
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

        if !upsert && !separate && comparison.is_none() {
            if let Some(existing_id) = crate::capture::observation::duplicate(
                conn,
                &item.suggested_namespace,
                &item.content,
                crate::capture::Observation::read(&item.metadata, &item.content).as_ref(),
                crate::capture::observation::State::Current,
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
        if replayed {
            return Ok((memory, false));
        }
        let item = get_review(conn, id)?;
        if let Some((decision, revision)) = resolution {
            conn.execute(
                "UPDATE review_queue SET decision_receipt =
                   json_object('decision', ?1, 'revision', ?2, 'memory_id', ?3) WHERE id = ?4",
                params![decision, revision, memory.id, id],
            )?;
        }
        for target in crate::capture::resolution_targets(&item.metadata) {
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

enum TwinStatus {
    Other,
    Matched,
    Missing,
    Changed(String),
}

fn twin_status(conn: &Connection, item: &ReviewItem) -> Result<TwinStatus> {
    let (id, archived) = match (
        item.metadata.get("revive_memory_id"),
        item.metadata.get("canonical_memory_id"),
    ) {
        (Some(value), None) => (value.as_str(), true),
        (None, Some(value)) => (value.as_str(), false),
        _ => return Ok(TwinStatus::Other),
    };
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return Ok(TwinStatus::Other);
    };
    let current = match crate::repository::get_raw(conn, id) {
        Ok(current) => current,
        Err(ClioError::NotFound(_)) => return Ok(TwinStatus::Missing),
        Err(error) => return Err(error),
    };
    let replaced: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_links WHERE to_memory_id=?1 AND relationship='supersedes')",
        [id], |row| row.get(0)
    )?;
    if current.content != item.content
        || crate::context::canonical_namespace(&current.namespace) != item.suggested_namespace
        || current.archived_at.is_some() != archived
        || replaced
    {
        // Never expose archived or cross-project text in a comparison.
        let snapshot = serde_json::to_vec(&(
            &item.proposal_revision,
            current.updated_at,
            current.content,
            current.namespace,
            current.archived_at,
            replaced,
        ))?;
        return Ok(TwinStatus::Changed(format!(
            "{:x}",
            Sha256::digest(snapshot)
        )));
    }
    Ok(TwinStatus::Matched)
}

fn validate_review_twin(conn: &Connection, item: &ReviewItem) -> Result<()> {
    if !matches!(twin_status(conn, item)?, TwinStatus::Matched) {
        return Err(ClioError::Conflict(
            "The original match changed. Review the capture before keeping it separately.".into(),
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

fn displayed_revision(
    item: &ReviewItem,
    twin: &TwinStatus,
    current: Option<&ReviewTarget>,
) -> Result<Option<String>> {
    match twin {
        TwinStatus::Changed(snapshot) => Ok(Some(snapshot.clone())),
        TwinStatus::Missing => Ok(None),
        _ => current
            .map(|target| comparison_revision(target, item))
            .transpose(),
    }
}

/// Reject only the proposal and comparison the reviewer saw.
pub fn reject_review_checked(conn: &Connection, id: &str, revision: &str) -> Result<ReviewItem> {
    crate::db::with_savepoint(conn, "reject_review", || {
        let item = get_review(conn, id)?;
        let twin = twin_status(conn, &item)?;
        let target = comparison_target(conn, &item)?;
        let expected = displayed_revision(&item, &twin, target.as_ref())?;
        if expected.as_deref().unwrap_or(&item.proposal_revision) != revision {
            return Err(ClioError::Conflict(
                "The capture or its match changed. Refresh before rejecting it.".into(),
            ));
        }
        reject_review(conn, id)
    })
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
    edit_review_at(conn, id, edits, None)
}

/// A concurrent commit after the comparison invalidates the SQLite write
/// snapshot, so it cannot slip between the revision check and UPDATE.
pub fn edit_review_at(
    conn: &Connection,
    id: &str,
    edits: &ReviewEdits,
    expected_revision: Option<&str>,
) -> Result<ReviewItem> {
    crate::db::with_savepoint(conn, "edit_review", || {
        let current = get_review(conn, id)?;
        if expected_revision.is_some_and(|expected| expected != current.proposal_revision) {
            return Err(ClioError::Conflict(
                "The capture changed. Refresh to compare your draft with the latest suggestions."
                    .into(),
            ));
        }
        edit_current(conn, &current, edits)
    })
}

fn edit_current(conn: &Connection, item: &ReviewItem, edits: &ReviewEdits) -> Result<ReviewItem> {
    let id = item.id.as_str();
    // Approving a revival proposal un-archives the stored memory as it is;
    // edits made here would be accepted and then thrown away.
    if let Some(archived) = item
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
        param_values.push(Box::new(crate::context::canonical_namespace(ns)));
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

    let mut item = ReviewItem {
        id: raw.id,
        proposal_revision: String::new(),
        content: raw.content,
        suggested_namespace: crate::context::canonical_namespace(&raw.suggested_namespace),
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
    };
    item.proposal_revision = format!("{:x}", Sha256::digest(serde_json::to_vec(&item)?));
    Ok(item)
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
    fn legacy_namespaces_share_the_same_target_and_cursor() {
        let (db, old) = setup();
        db.execute("UPDATE memories SET namespace='Example'", [])
            .unwrap();
        for (i, ns) in ["Example", "project:example", "example"].iter().enumerate() {
            let item = queue(&db, &old, &format!("Evidence {i}"), &format!("m{i}"));
            db.execute(
                "UPDATE review_queue SET suggested_namespace=?1 WHERE id=?2",
                params![ns, item.id],
            )
            .unwrap();
        }
        set_proposal_order(&db);
        let page = list_groups(&db, 10, 1).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].current.as_ref().unwrap().id, old.id);
        let next = list_group_after(&db, page[0].next_cursor.as_deref().unwrap(), 2).unwrap();
        assert_eq!(next[0].items.len(), 2);
        assert_eq!(next[0].group_id, page[0].group_id);
        assert!(next[0].items.iter().all(|p| p.revision.is_some()));
        let focused = group_for_review(&db, &next[0].items[1].item.id).unwrap();
        assert_eq!(focused[0].group_id, page[0].group_id);
    }

    #[test]
    fn only_active_targets_can_be_decided_and_legacy_targets_can_be_replaced() {
        let (db, old) = setup();
        db.execute("UPDATE memories SET namespace='Example'", [])
            .unwrap();
        let proposal = queue(&db, &old, "New fact", "new");
        let groups = list_groups(&db, 1, 1).unwrap();
        let revision = groups[0].items[0].revision.as_deref().unwrap();
        let decide =
            |action| resolve_duplicate(&db, &proposal.id, action, revision, &Settings::default());
        db.execute("UPDATE memories SET valid_from='2999-12-31'", [])
            .unwrap();
        assert!(list_groups(&db, 1, 1).unwrap()[0].current.is_none());
        assert!(matches!(decide("same"), Err(ClioError::Conflict(_))));
        db.execute("UPDATE memories SET valid_from=NULL", [])
            .unwrap();
        assert_eq!(decide("supersede").unwrap().namespace, old.namespace);
    }

    #[test]
    fn unrelated_later_targets_are_not_loaded_for_a_small_group_page() {
        let (conn, old) = setup();
        queue(&conn, &old, "First", "first");
        let mut other = old.clone();
        other.id = new_id();
        let later = queue(&conn, &other, "Later", "later");
        queue(&conn, &old, "More evidence", "next");
        set_proposal_order(&conn);
        // If discovery reaches this unrelated row its namespace fails decoding.
        conn.execute(
            "UPDATE review_queue SET suggested_namespace=zeroblob(8) WHERE id=?1",
            [later.id],
        )
        .unwrap();
        let page = list_groups(&conn, 1, 1).unwrap();
        assert_eq!(page[0].items[0].item.content, "First");
        let more = list_group_after(&conn, page[0].next_cursor.as_ref().unwrap(), 1).unwrap();
        assert_eq!(more[0].items[0].item.content, "More evidence");
    }

    #[test]
    fn replacement_paths_share_a_terminal_and_cycles_keep_original_keys() {
        let (db, _) = setup();
        for i in 0..200 {
            db.execute(
                "INSERT INTO memories(id,content,created_at,updated_at)
                        VALUES (?1,'variation','2026-01-01','2026-01-01')",
                [i.to_string()],
            )
            .unwrap();
            if i > 0 {
                db.execute(
                    "INSERT INTO memory_links VALUES (?1,?2,'supersedes','{}','2026-01-01')",
                    params![i.to_string(), (i - 1).to_string()],
                )
                .unwrap();
            }
        }
        let mut paths = Terminals::default();
        assert_eq!(paths.resolve(&db, "0").unwrap(), "199");
        assert_eq!(paths.0.len(), 200);
        for i in 1..200 {
            assert_eq!(paths.resolve(&db, &i.to_string()).unwrap(), "199");
        }
        db.execute(
            "INSERT INTO memory_links VALUES ('1','199','supersedes','{}','2026-01-01')",
            [],
        )
        .unwrap();
        let mut cycle = Terminals::default();
        assert_eq!(cycle.resolve(&db, "0").unwrap(), "0");
        assert_eq!(cycle.resolve(&db, "1").unwrap(), "1");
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

        let cursor = list_groups(&conn, 1, 27).unwrap()[0]
            .next_cursor
            .clone()
            .unwrap();
        reject_review(&conn, expected.last().unwrap()).unwrap();
        assert!(list_group_after(&conn, &cursor, 10).unwrap().is_empty());
        conn.execute("UPDATE review_queue SET status = 'rejected'", [])
            .unwrap();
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
    fn already_approved_legacy_metadata_is_never_a_receipt() {
        let (conn, old) = setup();
        let item = queue(&conn, &old, "New fact", "new");
        let metadata =
            json!({"resolution":{"decision":"same","revision":"invented","memory_id":old.id}});
        conn.execute(
            "UPDATE review_queue SET status='approved',metadata_json=?1 WHERE id=?2",
            params![metadata.to_string(), item.id],
        )
        .unwrap();
        assert!(
            resolve_duplicate(&conn, &item.id, "same", "invented", &Settings::default()).is_err()
        );
    }

    #[test]
    fn replay_never_reconsiders_cross_project_evidence_after_a_move() {
        let (conn, old) = setup();
        let follow = crate::attention::create_attention(
            &conn,
            &crate::attention::AttentionInput {
                memory_id: old.id.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let item = queue_for_review(
            &conn,
            &serde_json::from_value(json!({
                "content":"Captured elsewhere", "suggested_namespace":"other",
                "metadata":{"canonical_memory_id":new_id(),"resolves":follow.id}
            }))
            .unwrap(),
        )
        .unwrap();
        let decide = || {
            resolve_duplicate(
                &conn,
                &item.id,
                "separate",
                &item.proposal_revision,
                &Settings::default(),
            )
            .unwrap()
        };
        let record = decide();
        let key = format!("resolution-candidate:{}:{}", old.id, record.id);
        assert!(!crate::events::event_exists(&conn, &key).unwrap());
        conn.execute(
            "UPDATE memories SET namespace=?1 WHERE id=?2",
            params![old.namespace, record.id],
        )
        .unwrap();
        assert_eq!(decide().id, record.id);
        assert!(!crate::events::event_exists(&conn, &key).unwrap());
    }

    #[test]
    fn changed_twins_and_visible_matches_need_the_latest_revision_to_keep_separately() {
        for key in [
            "canonical_memory_id",
            "revive_memory_id",
            "possible_duplicate_of",
        ] {
            let (conn, old) = setup();
            let item = queue_for_review(&conn, &serde_json::from_value(json!({
                "content":"Original wording", "suggested_namespace":old.namespace, "suggested_kind":old.kind,
                "source_route":"agent", "source_ref":"original", "metadata":{"possible_duplicate_of":old.id, (key):old.id}
            })).unwrap()).unwrap();
            let separate = |revision: &str| {
                resolve_duplicate(&conn, &item.id, "separate", revision, &Settings::default())
            };
            let read = || {
                group_for_review(&conn, &item.id)
                    .unwrap()
                    .remove(0)
                    .items
                    .remove(0)
            };
            let initial = read();
            assert_eq!(initial.changed_target, key != "possible_duplicate_of");
            assert!(separate(&item.proposal_revision).is_err());
            conn.execute("UPDATE memories SET content='Corrected again'", [])
                .unwrap();
            assert!(separate(initial.revision.as_ref().unwrap()).is_err());
            let updated = read();
            // Capture can update pending reminders, including on revival rows.
            conn.execute("UPDATE review_queue SET metadata_json=json_set(metadata_json,'$.attention',json_object('explicitness','explicit')) WHERE id=?1", [&item.id]).unwrap();
            assert!(separate(updated.revision.as_ref().unwrap()).is_err());
            let kept = separate(read().revision.as_ref().unwrap()).unwrap();
            assert!(kept.source_ref.is_none());
            assert_eq!(kept.content, "Original wording");
            assert_eq!(
                get_review(&conn, &item.id).unwrap().source_ref,
                old.source_ref
            );
            assert_eq!(
                repository::get_raw(&conn, &old.id).unwrap().content,
                "Corrected again"
            );
        }
    }

    #[test]
    fn ordinary_approval_preserves_an_occupied_reference_on_the_proposal_only() {
        let (conn, old) = setup();
        let item = queue(&conn, &old, "Different wording", "original");
        let kept = approve_review(&conn, &item.id, &Settings::default()).unwrap();
        assert!(kept.source_ref.is_none());
        assert_eq!(
            get_review(&conn, &item.id).unwrap().source_ref,
            old.source_ref
        );
        assert_eq!(
            repository::get_raw(&conn, &old.id).unwrap().content,
            old.content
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
        let order: Vec<_> = groups
            .iter()
            .map(|g| g.items[0].item.content.as_str())
            .collect();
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
    fn even_unmatched_edits_must_match_the_proposal_the_reviewer_saw() {
        let (conn, _) = setup();
        let input = serde_json::from_value(json!({"content": "New proposal"})).unwrap();
        let item = queue_for_review(&conn, &input).unwrap();
        let group = group_for_review(&conn, &item.id).unwrap();
        assert!(group[0].items[0].revision.is_none());
        assert!(!item.proposal_revision.is_empty());
        let edit = |revision: &str, title: &str| {
            edit_review_at(
                &conn,
                &item.id,
                &serde_json::from_value(json!({"title": title})).unwrap(),
                Some(revision),
            )
        };
        let other = edit(&item.proposal_revision, "Another reviewer").unwrap();
        assert_ne!(item.proposal_revision, other.proposal_revision);
        assert!(matches!(
            approve_review_checked(
                &conn,
                &item.id,
                &Settings::default(),
                &item.proposal_revision
            ),
            Err(ClioError::Conflict(_))
        ));
        assert!(matches!(
            edit(&item.proposal_revision, "Stale draft"),
            Err(ClioError::Conflict(_))
        ));
        assert_eq!(
            get_review(&conn, &item.id).unwrap().suggested_title,
            other.suggested_title
        );
        let revised = edit(&other.proposal_revision, "Reconciled").unwrap();
        reject_review(&conn, &item.id).unwrap();
        assert!(matches!(
            edit(&revised.proposal_revision, "Too late"),
            Err(ClioError::Conflict(_))
        ));
    }

    #[test]
    fn deleted_twins_can_be_kept_separately_without_overwriting_provenance() {
        let (conn, existing) = setup();
        for key in ["canonical_memory_id", "revive_memory_id"] {
            let capture = |target: &str| {
                let input = serde_json::from_value(json!({
                    "content": format!("Capture for {key}"),
                    "suggested_namespace": existing.namespace, "suggested_kind": "fact",
                    "source_route": "agent", "source_ref": "original",
                    "metadata": {(key): target}
                }))
                .unwrap();
                queue_for_review(&conn, &input).unwrap()
            };
            let separate = |id: &str, revision: &str| {
                resolve_duplicate(&conn, id, "separate", revision, &Settings::default())
            };
            let live = capture(&existing.id);
            assert!(!group_for_review(&conn, &live.id).unwrap()[0].items[0].missing_target);
            assert!(matches!(
                separate(&live.id, &live.proposal_revision),
                Err(ClioError::Conflict(_))
            ));
            let item = capture(&new_id());
            assert!(approve_review(&conn, &item.id, &Settings::default()).is_err());
            assert!(group_for_review(&conn, &item.id).unwrap()[0].items[0].missing_target);
            assert!(matches!(
                separate(&item.id, "stale"),
                Err(ClioError::Conflict(_))
            ));
            let new = separate(&item.id, &item.proposal_revision).unwrap();
            assert_ne!(existing.id, new.id);
            assert_eq!(new.content, item.content);
            assert!(new.source_ref.is_none());
            assert!(new.metadata.get(key).is_none());
            assert_eq!(new.metadata["review_id"], item.id);
            assert_eq!(
                separate(&item.id, &item.proposal_revision).unwrap().id,
                new.id
            );
            assert_eq!(
                repository::get_raw(&conn, &existing.id).unwrap().content,
                existing.content
            );
        }
    }

    #[test]
    fn checked_rejection_rechecks_the_proposal_and_current_memory() {
        let (conn, old) = setup();
        let item = queue(&conn, &old, "New proposal", "proposal");
        let revision = || {
            group_for_review(&conn, &item.id).unwrap()[0].items[0]
                .revision
                .clone()
                .unwrap()
        };
        let initial = revision();
        conn.execute("UPDATE memories SET content='New fact'", [])
            .unwrap();
        assert!(reject_review_checked(&conn, &item.id, &initial).is_err());
        let refreshed = revision();
        conn.execute("UPDATE review_queue SET content='Revised proposal'", [])
            .unwrap();
        assert!(reject_review_checked(&conn, &item.id, &refreshed).is_err());
        assert_eq!(get_review(&conn, &item.id).unwrap().status, "pending");
        assert_eq!(
            reject_review_checked(&conn, &item.id, &revision())
                .unwrap()
                .status,
            "rejected"
        );
    }

    #[test]
    fn expired_copy_does_not_block_or_receive_a_correction() {
        let (conn, old) = setup();
        let entry = queue(&conn, &old, "Poll hourly.", "proposal");
        conn.execute("UPDATE review_queue SET source_ref=NULL", [])
            .unwrap();
        let expired = repository::remember(
            &conn,
            &serde_json::from_value(json!({
                "namespace": old.namespace, "kind":"fact", "content": entry.content,
                "valid_until":"2000-01-01T00:00:00Z"
            }))
            .unwrap(),
            &Settings::default(),
        )
        .unwrap();
        let page = group_for_review(&conn, &entry.id).unwrap();
        let revision = page[0].items[0].revision.as_deref().unwrap();
        let new = resolve_duplicate(
            &conn,
            &entry.id,
            "supersede",
            revision,
            &Settings::default(),
        )
        .unwrap();
        assert_ne!(new.id, expired.id);
        assert_eq!(new.content, entry.content);
        assert!(
            repository::get_raw(&conn, &expired.id)
                .unwrap()
                .valid_until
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
