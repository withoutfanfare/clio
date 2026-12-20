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
    #[serde(default)]
    pub unhelpful: usize,
    pub stale: usize,
    pub wrong: usize,
    pub overdue: usize,
    pub conflicts: usize,
    pub duplicates: usize,
    pub recent: Vec<Suggestion>,
    // Older servers can still supply the original 30-day report.
    #[serde(default)]
    pub weeks: Vec<Week>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Suggestion {
    pub id: String,
    pub namespace: String,
    pub title: String,
    pub reason: String,
    pub source: Option<String>,
    pub shown_at: Option<String>,
    #[serde(default)]
    pub delivery_id: Option<String>,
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
    feedback_for_delivery(conn, id, updated_at, verdict, None)
}

/// Check the receipt as well as the memory. Another session may have
/// received this same version since the reviewer opened the panel.
pub fn feedback_for_delivery(
    conn: &Connection,
    id: &str,
    updated_at: &str,
    verdict: &str,
    delivery_id: Option<&str>,
) -> Result<bool> {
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
        if let Some(receipt) = delivery_id {
            let matches: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM (
                   SELECT id FROM memory_events
                   WHERE event_type='surfaced' AND actor='resume:ack' AND memory_id=?1 AND namespace=?2
                     AND json_extract(metadata_json,'$.memory_updated_at')=?3
                     AND julianday(created_at) BETWEEN julianday(?5)-30 AND julianday(?5)
                   ORDER BY rowid DESC LIMIT 1
                 ) WHERE id=?4)",
                params![id, m.namespace, updated_at, receipt, crate::models::now_utc()],
                |r| r.get(0),
            )?;
            if !matches {
                return Err(ClioError::Conflict(
                    "This suggestion changed. Refresh before rating it.".into(),
                ));
            }
        } else if verdict == "unhelpful" {
            return Err(ClioError::Validation(
                "Not helpful requires a delivery_id.".into(),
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
        } else if verdict == "unhelpful" {
            // Relevance is independent of factual accuracy. In particular,
            // never clear a warning just because a suggestion was irrelevant.
            events::record_event(
                conn,
                &events::EventInput {
                    memory_id: Some(m.id),
                    namespace: Some(m.namespace),
                    event_type: events::EVENT_SUGGESTION_RATING.into(),
                    actor: Some("desktop".into()),
                    reason: Some(verdict.into()),
                    metadata: serde_json::json!({"memory_updated_at": m.updated_at, "delivery_id": delivery_id}),
                    ..Default::default()
                },
            )?;
        } else {
            events::record_feedback_with_receipt(
                conn,
                id,
                verdict,
                None,
                Some("desktop"),
                delivery_id,
            )?;
        }
        Ok(true)
    })
}

/// Ratings are attributed to the week of delivery. No prompts, session
/// identifiers or memory content leave the event aggregation.
#[derive(Serialize, Deserialize, Debug)]
pub struct Week {
    pub start: String,
    pub partial: bool,
    pub sessions: usize,
    pub shown: usize,
    pub repeats: usize,
    pub measured: usize,
    pub estimated_tokens: usize,
    pub useful: usize,
    pub unhelpful: usize,
    pub stale: usize,
    pub wrong: usize,
}

fn weekly(conn: &Connection, namespace: Option<&str>, now: &str) -> Result<Vec<Week>> {
    // Prefer the exact receipt. Otherwise infer the nearest delivery of the same
    // revision. Agent feedback must also name its session. A correction
    // replaces an earlier verdict for that delivery, even across weeks.
    // Materialise the small ratings set before joining. Otherwise a popular
    // suggestion can trigger a scan of its entire event history per delivery.
    let mut query = conn.prepare_cached(
        "WITH RECURSIVE weeks(start, ago) AS (
            SELECT date(?2, 'weekday 0', '-6 days'), 0
            UNION ALL SELECT date(start, '-7 days'), ago+1 FROM weeks WHERE ago<8
         ), deliveries AS MATERIALIZED (
            SELECT min(rowid) delivery, namespace, session_id, memory_id,
                json_extract(metadata_json,'$.memory_updated_at') revision,
                json_extract(metadata_json,'$.attention_updated_at') attention,
                max(json_extract(metadata_json,'$.size_bytes')) cost,
                min(julianday(created_at)) shown_at
            FROM memory_events
            WHERE actor='resume:ack' AND event_type='surfaced'
              AND (?1 IS NULL OR namespace=?1) AND memory_id IS NOT NULL AND session_id IS NOT NULL
              AND julianday(created_at) BETWEEN julianday((SELECT min(start) FROM weeks)) AND julianday(?2)
            GROUP BY namespace,session_id,memory_id,revision,attention
         ), ratings AS MATERIALIZED (
            SELECT rowid rating, namespace, memory_id, actor, session_id, reason,
                json_extract(metadata_json,'$.memory_updated_at') revision, julianday(created_at) rated_at,
                json_extract(metadata_json,'$.delivery_id') receipt
            FROM memory_events
            WHERE event_type IN ('feedback','suggestion_rating')
              AND reason IN ('useful','unhelpful','wrong','stale')
              AND (?1 IS NULL OR namespace=?1)
              AND julianday(created_at) BETWEEN julianday((SELECT min(start) FROM weeks)) AND julianday(?2)
         ), matched AS (
            SELECT d.delivery, f.rating, f.reason,
                row_number() OVER (PARTITION BY f.rating ORDER BY d.shown_at DESC,d.delivery DESC) nearest
            FROM deliveries d JOIN ratings f
              ON d.memory_id=f.memory_id AND d.namespace=f.namespace AND d.revision=f.revision
            LEFT JOIN memory_events receipt ON receipt.id=f.receipt
            WHERE f.rating>d.delivery AND f.rated_at>=d.shown_at
              AND ((f.receipt IS NULL AND f.rated_at<=d.shown_at+7
                    AND (f.session_id=d.session_id OR (f.session_id IS NULL AND f.actor='desktop')))
                OR (f.actor='desktop' AND receipt.actor='resume:ack' AND receipt.event_type='surfaced'
                    AND receipt.namespace=d.namespace AND receipt.memory_id=d.memory_id
                    AND receipt.session_id=d.session_id AND receipt.rowid<f.rating
                    AND json_extract(receipt.metadata_json,'$.memory_updated_at')=d.revision
                    AND json_extract(receipt.metadata_json,'$.attention_updated_at') IS d.attention
                    AND f.rated_at BETWEEN julianday(receipt.created_at) AND julianday(receipt.created_at)+30))
         ), latest AS (
            SELECT delivery, reason, row_number() OVER (PARTITION BY delivery ORDER BY rating DESC) last
            FROM matched WHERE nearest=1
         ), counted AS (
            SELECT date(shown_at,'weekday 0','-6 days') start, d.*,
                row_number() OVER (PARTITION BY date(shown_at,'weekday 0','-6 days'),
                    namespace,memory_id,revision,attention ORDER BY delivery) occurrence
            FROM deliveries d
         )
         SELECT w.start, w.ago=0, count(DISTINCT d.session_id), count(d.delivery),
            count(d.revision) FILTER (WHERE occurrence>1),count(cost),coalesce(sum(cost),0),
            count(*) FILTER (WHERE reason='useful'),count(*) FILTER (WHERE reason='unhelpful'),
            count(*) FILTER (WHERE reason='stale'),count(*) FILTER (WHERE reason='wrong')
         FROM weeks w LEFT JOIN counted d ON d.start=w.start
         LEFT JOIN latest l ON l.delivery=d.delivery AND l.last=1
         GROUP BY w.start ORDER BY w.start"
    )?;
    let rows = query.query_map(params![namespace, now], |r| {
        Ok(Week {
            start: r.get(0)?,
            partial: r.get(1)?,
            sessions: r.get(2)?,
            shown: r.get(3)?,
            repeats: r.get(4)?,
            measured: r.get(5)?,
            estimated_tokens: r.get::<_, usize>(6)?.div_ceil(4),
            useful: r.get(7)?,
            unhelpful: r.get(8)?,
            stale: r.get(9)?,
            wrong: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        let (useful, stale, wrong, unhelpful) = conn.query_row(
            "SELECT count(*) FILTER(WHERE reason='useful'), count(*) FILTER(WHERE reason='stale'),
              count(*) FILTER(WHERE reason='wrong'), count(*) FILTER(WHERE reason='unhelpful')
              FROM memory_events WHERE event_type IN ('feedback','suggestion_rating')
              AND (?1 IS NULL OR namespace=?1) AND julianday(created_at) BETWEEN julianday(?2)-30 AND julianday(?2)",
            args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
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
                    WHERE relationship='contradicts' AND a.id!=b.id)),
                (SELECT count(*) FROM attention_items t JOIN live m ON t.memory_id=m.id
                  WHERE status='open' AND julianday(due_at)<=julianday(?2))", crate::knowledge::CURRENT_SQL),
            args, |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        // Only expose the title of a still-visible revision. Include muted
        // memories outside the window so a user can always undo a mute.
        let mut stmt = conn.prepare(&format!(
            "WITH latest AS (
                SELECT rowid receipt, id delivery_id, namespace, memory_id, reason, created_at, json_extract(metadata_json,'$.memory_updated_at') revision,
                    row_number() OVER (PARTITION BY memory_id ORDER BY rowid DESC) rn
                FROM memory_events WHERE actor='resume:ack' AND event_type='surfaced'
                 AND (?1 IS NULL OR namespace=?1) AND julianday(created_at) BETWEEN julianday(?2)-30 AND julianday(?2)),
             candidates AS (
                SELECT m.id,m.namespace,coalesce(nullif(m.title,''),'Untitled '||m.kind) title,m.source,m.updated_at,
                  l.created_at shown_at,l.reason, {MUTED} muted,
                  (SELECT e.reason FROM memory_events e WHERE e.memory_id=m.id AND e.actor='desktop'
                   AND e.event_type IN ('feedback','suggestion_rating')
                   AND (l.receipt IS NULL OR e.rowid>l.receipt) AND json_extract(e.metadata_json,'$.memory_updated_at')=m.updated_at
                   ORDER BY e.rowid DESC LIMIT 1) verdict,
                  (CASE WHEN json_valid(m.metadata_json) THEN
                      json_type(m.metadata_json,'$.private') IS NOT NULL OR json_type(m.metadata_json,'$.sensitive') IS NOT NULL
                   ELSE 1 END OR EXISTS (SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id
                       AND lower(t.tag) IN ('private','sensitive'))) withheld, l.delivery_id
                FROM memories m LEFT JOIN latest l ON l.memory_id=m.id AND l.namespace=m.namespace AND l.rn=1 AND l.revision=m.updated_at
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
                    delivery_id: r.get(10)?,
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
            weeks: weekly(conn, namespace.as_deref(), &generated_at)?,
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
            unhelpful,
            stale,
            wrong,
            overdue,
            conflicts,
            duplicates,
            recent,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_weeks_attribute_ratings_once_across_monday_and_exclude_unrelated_feedback() {
        let conn = db::open_in_memory().unwrap();
        let now = "2026-12-21T12:00:00Z"; // Monday
        let event = |scope: &str,
                     session: Option<&str>,
                     stamp: &str,
                     revision: &str,
                     rating: &str| {
            let (kind, actor) = match rating {
                "show" | "overdue" => ("surfaced", "resume:ack"),
                "preview" => ("surfaced", "resume"),
                "unhelpful" => ("suggestion_rating", "desktop"),
                _ if session.is_some() => ("feedback", "agent"),
                _ => ("feedback", "desktop"),
            };
            conn.execute(
                "INSERT INTO memory_events (id,namespace,session_id,memory_id,event_type,actor,reason,created_at,metadata_json)
                 VALUES (?1,?2,?3,'memory',?4,?5,?6,?7,json_object('memory_updated_at',?8,'size_bytes',9))",
                params![crate::models::new_id(),scope,session,kind,actor,rating,stamp,revision],
            ).unwrap();
        };
        let a = "project:orchard";
        let b = "project:market";
        let sunday = "2026-12-20T23:59:59Z";
        let monday = "2026-12-21T00:00:00Z";
        event(a, Some("preview"), sunday, "v1", "preview");
        event(a, Some("before"), sunday, "v1", "wrong");
        event(a, Some("before"), sunday, "v1", "show");
        event(a, Some("before"), sunday, "v1", "overdue");
        event(a, Some("after"), monday, "v1", "show");
        event(a, Some("before"), monday, "v1", "useful");
        event(a, None, monday, "v1", "wrong");
        event(a, None, monday, "v1", "unhelpful");
        event(a, Some("another"), monday, "v1", "stale");
        event(a, Some("after"), monday, "v2", "wrong");
        event(b, None, monday, "v1", "wrong");
        event(a, Some("after"), "2026-12-23T00:00:00Z", "v1", "wrong");
        event(a, Some("third"), monday, "v1", "show");
        event(a, Some("old"), "2026-12-07T10:00:00Z", "v0", "show");
        event(a, None, monday, "v0", "stale");
        event(a, Some("outside"), "2026-10-25T23:59:59Z", "v3", "show");
        event(b, Some("last"), monday, "v1", "show");
        let weeks = weekly(&conn, Some(a), now).unwrap();
        assert_eq!(weeks.len(), 9);
        assert_eq!(weeks[0].start, "2026-10-26");
        assert!(weeks[..6].iter().all(|w| !w.partial && w.shown == 0));
        assert_eq!((weeks[6].shown, weeks[6].stale), (1, 0));
        let last = &weeks[7];
        assert_eq!(last.start, "2026-12-14");
        assert!(!last.partial);
        assert_eq!(
            (last.shown, last.useful, last.repeats, last.estimated_tokens),
            (1, 1, 0, 3)
        );
        let this = &weeks[8];
        assert_eq!(this.start, "2026-12-21");
        assert!(this.partial);
        assert_eq!(
            (
                this.sessions,
                this.shown,
                this.repeats,
                this.measured,
                this.estimated_tokens
            ),
            (2, 2, 1, 2, 5)
        );
        assert_eq!(
            (this.useful, this.unhelpful, this.stale, this.wrong),
            (0, 1, 0, 0)
        );
        let all = weekly(&conn, None, now).unwrap();
        assert_eq!((all[8].shown, all[8].repeats, all[8].wrong), (3, 1, 0));
    }
}
