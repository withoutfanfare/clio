//! Read-time knowledge state. The link and event ledgers remain the evidence.
use crate::error::{ClioError, Result};
use crate::models::{LinkInput, Memory};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeState {
    #[default]
    Current,
    NeedsVerification,
    Disputed,
    Superseded,
    Archived,
}

impl KnowledgeState {
    pub fn warning(self) -> Option<&'static str> {
        match self {
            Self::Current => None,
            Self::NeedsVerification => {
                Some("Needs verification. Check the original source before relying on this.")
            }
            Self::Disputed => {
                Some("Disputed. Check the conflicting evidence before relying on this.")
            }
            Self::Superseded => Some("Superseded. See the replacement before using this history."),
            Self::Archived => Some("Archived. For historical reference only."),
        }
    }
}

// Applied before counting, ranking or taking a page. Retiring the replacement
// must never make the earlier version current again.
pub(crate) const CURRENT_SQL: &str = " AND NOT EXISTS (
    SELECT 1 FROM memory_links s WHERE s.to_memory_id = m.id AND s.relationship = 'supersedes')";

// A recorded revision is authoritative. For legacy UTC events compare the
// timestamps without the trailing Z so fractional seconds sort correctly.
pub(crate) const FEEDBACK_FOR_REVISION: &str = "COALESCE(
    json_extract(e.metadata_json, '$.memory_updated_at') = m.updated_at,
    rtrim(e.created_at, 'Z') >= rtrim(m.updated_at, 'Z'))
    AND (e.actor IS NOT 'desktop' OR NOT EXISTS (
        SELECT 1 FROM memory_events newer WHERE newer.memory_id=e.memory_id
        AND newer.actor='desktop' AND newer.event_type='feedback'
        AND json_extract(newer.metadata_json,'$.memory_updated_at')=m.updated_at
        AND newer.rowid>e.rowid))";

/// Follow a chain of explicit replacements. Never choose between competing revisions.
pub fn current_replacement(conn: &Connection, id: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT from_memory_id FROM memory_links WHERE to_memory_id = ?1
         AND relationship = 'supersedes' LIMIT 2",
    )?;
    let mut seen = HashSet::new();
    let mut cursor = id.to_owned();
    loop {
        let mut rows = stmt.query([&cursor])?;
        let Some(row) = rows.next()? else {
            return Ok((cursor != id).then_some(cursor));
        };
        let next: String = row.get(0)?;
        if rows.next()?.is_some() || !seen.insert(cursor) {
            return Err(ClioError::Conflict(
                "Ambiguous or circular replacement history".into(),
            ));
        }
        cursor = next;
    }
}

pub(crate) fn validate_replacement(conn: &Connection, input: &LinkInput) -> Result<()> {
    let new = &input.from_memory_id;
    let old = &input.to_memory_id;
    let valid = conn.query_row(
        "SELECT a.namespace, b.namespace FROM memories a JOIN memories b ON b.id = ?2
         WHERE a.id = ?1 AND a.id != b.id
           AND a.archived_at IS NULL AND b.archived_at IS NULL
           AND (a.valid_from IS NULL OR julianday(a.valid_from) <= julianday('now'))
           AND (a.valid_until IS NULL OR julianday(a.valid_until) > julianday('now'))
           AND NOT EXISTS (SELECT 1 FROM attention_items WHERE memory_id = b.id
                           AND status IN ('open','snoozed'))
           AND NOT EXISTS (SELECT 1 FROM memory_links WHERE relationship = 'supersedes'
                           AND to_memory_id = b.id AND from_memory_id != a.id)",
        params![new, old],
        |row| {
            Ok(crate::context::canonical_namespace(&row.get::<_, String>(0)?)
                == crate::context::canonical_namespace(&row.get::<_, String>(1)?))
        },
    ).optional()?.unwrap_or(false);
    if !valid || current_replacement(conn, new)?.is_some() {
        return Err(ClioError::Conflict(
            "Choose distinct active memories in the same namespace. Check for an existing replacement or an open follow-up on the older memory.".into(),
        ));
    }
    Ok(())
}

/// Batch the lookups for a returned page. Neither feedback nor the derived
/// fields rewrite the underlying memory or train its access count.
pub(crate) fn annotate<'a>(
    conn: &Connection,
    memories: impl IntoIterator<Item = &'a mut Memory>,
) -> Result<()> {
    let mut page: Vec<_> = memories.into_iter().collect();
    if page.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = page.iter().map(|m| &m.id).collect();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT wanted.key,
           CASE WHEN COUNT(s.from_memory_id) = 1 THEN MIN(s.from_memory_id) END,
           EXISTS (SELECT 1 FROM memory_links l JOIN memories other
             ON other.id = CASE WHEN l.from_memory_id = m.id THEN l.to_memory_id ELSE l.from_memory_id END
             WHERE (l.from_memory_id = m.id OR l.to_memory_id = m.id) AND l.relationship = 'contradicts'
               AND other.id != m.id AND other.archived_at IS NULL
               AND (other.valid_from IS NULL OR julianday(other.valid_from) <= julianday('now'))
               AND (other.valid_until IS NULL OR julianday(other.valid_until) > julianday('now'))
               AND NOT EXISTS (SELECT 1 FROM memory_links s WHERE s.to_memory_id = other.id
                               AND s.relationship = 'supersedes')),
           (SELECT MAX(CASE reason WHEN 'wrong' THEN 3 WHEN 'stale' THEN 2 WHEN 'useful' THEN 1 END)
            FROM memory_events e WHERE e.memory_id = m.id AND e.event_type = 'feedback'
              AND {FEEDBACK_FOR_REVISION}),
           (m.valid_until IS NOT NULL AND julianday(m.valid_until) <= julianday('now'))
             OR (m.valid_from IS NOT NULL AND julianday(m.valid_from) > julianday('now')),
           COUNT(s.from_memory_id) > 0
         FROM json_each(?1) wanted JOIN memories m ON m.id = wanted.value
         LEFT JOIN memory_links s ON s.to_memory_id = m.id AND s.relationship = 'supersedes'
         GROUP BY wanted.key"
    ))?;
    let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
    while let Some(row) = rows.next()? {
        let m = &mut page[row.get::<_, usize>(0)?];
        m.superseded_by = row.get(1)?;
        let verdict = row.get::<_, Option<i32>>(3)?;
        m.knowledge_state = if m.archived_at.is_some() {
            KnowledgeState::Archived
        } else if row.get::<_, bool>(5)? {
            KnowledgeState::Superseded
        } else if verdict == Some(3) || row.get::<_, bool>(2)? {
            KnowledgeState::Disputed
        } else if verdict == Some(2)
            || row.get::<_, bool>(4)?
            || (m.source.as_deref() == Some(crate::consolidate::CONSOLIDATED_SOURCE)
                && crate::consolidate::consolidation_is_stale(conn, &m.namespace)?.unwrap_or(true))
        {
            KnowledgeState::NeedsVerification
        } else {
            KnowledgeState::Current
        };
        m.useful = verdict == Some(1) && m.knowledge_state == KnowledgeState::Current;
    }
    Ok(())
}

/// Cascading a link away must not return its predecessor to normal recall.
/// Removing one side of a fork is safe: another successor still retires it.
pub(crate) fn protect_history(conn: &Connection, ids: &[String]) -> Result<()> {
    let loses_successor: bool = conn.query_row(
        "WITH removing AS (SELECT value FROM json_each(?1))
         SELECT EXISTS(SELECT 1 FROM memory_links lost
           WHERE lost.relationship = 'supersedes' AND lost.from_memory_id IN removing
             AND lost.to_memory_id NOT IN removing
             AND NOT EXISTS (SELECT 1 FROM memory_links kept
               WHERE kept.relationship = 'supersedes' AND kept.to_memory_id = lost.to_memory_id
                 AND kept.from_memory_id NOT IN removing))",
        [serde_json::to_string(ids)?],
        |row| row.get(0),
    )?;
    if loses_successor {
        return Err(ClioError::Conflict(
            "Deleting this replacement would restore earlier knowledge. Archive it to retain the history.".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, repository, settings::Settings};

    #[test]
    fn future_contradiction_is_not_yet_a_dispute() {
        let db = db::open_in_memory().unwrap();
        let save = |content: &str| {
            let input = serde_json::from_value(serde_json::json!({"content":content})).unwrap();
            repository::remember(&db, &input, &Settings::default()).unwrap().id
        };
        let current = save("Today");
        let future = save("Next month");
        db.execute("UPDATE memories SET valid_from='2999-01-01' WHERE id=?1", [&future]).unwrap();
        let pending = repository::get_raw(&db, &future).unwrap();
        assert_eq!(pending.knowledge_state, KnowledgeState::NeedsVerification);
        assert_eq!(pending.valid_from.as_deref(), Some("2999-01-01"));
        db.execute("INSERT INTO memory_links VALUES (?1,?2,'contradicts','{}',?3)",
            params![current, future, crate::models::now_utc()]).unwrap();
        assert_eq!(repository::get_raw(&db, &current).unwrap().knowledge_state, KnowledgeState::Current);
        db.execute("UPDATE memories SET valid_from='2000-01-01' WHERE id=?1", [&future]).unwrap();
        assert_eq!(repository::get_raw(&db, &current).unwrap().knowledge_state, KnowledgeState::Disputed);
    }

    #[test]
    fn self_links_and_feedback_respect_the_reviewed_revision() {
        let conn = db::open_in_memory().unwrap();
        let input = serde_json::from_value(serde_json::json!({"content": "rule"})).unwrap();
        let id = repository::remember(&conn, &input, &Settings::default())
            .unwrap()
            .id;
        let state = || repository::get_raw(&conn, &id).unwrap().knowledge_state;
        let revision = "2026-07-01T12:00:00Z";
        conn.execute(
            "UPDATE memories SET updated_at=?1 WHERE id=?2",
            params![revision, id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memory_links VALUES (?1, ?1, 'contradicts', '{}', ?2)",
            params![id, revision],
        )
        .unwrap();
        assert_eq!(state(), KnowledgeState::Current);

        let vote = |key: &str, reason: &str, metadata: &str| {
            conn.execute(
                "INSERT INTO memory_events (id, memory_id, event_type, reason, metadata_json, created_at)
                 VALUES (?1, ?2, 'feedback', ?3, ?4, '2026-07-01T12:00:00.1Z')",
                params![key, id, reason, metadata],
            ).unwrap();
        };
        vote(
            "prior",
            "wrong",
            r#"{"memory_updated_at":"2026-06-01T00:00:00Z"}"#,
        );
        assert_eq!(state(), KnowledgeState::Current);
        vote("old-format", "stale", "{}");
        assert_eq!(state(), KnowledgeState::NeedsVerification);
        vote(
            "current",
            "wrong",
            r#"{"memory_updated_at":"2026-07-01T12:00:00Z"}"#,
        );
        assert_eq!(state(), KnowledgeState::Disputed);
        conn.execute(
            "UPDATE memories SET updated_at='2026-07-01T12:00:00.11Z' WHERE id=?1",
            [&id],
        )
        .unwrap();
        assert_eq!(state(), KnowledgeState::Current);
    }

    #[test]
    fn deleting_one_side_of_a_fork_repairs_the_history() {
        let conn = db::open_in_memory().unwrap();
        let store = |content: &str| {
            let input = serde_json::from_value(serde_json::json!({"content": content})).unwrap();
            repository::remember(&conn, &input, &Settings::default()).unwrap().id
        };
        let (a, b, c) = (store("a"), store("b"), store("c"));
        for from in [&b, &c] {
            // The link guard now refuses a fork, but older data can hold one.
            conn.execute(
                "INSERT INTO memory_links (from_memory_id, to_memory_id, relationship,
                   metadata_json, created_at) VALUES (?1, ?2, 'supersedes', '{}', '2026-01-01')",
                params![from, a],
            )
            .unwrap();
        }
        assert!(current_replacement(&conn, &a).is_err());
        assert!(repository::delete_bulk(&conn, &[b.clone(), c.clone()]).is_err());
        repository::delete(&conn, &c).unwrap();
        assert_eq!(current_replacement(&conn, &a).unwrap().as_deref(), Some(b.as_str()));
        assert!(repository::delete(&conn, &b).is_err());
    }
}
