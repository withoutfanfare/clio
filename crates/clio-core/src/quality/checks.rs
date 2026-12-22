//! A person supplies a short example. Running it is read-only and never
//! acknowledges a suggestion. Only an explicit report contributes a gap.
use super::{ClioError, Connection, Result, db, events, muted, params, repository};
use crate::{
    assembly, continuity, fusion,
    housekeeping::{sensitive, snippet},
    models::{Memory, new_id},
    prompt,
    settings::Settings,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

pub mod files;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub namespace: String,
    pub question: String,
    pub expected: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Present,
    Incomplete,
    Missed,
    NotFound,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ResultRow {
    pub outcome: Outcome,
    pub position: Option<usize>,
    pub source: Option<Source>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Source {
    pub memory_id: String,
    pub updated_at: String,
    pub title: String,
}

fn valid_namespace(ns: &str) -> bool {
    !ns.trim().is_empty()
        && ns.trim() == ns
        && ns.chars().count() <= 120
        && !ns.chars().any(char::is_control)
        && crate::context::canonical_namespace(ns) == ns
        && !sensitive(ns)
}

impl Check {
    pub fn validate(&self) -> Result<()> {
        if !valid_namespace(&self.namespace)
            || [(&self.question, 320), (&self.expected, 160)]
                .iter()
                .any(|(text, max)| {
                    text.trim().is_empty()
                        || text.chars().count() > *max
                        || text.chars().any(char::is_control)
                        || sensitive(text)
                })
        {
            return Err(ClioError::Validation(
                "Choose a workspace and use short, non-sensitive examples without links.".into(),
            ));
        }
        Ok(())
    }
}

fn has_answer(text: &str, phrase: &str) -> bool {
    crate::validate::contains_phrase(&text.to_lowercase(), phrase)
}

fn eligible(conn: &Connection, memory: &Memory, namespace: &str) -> Result<bool> {
    Ok(memory.namespace == namespace
        && memory.kind != "receipt"
        && continuity::safe(memory)
        && prompt::valid_now(memory, OffsetDateTime::now_utc())
        && memory.knowledge_state.warning().is_none()
        && !muted(conn, &memory.id)?)
}

fn source(m: &Memory) -> Source {
    Source {
        memory_id: m.id.clone(),
        updated_at: m.updated_at.clone(),
        title: snippet(m.title.as_deref().unwrap_or(&m.kind), 120),
    }
}

pub fn run(
    conn: &Connection,
    check: &Check,
    settings: &Settings,
    embedding: Option<fusion::QueryEmbedding>,
) -> Result<ResultRow> {
    check.validate()?;
    let phrase = check.expected.trim().to_lowercase();
    let req = assembly::ResumeRequest {
        namespace: Some(check.namespace.clone()),
        query: Some(check.question.trim().to_string()),
        session_id: Some(new_id()),
        max_items: 8,
        char_budget: Some(3500),
        scoring: Some(settings.scoring.clone()),
        query_embedding: embedding,
        dormant_days: settings.attention.dormant_days,
        max_age_days: settings.attention.max_age_days,
        now: None,
    };
    db::read_snapshot(conn, || {
        let brief = assembly::build_resume_brief_unrecorded(conn, &req)?;
        let mut incomplete = None;
        for (i, item) in brief.sections.iter().flat_map(|s| &s.items).enumerate() {
            let m = repository::get_raw(conn, &item.memory_id)?;
            if m.namespace != check.namespace
                || m.kind == "receipt"
                || m.title.as_deref().is_some_and(sensitive)
                || ["private", "sensitive"].iter().any(|key| {
                    m.metadata.get(*key).is_some()
                        || m.tags.iter().any(|t| t.eq_ignore_ascii_case(key))
                })
            {
                continue;
            }
            if [&item.content, item.title.as_deref().unwrap_or_default()]
                .iter()
                .any(|s| !sensitive(s) && has_answer(s, &phrase))
            {
                return Ok(ResultRow {
                    outcome: Outcome::Present,
                    position: Some(i + 1),
                    source: Some(source(&m)),
                });
            }
            if incomplete.is_none()
                && eligible(conn, &m, &check.namespace)?
                && has_answer(&m.content, &phrase)
            {
                incomplete = Some(ResultRow {
                    outcome: Outcome::Incomplete,
                    position: Some(i + 1),
                    source: Some(source(&m)),
                });
            }
        }
        if let Some(row) = incomplete {
            return Ok(row);
        }
        // A phrase match is a candidate for human confirmation. Failing
        // to find one never proves that the knowledge was never captured.
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id,content,title FROM memories m WHERE namespace=?1 AND archived_at IS NULL {}
             AND (?3 OR instr(lower(content),?2)>0 OR instr(lower(title),?2)>0)
             ORDER BY updated_at DESC,id",
            crate::knowledge::CURRENT_SQL
        ))?;
        // SQLite's lower() only handles ASCII. Also check word boundaries
        // before considering a source, so 110 cannot conceal an exact 10.
        let mut rows = stmt.query(params![check.namespace, phrase, !phrase.is_ascii()])?;
        while let Some(row) = rows.next()? {
            if !has_answer(&row.get::<_, String>(1)?, &phrase)
                && !row
                    .get::<_, Option<String>>(2)?
                    .is_some_and(|s| has_answer(&s, &phrase))
            {
                continue;
            }
            let m = repository::get_raw(conn, &row.get::<_, String>(0)?)?;
            if eligible(conn, &m, &check.namespace)? {
                return Ok(ResultRow {
                    outcome: Outcome::Missed,
                    position: None,
                    source: Some(source(&m)),
                });
            }
        }
        Ok(ResultRow {
            outcome: Outcome::NotFound,
            position: None,
            source: None,
        })
    })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gap {
    pub namespace: String,
    pub check_id: String,
    pub kind: String,
    pub memory_id: Option<String>,
    pub updated_at: Option<String>,
}

pub fn report_gap(conn: &Connection, gap: &Gap) -> Result<bool> {
    let invalid = || {
        ClioError::Validation(
            "Expected an explicit report of missed or uncaptured knowledge.".into(),
        )
    };
    if !valid_namespace(&gap.namespace) || !files::valid_id(&gap.check_id) {
        return Err(invalid());
    }
    db::with_savepoint(conn, "confirm_gap", || {
        let (event_type, metadata) = match (gap.kind.as_str(), &gap.memory_id, &gap.updated_at) {
            ("missed", Some(_), Some(revision)) => (
                events::EVENT_MISSED,
                serde_json::json!({"memory_updated_at":revision}),
            ),
            ("uncaptured", None, None) => (events::EVENT_UNCAPTURED, serde_json::json!({})),
            _ => return Err(invalid()),
        };
        // Older installations keyed the first report by check ID alone.
        // An exact retry of that report must still count only once.
        let legacy = format!("recall-check:{}", gap.check_id);
        let matches = |key: &str| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_events WHERE idempotency_key=?1
             AND namespace=?2 AND event_type=?3 AND memory_id IS ?4
             AND json_extract(metadata_json,'$.memory_updated_at') IS ?5)",
                params![
                    key,
                    gap.namespace,
                    event_type,
                    gap.memory_id,
                    gap.updated_at
                ],
                |r| r.get::<_, bool>(0),
            )
        };
        let key = format!("{legacy}:{:x}", Sha256::digest(serde_json::to_vec(gap)?));
        if matches(&legacy)? || matches(&key)? {
            return Ok(true);
        }
        if let (Some(id), Some(revision)) = (&gap.memory_id, &gap.updated_at) {
            let m = repository::get_raw(conn, id)?;
            if m.updated_at != *revision || !eligible(conn, &m, &gap.namespace)? {
                return Err(ClioError::Conflict(
                    "Memory changed. Run the check again.".into(),
                ));
            }
        }
        let saved = events::record_event(
            conn,
            &events::EventInput {
                event_type: event_type.into(),
                namespace: Some(gap.namespace.clone()),
                memory_id: gap.memory_id.clone(),
                actor: Some("recall-check".into()),
                idempotency_key: Some(key.clone()),
                metadata,
                ..Default::default()
            },
        )?;
        if saved.is_none() && !matches(&key)? {
            return Err(ClioError::Conflict(
                "This check has already been reported.".into(),
            ));
        }
        Ok(true)
    })
}
