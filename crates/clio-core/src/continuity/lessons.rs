//! The collection contains only standalone, deliberately published wording.
//! Neither source IDs nor links back to a private project are copied.
use super::*;
use crate::{
    events,
    models::{RecallQuery, RememberInput},
};
use serde_json::json;
use sha2::{Digest, Sha256};

const LESSONS: &str = "topic:shared-lessons";

fn check_text(text: &str) -> Result<()> {
    if text.trim().is_empty()
        || text.chars().count() > 400
        || text.chars().any(char::is_control)
        || sensitive(text)
        || text.contains('/')
        || text.contains('\\')
        || text.to_lowercase().contains("project:")
        || text
            .split_whitespace()
            .any(|s| repository::is_identifier(s.trim_matches(|c: char| !c.is_alphanumeric())))
    {
        return Err(ClioError::Validation("Use up to 400 characters of general guidance without identifiers, paths or sensitive details.".into()));
    }
    Ok(())
}

/// The CLI previews the exact text first. Approval is bound to its digest.
pub fn publish_lesson(
    conn: &Connection,
    text: &str,
    approve: Option<&str>,
) -> Result<serde_json::Value> {
    let text = text.trim();
    check_text(text)?;
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    let Some(approval) = approve else {
        return Ok(json!({"wording":text,"approval":digest}));
    };
    if approval != digest {
        return Err(ClioError::Conflict(
            "Lesson wording changed. Check the preview again.".into(),
        ));
    }
    db::with_savepoint(conn, "publish_lesson", || {
        if let Some(id)=conn.query_row(
            "SELECT memory_id FROM memory_events WHERE idempotency_key=?1 AND event_type='lesson_approved'",
            [format!("lesson:{digest}")],|r|r.get::<_,String>(0)).optional()? {
            let m=repository::get_raw(conn,&id)?;
            if !approved(conn,&m)? || m.content!=text {
                return Err(ClioError::Conflict("This lesson was withdrawn or changed. Review a new wording.".into()));
            }
            return Ok(json!({"id":id,"created":false}));
        }
        let input: RememberInput =
            serde_json::from_value(json!({"namespace":LESSONS,"kind":"process",
            "source":"shared-lesson","title":"Shared practice","content":text}))?;
        let m = repository::remember(conn, &input, &Default::default())?;
        events::record_event(
            conn,
            &events::EventInput {
                idempotency_key: Some(format!("lesson:{digest}")),
                event_type: events::EVENT_LESSON.into(),
                actor: Some("reviewer".into()),
                memory_id: Some(m.id.clone()),
                namespace: Some(LESSONS.into()),
                metadata: json!({"memory_updated_at":m.updated_at}),
                ..Default::default()
            },
        )?;
        Ok(json!({"id":m.id,"created":true}))
    })
}

use rusqlite::OptionalExtension;

fn approved(conn: &Connection, m: &Memory) -> Result<bool> {
    if m.namespace != LESSONS
        || m.kind != "process"
        || !prompt::valid_now(m, OffsetDateTime::now_utc())
        || m.knowledge_state.warning().is_some()
        || !safe(m)
        || check_text(&m.content).is_err()
        || crate::quality::muted(conn, &m.id)?
    {
        return Ok(false);
    }
    let receipt = format!("lesson:{:x}", Sha256::digest(m.content.as_bytes()));
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_events WHERE idempotency_key=?1 AND memory_id=?2
            AND event_type='lesson_approved' AND json_extract(metadata_json,'$.memory_updated_at')=?3)",
        params![receipt,m.id,m.updated_at],|r| r.get(0))?)
}

pub(crate) fn matching_lesson(
    conn: &Connection,
    query: &str,
    session: Option<&str>,
) -> Result<Option<Memory>> {
    let keywords = crate::housekeeping::terms(query);
    if keywords.len() < 2 {
        return Ok(None);
    }
    let records = repository::recall(
        conn,
        &RecallQuery {
            namespace: Some(LESSONS.into()),
            kind: Some("process".into()),
            query: Some(query.into()),
            match_any_term: true,
            exclude_expired: true,
            skip_access_tracking: true,
            limit: 20,
            ..Default::default()
        },
    )?;
    for entry in records.items {
        let m = entry.memory;
        if keywords
            .intersection(&crate::housekeeping::terms(&m.content))
            .take(2)
            .count()
            < 2
            || !approved(conn, &m)?
        {
            continue;
        }
        if let Some(scope) = session
            && conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_events WHERE memory_id=?1 AND session_id=?2
             AND actor='resume:ack' AND event_type='surfaced')",
                params![m.id, scope],
                |r| r.get::<_, bool>(0),
            )?
        {
            continue;
        }
        return Ok(Some(m));
    }
    Ok(None)
}
