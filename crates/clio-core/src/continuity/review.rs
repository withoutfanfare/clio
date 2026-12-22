//! Suggestions never change an obligation. Decisions bind the task, its
//! attention state and the exact evidence revision seen by the reviewer.
use super::*;
use crate::events::{self, EventInput};
use rusqlite::OptionalExtension;
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
pub struct Review {
    pub memory_id: String,
    pub title: String,
    pub evidence_id: String,
    pub evidence: String,
    pub remaining: Option<String>,
    pub revision: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub namespace: String,
    pub memory_id: String,
    pub evidence_id: String,
    pub revision: String,
    pub action: String,
    pub remaining: Option<String>,
}

pub(super) fn recent_evidence(conn: &Connection, namespace: &str) -> Result<Vec<Memory>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT m.id FROM memories m WHERE namespace=?1 AND archived_at IS NULL
         AND kind IN ('fact','note','observation','decision','constraint','preference','process')
         AND (valid_from IS NULL OR julianday(valid_from)<=julianday('now'))
         AND (valid_until IS NULL OR julianday(valid_until)>julianday('now')) {}
         ORDER BY m.updated_at DESC LIMIT 200",
        crate::knowledge::CURRENT_SQL
    ))?;
    let ids = stmt
        .query_map([namespace], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut rows = repository::get_many_eligible(conn, &ids, false, true)?;
    rows.retain(|m| {
        safe(m)
            && m.source.as_deref() != Some(crate::consolidate::CONSOLIDATED_SOURCE)
            && m.knowledge_state.warning().is_none()
    });
    rows.sort_by_cached_key(|m| std::cmp::Reverse(prompt::observed_at(m)));
    Ok(rows)
}

pub(crate) fn remaining(conn: &Connection, m: &Memory) -> Result<Option<String>> {
    conn.query_row(
        "SELECT json_extract(metadata_json,'$.remaining') FROM memory_events
         WHERE memory_id=?1 AND namespace=?2 AND event_type='commitment_review' AND reason='partial'
           AND json_extract(metadata_json,'$.memory_updated_at')=?3 ORDER BY rowid DESC LIMIT 1",
        params![m.id, m.namespace, m.updated_at],
        |r| r.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn matches_outcome(task: &str, evidence: &Memory) -> bool {
    if prompt::authority(evidence).0 < 2 {
        return false;
    }
    let text = evidence.content.to_lowercase();
    let parts: HashSet<_> = text.split(|c: char| !c.is_alphanumeric()).collect();
    if text.contains('?')
        || text.contains("n't")
        || text.contains("n’t")
        || [
            "not",
            "never",
            "no",
            "failed",
            "planned",
            "unverified",
            "should",
            "might",
            "would",
            "pending",
            "attempted",
            "revert",
            "reverted",
            "rollback",
            "rolled",
            "partial",
            "partially",
            "tomorrow",
            "later",
            "incomplete",
            "awaiting",
            "unsuccessful",
            "unless",
            "will",
            "cannot",
            "isn",
            "haven",
            "hasn",
        ]
        .iter()
        .any(|s| parts.contains(s))
    {
        return false;
    }
    let first = task.split(" and ").next().unwrap_or(task).to_lowercase();
    let outcome = if first.contains("deploy") || first.contains("roll out") {
        (parts.contains("installed") || parts.contains("deployed"))
            && prompt::authority(evidence).0 == 5
    } else if first.contains("enable") || first.contains("activate") {
        parts.contains("enabled") || parts.contains("activated")
    } else {
        ["finished", "completed", "resolved", "fixed", "verified"]
            .iter()
            .any(|s| parts.contains(s))
    };
    let terms = crate::housekeeping::terms(&first);
    outcome
        && !["staging", "production", "sandbox"]
            .iter()
            .any(|e| terms.contains(*e) != parts.contains(*e))
        && !terms
            .iter()
            .any(|t| repository::is_identifier(t) && !text.contains(t))
        && terms
            .intersection(&crate::housekeeping::terms(&text))
            .take(2)
            .count()
            >= 2
}

pub(super) fn candidate(
    conn: &Connection,
    a: &attention::AttentionItem,
    m: &Memory,
    recent: &[Memory],
) -> Result<Option<Review>> {
    let mut stmt = conn.prepare_cached(
        "SELECT substr(idempotency_key,length(?2)+1) FROM memory_events WHERE memory_id=?1
         AND event_type='resolution_candidate' AND substr(idempotency_key,1,length(?2))=?2
         ORDER BY rowid DESC LIMIT 20",
    )?;
    let ids = stmt
        .query_map(
            params![m.id, format!("resolution-candidate:{}:", m.id)],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut explicit = repository::get_many_eligible(conn, &ids, false, true)?;
    explicit.sort_by_cached_key(|e| std::cmp::Reverse(prompt::observed_at(e)));
    let original = remaining(conn, m)?.unwrap_or_else(|| m.content.clone());
    let now = OffsetDateTime::now_utc();
    for e in explicit.iter().chain(recent) {
        if e.id == m.id
            || e.namespace != a.namespace
            || !safe(e)
            || !prompt::current_evidence(e, now, false)
            || e.source.as_deref() == Some(crate::consolidate::CONSOLIDATED_SOURCE)
            || matches!(e.kind.as_str(), "task" | "receipt")
            || prompt::observed_at(e) <= OffsetDateTime::parse(&m.updated_at, &Rfc3339).ok()
            || !matches_outcome(&original, e)
            || fact_key(e).is_some_and(|key| {
                recent.iter().any(|other| {
                    fact_key(other) == Some(key)
                        && other.id != e.id
                        && prompt::current_evidence(other, now, false)
                        && evidence_score(other) >= evidence_score(e)
                        && other.content != e.content
                })
            })
        {
            continue;
        }
        let reviewed:bool=conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_events WHERE memory_id=?1 AND event_type='commitment_review'
             AND namespace=?2 AND json_extract(metadata_json,'$.memory_updated_at')=?3
             AND json_extract(metadata_json,'$.evidence_id')=?4 AND json_extract(metadata_json,'$.evidence_updated_at')=?5)",
            params![m.id,m.namespace,m.updated_at,e.id,e.updated_at], |r| r.get(0))?;
        if reviewed {
            continue;
        }
        let revision = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                a,
                &m.updated_at,
                &original,
                &e.id,
                &e.updated_at,
                &e.content
            ))?)
        );
        let remaining = original
            .split_once(" and ")
            .map(|(_, after)| after.trim())
            .filter(|s| !s.is_empty() && s.chars().count() <= 400)
            .map(str::to_owned);
        let row = observation(e);
        return Ok(Some(Review {
            memory_id: m.id.clone(),
            title: snippet(&original, 400),
            evidence_id: e.id.clone(),
            evidence: format!("{} · {} · {}", row.at, row.kind, row.detail),
            remaining,
            revision,
        }));
    }
    Ok(None)
}

/// Repeat the exact decision safely after a lost response. A different
/// decision against the same version must start with a fresh preview.
pub fn decide(conn: &Connection, request: &Decision) -> Result<bool> {
    let namespace = project(&request.namespace)?;
    let remainder = request.remaining.as_deref().map(str::trim);
    match (request.action.as_str(),remainder) {
        ("resolve"|"keep",None) => (),
        ("partial",Some(text)) if !text.is_empty() && text.chars().count()<=400 && !sensitive(text)
            && !text.chars().any(char::is_control) => (),
        _ => return Err(ClioError::Validation("Choose keep, resolve, or partial with a safe remaining action of up to 400 characters.".into()))
    }
    db::with_savepoint(conn, "review_commitment", || {
        let receipt = format!("review:{:x}", Sha256::digest(serde_json::to_vec(request)?));
        if events::event_exists(conn, &receipt)? {
            return Ok(false);
        }
        let stale = || {
            ClioError::Conflict(
                "The commitment or its evidence changed. Refresh before deciding.".into(),
            )
        };
        let m = repository::get_raw(conn, &request.memory_id)?;
        let a = attention::get_by_memory(conn, &m.id)?.ok_or_else(stale)?;
        if m.namespace != namespace
            || a.namespace != namespace
            || a.status != "open"
            || !prompt::valid_now(&m, OffsetDateTime::now_utc())
            || !safe(&m)
            || m.knowledge_state.warning().is_some()
        {
            return Err(stale());
        }
        let evidence = recent_evidence(conn, &namespace)?;
        let item = candidate(conn, &a, &m, &evidence)?.ok_or_else(stale)?;
        if item.evidence_id != request.evidence_id || item.revision != request.revision {
            return Err(stale());
        }
        let source = repository::get_raw(conn, &item.evidence_id)?;
        if request.action == "resolve" {
            attention::complete(
                conn,
                &a.id,
                Some(&item.evidence_id),
                Some("Evidence reviewed"),
                Some("reviewer"),
            )?;
        } else if request.action == "partial" {
            conn.execute(
                "UPDATE attention_items SET updated_at=?1 WHERE id=?2",
                params![now_utc(), a.id],
            )?;
        }
        events::record_event(
            conn,
            &EventInput {
                idempotency_key: Some(receipt),
                event_type: events::EVENT_REVIEW.into(),
                memory_id: Some(m.id),
                namespace: Some(namespace),
                actor: Some("reviewer".into()),
                reason: Some(request.action.clone()),
                metadata: json!({"remaining":remainder,"memory_updated_at":m.updated_at,
                "evidence_id":source.id,"evidence_updated_at":source.updated_at,"revision":item.revision}),
                ..Default::default()
            },
        )?;
        Ok(true)
    })
}
