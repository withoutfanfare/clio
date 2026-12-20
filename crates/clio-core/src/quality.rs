//! Quality measures come from acknowledgements and explicit judgements.
//! Never infer usefulness from a view or retain a user's prompt.
use crate::error::{ClioError, Result};
use crate::{db, events, repository};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug)]
pub struct Report {
    pub namespace: Option<String>,
    pub generated_at: String,
    pub days: usize,
    pub working_memory: bool,
    pub cap: usize,
    pub sessions: usize,
    pub shown: usize,
    pub repeats: usize,
    pub measured: usize,
    pub estimated_tokens: usize,
    pub useful: usize,
    pub stale: usize,
    pub wrong: usize,
    pub overdue: usize,
    pub conflicts: usize,
    pub duplicates: usize,
    pub recent: Vec<Suggestion>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Suggestion {
    pub id: String,
    pub namespace: String,
    pub title: String,
    pub reason: String,
    pub source: Option<String>,
    pub shown_at: Option<String>,
    pub updated_at: String,
    pub muted: bool,
    pub verdict: Option<String>,
}

const MUTED: &str = "coalesce((SELECT reason='mute' FROM memory_events p
    WHERE p.memory_id=m.id AND p.event_type='suggestion_preference'
    ORDER BY p.rowid DESC LIMIT 1),0)";

pub(crate) fn muted(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!("SELECT {MUTED} FROM memories m WHERE m.id=?1"))?
        .query_row([id], |r| r.get(0))?)
}

/// Re-read the revision under the same savepoint as the feedback write.
pub fn feedback(conn: &Connection, id: &str, updated_at: &str, verdict: &str) -> Result<bool> {
    db::with_savepoint(conn, "quality_feedback", || {
        let m = repository::get_raw(conn, id)?;
        let visible: bool = conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM memories m WHERE m.id=?1 AND m.archived_at IS NULL
                AND (m.valid_from IS NULL OR julianday(m.valid_from)<=julianday('now'))
                AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday('now')) {})",
                crate::knowledge::CURRENT_SQL
            ),
            [id],
            |r| r.get(0),
        )?;
        if m.updated_at != updated_at || !visible {
            return Err(ClioError::Conflict(
                "Memory changed. Refresh before rating it.".into(),
            ));
        }
        if matches!(verdict, "mute" | "unmute") {
            if muted(conn, id)? != (verdict == "mute") {
                events::record_event(
                    conn,
                    &events::EventInput {
                        memory_id: Some(m.id),
                        namespace: Some(m.namespace),
                        actor: Some("desktop".into()),
                        event_type: events::EVENT_SUGGESTION.into(),
                        reason: Some(verdict.into()),
                        ..Default::default()
                    },
                )?;
            }
        } else {
            events::record_feedback(conn, id, verdict, None, Some("desktop"))?;
        }
        Ok(true)
    })
}

pub fn report(conn: &Connection, namespace: Option<&str>, working_memory: bool) -> Result<Report> {
    let namespace = namespace.map(crate::context::canonical_namespace);
    db::read_snapshot(conn, || {
        let generated_at = crate::models::now_utc();
        let args = params![namespace, generated_at];
        // One item may be both waiting and overdue. Count the delivery once.
        let (sessions, shown, repeats, measured, bytes): (usize, usize, usize, usize, usize) = conn.query_row(
            "WITH deliveries AS (
                SELECT session_id, memory_id, json_extract(metadata_json,'$.memory_updated_at') revision,
                  json_extract(metadata_json,'$.attention_updated_at') attention_revision,
                  max(json_extract(metadata_json,'$.size_bytes')) cost
                FROM memory_events WHERE event_type='surfaced' AND actor='resume:ack'
                  AND (?1 IS NULL OR namespace=?1) AND session_id IS NOT NULL AND memory_id IS NOT NULL
                  AND julianday(created_at) BETWEEN julianday(?2)-30 AND julianday(?2)
                GROUP BY session_id, memory_id, revision, json_extract(metadata_json,'$.attention_updated_at'))
            SELECT count(DISTINCT session_id),count(*),
                count(revision)-(SELECT count(*) FROM (SELECT DISTINCT memory_id, revision, attention_revision FROM deliveries WHERE revision IS NOT NULL)),
                count(cost), coalesce(sum(cost),0) FROM deliveries",
            args, |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        let (useful, stale, wrong) = conn.query_row(
            "SELECT count(*) FILTER(WHERE reason='useful'), count(*) FILTER(WHERE reason='stale'),
              count(*) FILTER(WHERE reason='wrong') FROM memory_events WHERE event_type='feedback'
              AND (?1 IS NULL OR namespace=?1) AND julianday(created_at) BETWEEN julianday(?2)-30 AND julianday(?2)",
            args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        // SQLite keeps CROSS JOIN order. Start with actual links so a large
        // workspace never generates every possible pair of live memories.
        let (duplicates, conflicts, overdue) = conn.query_row(&format!(
            "WITH live AS MATERIALIZED (
              SELECT id,namespace,content FROM memories m WHERE archived_at IS NULL
              AND (?1 IS NULL OR namespace=?1) AND (valid_from IS NULL OR julianday(valid_from)<=julianday(?2))
              AND (valid_until IS NULL OR julianday(valid_until)>julianday(?2)) {})
             SELECT
                (SELECT coalesce(sum(n-1),0) FROM (SELECT count(*) n FROM live GROUP BY namespace,content HAVING count(*)>1)),
                (SELECT count(*) FROM (SELECT DISTINCT min(a.id,b.id),max(a.id,b.id)
                    FROM memory_links l CROSS JOIN live a ON a.id=l.from_memory_id
                    CROSS JOIN live b ON b.id=l.to_memory_id
                    WHERE relationship='contradicts' AND a.id!=b.id AND a.namespace=b.namespace)),
                (SELECT count(*) FROM attention_items t JOIN live m ON t.memory_id=m.id
                  WHERE status='open' AND julianday(due_at)<=julianday(?2))", crate::knowledge::CURRENT_SQL),
            args, |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        // Only expose the title of a still-visible revision. Include muted
        // memories outside the window so a user can always undo a mute.
        let mut stmt = conn.prepare(&format!(
            "WITH latest AS (
                SELECT memory_id, reason, created_at, json_extract(metadata_json,'$.memory_updated_at') revision,
                    row_number() OVER (PARTITION BY memory_id ORDER BY rowid DESC) rn
                FROM memory_events WHERE actor='resume:ack' AND event_type='surfaced'
                 AND (?1 IS NULL OR namespace=?1) AND julianday(created_at) BETWEEN julianday(?2)-30 AND julianday(?2)),
             candidates AS (
                SELECT m.id,m.namespace,coalesce(nullif(m.title,''),'Untitled '||m.kind) title,m.source,m.updated_at,
                  l.created_at shown_at,l.reason, {MUTED} muted,
                  (SELECT e.reason FROM memory_events e WHERE e.memory_id=m.id AND e.actor='desktop'
                   AND e.event_type='feedback' AND json_extract(e.metadata_json,'$.memory_updated_at')=m.updated_at
                   ORDER BY e.rowid DESC LIMIT 1) verdict,
                  (CASE WHEN json_valid(m.metadata_json) THEN
                      json_type(m.metadata_json,'$.private') IS NOT NULL OR json_type(m.metadata_json,'$.sensitive') IS NOT NULL
                   ELSE 1 END OR EXISTS (SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id
                       AND lower(t.tag) IN ('private','sensitive'))) withheld
                FROM memories m LEFT JOIN latest l ON l.memory_id=m.id AND l.rn=1 AND l.revision=m.updated_at
                WHERE m.archived_at IS NULL AND (?1 IS NULL OR m.namespace=?1)
                  AND (m.valid_from IS NULL OR julianday(m.valid_from)<=julianday(?2))
                  AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday(?2)) {}
                  AND (l.memory_id IS NOT NULL OR m.id IN (
                      SELECT memory_id FROM memory_events WHERE event_type='suggestion_preference')))
             SELECT * FROM (SELECT *,row_number() OVER(PARTITION BY muted ORDER BY shown_at DESC,id) pos FROM candidates)
             WHERE muted OR (shown_at IS NOT NULL AND pos<=12) ORDER BY muted,shown_at DESC,id", crate::knowledge::CURRENT_SQL))?;
        let recent = stmt
            .query_map(args, |r| {
                let title: String = r.get(2)?;
                let source: Option<String> = r.get(3)?;
                let private = r.get::<_, bool>(9)?
                    || crate::housekeeping::sensitive(&title)
                    || source
                        .as_deref()
                        .is_some_and(crate::housekeeping::sensitive);
                Ok(Suggestion {
                    id: r.get(0)?,
                    namespace: r.get(1)?,
                    title: if private {
                        "[withheld]".into()
                    } else {
                        crate::housekeeping::snippet(&title, 140)
                    },
                    source: if private {
                        None
                    } else {
                        source.map(|s| crate::housekeeping::snippet(&s, 60))
                    },
                    updated_at: r.get(4)?,
                    shown_at: r.get(5)?,
                    reason: match r.get::<_, Option<String>>(6)?.as_deref() {
                        Some(
                            reason @ ("Relevant knowledge" | "Active constraints"
                            | "Recent decisions" | "reminder_due" | "overdue" | "waiting"
                            | "dormant" | "project_session"),
                        ) => reason.into(),
                        Some(_) => "Automatic suggestion".into(),
                        None => "Automatic suggestions muted".into(),
                    },
                    muted: r.get(7)?,
                    verdict: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Report {
            namespace,
            generated_at,
            days: 30,
            working_memory,
            cap: crate::working_memory::CAP,
            sessions,
            shown,
            repeats,
            measured,
            estimated_tokens: bytes.div_ceil(4),
            useful,
            stale,
            wrong,
            overdue,
            conflicts,
            duplicates,
            recent,
        })
    })
}
