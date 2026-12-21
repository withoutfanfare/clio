//! Project handovers are read-time views. Only explicit review decisions and
//! separately worded, approved lessons change the store.
use crate::error::{ClioError, Result};
use crate::housekeeping::{sensitive, snippet};
use crate::models::{Memory, now_utc};
use crate::{attention, db, prompt, repository, work_reports};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

mod lessons;
mod local;
mod reading;
mod review;
pub(crate) use lessons::matching_lesson;
pub use lessons::publish_lesson;
pub use local::{local_evidence, reliability};
pub(crate) use reading::DESKTOP_SOURCE;
pub use reading::prepare_reading;
pub(crate) use review::remaining;
pub use review::{Decision, Review, decide};

#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub at: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub namespace: String,
    pub since: Option<String>,
    pub generated_at: String,
    pub changes: Vec<Entry>,
    pub reviews: Vec<Review>,
    pub open: Vec<Entry>,
    pub next_step: Option<String>,
    /// Recent, visible keys for the project picker. No private titles or paths.
    #[serde(default)]
    pub fact_keys: Vec<String>,
    pub facts: Option<History>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct History {
    pub key: String,
    pub status: String,
    pub current: Option<String>,
    pub observations: Vec<FactEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FactEntry {
    #[serde(flatten)]
    pub entry: Entry,
    pub source: Option<String>,
    pub value: Option<String>,
    #[serde(default)]
    pub undated: bool,
}

fn project(namespace: &str) -> Result<String> {
    let scope = crate::context::canonical_namespace(namespace);
    if scope
        .strip_prefix("project:")
        .is_none_or(|s| s.trim().is_empty())
    {
        return Err(ClioError::Validation("Choose a project workspace.".into()));
    }
    Ok(scope)
}

pub(crate) fn safe(m: &Memory) -> bool {
    !["private", "sensitive"]
        .iter()
        .any(|k| m.metadata.get(*k).is_some() || m.tags.iter().any(|t| t.eq_ignore_ascii_case(k)))
        && ![
            m.title.as_deref(),
            m.summary.as_deref(),
            m.source.as_deref(),
            Some(&m.content),
        ]
        .into_iter()
        .flatten()
        .any(sensitive)
}

pub(crate) fn fact_key(m: &Memory) -> Option<&str> {
    m.metadata
        .get("fact_key")?
        .as_str()
        .filter(|key| !key.trim().is_empty())
}

fn related(
    conn: &Connection,
    namespace: &str,
    keys: &[&str],
    history: bool,
) -> Result<Vec<Memory>> {
    if keys.is_empty() {
        return Ok(vec![]);
    }
    // A lexical hit on an old observation must also find a successor that
    // no longer repeats the old wording. Never expand across projects.
    let active = if history {
        ""
    } else {
        crate::knowledge::CURRENT_SQL
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id FROM memories m WHERE namespace=?1 AND m.archived_at IS NULL
         AND CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json,'$.fact_key') END
            IN (SELECT value FROM json_each(?2))
         AND (valid_from IS NULL OR julianday(valid_from)<=julianday('now')) {active}
         ORDER BY julianday(updated_at) DESC,id LIMIT 501"
    ))?;
    let ids = stmt
        .query_map(params![namespace, serde_json::to_string(keys)?], |r| {
            r.get(0)
        })?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if ids.len() > 500 {
        return Err(ClioError::Validation(
            "Too many observations. Narrow the fact key.".into(),
        ));
    }
    repository::get_many_eligible(conn, &ids, history, !history)
}

fn evidence_score(m: &Memory) -> (u8, Option<OffsetDateTime>) {
    (prompt::authority(m).0, prompt::observed_at(m))
}

fn conflicting(items: &[&Memory], now: OffsetDateTime) -> bool {
    if items.iter().any(|m| {
        prompt::valid_now(m, now) && m.knowledge_state == crate::knowledge::KnowledgeState::Disputed
    }) {
        return true;
    }
    let mut best: Option<&Memory> = None;
    let mut conflict = false;
    for m in items
        .iter()
        .copied()
        .filter(|m| m.kind != "task" && prompt::current_evidence(m, now, false))
    {
        if best.is_none_or(|other| evidence_score(m) > evidence_score(other)) {
            best = Some(m);
            conflict = false;
        } else if best.is_some_and(|other| {
            evidence_score(m) == evidence_score(other)
                && match (fact_value(m), fact_value(other)) {
                    (Some(a), Some(b)) => a != b,
                    _ => m.content != other.content,
                }
        }) {
            conflict = true;
        }
    }
    conflict
}

pub(crate) fn include_revisions(
    conn: &Connection,
    namespace: &str,
    found: &mut Vec<(Memory, &str)>,
    now: OffsetDateTime,
) -> Result<()> {
    let keys: Vec<_> = found.iter().filter_map(|(m, _)| fact_key(m)).collect();
    if keys.is_empty() {
        return Ok(());
    }
    let expanded = match related(conn, namespace, &keys, false) {
        // A very long history must not prevent unrelated knowledge from
        // reaching the caller. Abstain when not all revisions could be checked.
        Err(ClioError::Validation(_)) => {
            found.retain(|(m, _)| fact_key(m).is_none());
            return Ok(());
        }
        result => result?,
    };
    let mut seen: HashSet<_> = found.iter().map(|(m, _)| m.id.clone()).collect();
    for m in expanded {
        if seen.insert(m.id.clone()) && safe(&m) {
            found.push((m, "another observation of the same fact"));
        }
    }
    let mut groups: HashMap<&str, Vec<&Memory>> = HashMap::new();
    for (m, _) in found.iter() {
        if let Some(key) = fact_key(m) {
            groups.entry(key).or_default().push(m);
        }
    }
    let conflicts: HashSet<String> = groups
        .into_iter()
        .filter(|(_, group)| conflicting(group, now))
        .map(|(key, _)| key.to_owned())
        .collect();
    found.retain(|(m, _)| fact_key(m).is_none_or(|key| !conflicts.contains(key)));
    Ok(())
}

pub(crate) fn fact_value(m: &Memory) -> Option<&str> {
    m.metadata.get("value")?.as_str().filter(|s| {
        !s.trim().is_empty()
            && s.chars().count() <= 160
            && !sensitive(s)
            && crate::validate::contains_phrase(&m.content, s)
    })
}

fn observation(m: &Memory) -> Entry {
    let (rank, label) = prompt::authority(m);
    let at = prompt::observed_at(m);
    let kind = if let Some(warning) = m.knowledge_state.warning() {
        warning
    } else if !prompt::valid_now(m, OffsetDateTime::now_utc()) {
        "Outside its validity period"
    } else if at.is_none() || at.is_some_and(|v| v > OffsetDateTime::now_utc()) || rank < 2 {
        "Unverified"
    } else {
        label
    };
    Entry {
        id: m.id.clone(),
        kind: kind.to_owned(),
        title: snippet(m.title.as_deref().unwrap_or(&m.kind), 120),
        detail: snippet(&m.content, 400),
        at: at
            .and_then(|v| v.format(&Rfc3339).ok())
            .unwrap_or_else(|| m.updated_at.clone()),
    }
}

fn fact_entry(m: &Memory) -> FactEntry {
    FactEntry {
        entry: observation(m),
        source: m.source.as_deref().map(|s| snippet(s, 60)),
        value: fact_value(m).map(str::to_string),
        undated: prompt::observed_at(m).is_none(),
    }
}

fn history(conn: &Connection, namespace: &str, key: &str, now: OffsetDateTime) -> Result<History> {
    if key.trim().is_empty() || key.len() > 240 {
        return Err(ClioError::Validation(
            "Supply a fact key up to 240 bytes.".into(),
        ));
    }
    let mut items = related(conn, namespace, &[key], true)?;
    items.retain(|m| {
        safe(m)
            && m.kind != "receipt"
            && m.source.as_deref() != Some(crate::consolidate::CONSOLIDATED_SOURCE)
    });
    let mut eligible: Vec<_> = items
        .iter()
        .filter(|m| {
            m.kind != "task"
                && prompt::current_evidence(m, now, false)
                && prompt::authority(m).0 >= 2
        })
        .collect();
    eligible.sort_by_cached_key(|m| std::cmp::Reverse(evidence_score(m)));
    let conflict = conflicting(&items.iter().collect::<Vec<_>>(), now);
    let current = eligible.first().filter(|_| !conflict).map(|m| m.id.clone());
    let status = if conflict {
        "conflicting"
    } else if current.is_some() {
        "supported"
    } else {
        "insufficient"
    };
    items.sort_by_cached_key(|m| std::cmp::Reverse(prompt::observed_at(m)));
    // The strongest source may predate 25 lower-authority readings.
    if let Some(id) = current.as_ref()
        && let Some(i) = items.iter().position(|m| m.id == *id)
        && i >= 25
    {
        items.swap(24, i);
    }
    Ok(History {
        key: key.into(),
        status: status.into(),
        current,
        observations: items.iter().take(25).map(fact_entry).collect(),
    })
}

fn recent_keys(conn: &Connection, namespace: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM memories WHERE namespace=?1 AND archived_at IS NULL
         AND kind NOT IN ('task','receipt')
         AND (valid_from IS NULL OR julianday(valid_from)<=julianday('now'))
         AND CASE WHEN json_valid(metadata_json) THEN json_type(metadata_json,'$.fact_key') END = 'text'
         ORDER BY updated_at DESC,id"
    )?;
    // Page in one snapshot. A busy device can have hundreds of revisions
    // before the first visible reading of another property.
    let mut ids = stmt.query_map([namespace], |r| r.get::<_, String>(0))?;
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    while keys.len() < 25 {
        let page = ids
            .by_ref()
            .take(128)
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if page.is_empty() {
            break;
        }
        let mut rows = repository::get_many_eligible(conn, &page, true, false)?;
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        for m in rows {
            if let Some(k) = fact_key(&m)
                && k.len() <= 240
                && !k.chars().any(char::is_control)
                && !seen.contains(k)
                && !sensitive(k)
                && safe(&m)
                && m.source.as_deref() != Some(crate::consolidate::CONSOLIDATED_SOURCE)
            {
                seen.insert(k.to_owned());
                keys.push(k.to_owned());
                if keys.len() == 25 {
                    break;
                }
            }
        }
    }
    Ok(keys)
}

/// Default to the previous session's start, so work performed during that
/// session remains visible. No fabricated cutoff when no delivery exists.
pub fn report(
    conn: &Connection,
    namespace: &str,
    since: Option<&str>,
    session: Option<&str>,
    key: Option<&str>,
) -> Result<Report> {
    let namespace = project(namespace)?;
    db::read_snapshot(conn, || {
        let generated_at = now_utc();
        let now = OffsetDateTime::now_utc();
        let since = if let Some(value) = since {
            let value = attention::normalise_timestamp(value, "since")?;
            if OffsetDateTime::parse(&value, &Rfc3339).is_ok_and(|v| v > now) {
                return Err(ClioError::Validation(
                    "The handover cannot start in the future.".into(),
                ));
            }
            Some(value)
        } else {
            conn.query_row(
                "SELECT MAX(start) FROM (SELECT MIN(created_at) start FROM memory_events
                 WHERE namespace=?1 AND event_type='surfaced' AND actor='resume:ack'
                 AND session_id IS NOT NULL AND session_id IS NOT ?2 GROUP BY session_id)",
                params![namespace, session],
                |r| r.get(0),
            )?
        };
        let facts = key.map(|k| history(conn, &namespace, k, now)).transpose()?;
        let mut changes = Vec::new();
        let mut open = Vec::new();
        let mut reviews = Vec::new();
        let mut next_step = None;
        let items = attention::list_attention(conn, Some(&namespace), Some("open"), 500)?;
        let ids: Vec<_> = items.iter().map(|a| a.memory_id.clone()).collect();
        let tasks: HashMap<_, _> = repository::get_many_eligible(conn, &ids, false, true)?
            .into_iter()
            .filter(|m| {
                m.namespace == namespace
                    && safe(m)
                    && prompt::valid_now(m, now)
                    && m.knowledge_state.warning().is_none()
            })
            .map(|m| (m.id.clone(), m))
            .collect();
        let evidence = review::recent_evidence(conn, &namespace)?;
        for a in &items {
            let Some(task) = tasks.get(&a.memory_id) else {
                continue;
            };
            let mut entry = observation(task);
            entry.kind = if a.waiting_on.is_some() {
                "Waiting"
            } else {
                "Open"
            }
            .into();
            entry.at = a.updated_at.clone();
            if let Some(remainder) = remaining(conn, task)? {
                entry.detail = remainder;
                entry.title = "Remaining work".into();
            }
            if open.len() < 12 {
                open.push(entry);
            }
            if reviews.len() < 12
                && let Some(candidate) = review::candidate(conn, a, task, &evidence)?
            {
                reviews.push(candidate);
            }
        }
        let boundary = since
            .as_deref()
            .and_then(|v| OffsetDateTime::parse(v, &Rfc3339).ok());
        for m in &evidence {
            if boundary.is_some_and(|start| prompt::observed_at(m).is_none_or(|at| at < start)) {
                continue;
            }
            if changes.len() < 12 {
                changes.push(observation(m));
            }
        }
        let work = work_reports::overview_for_project(
            conn,
            now.unix_timestamp(),
            work_reports::DEFAULT_STALE_AFTER_SECS,
            namespace.strip_prefix("project:"),
        )?;
        let mut next_at = None;
        for task in work.tasks {
            let conflict = task.state == work_reports::TaskState::Conflict;
            for run in task.runs.into_iter().filter(|r| !r.superseded) {
                let r = run.receipt.report;
                let changed = task
                    .acceptances
                    .iter()
                    .find(|a| a.receipt_id == run.receipt.id)
                    .map_or(r.observed_at, |a| a.accepted_at);
                if sensitive(&r.task_title)
                    || sensitive(&r.summary)
                    || boundary.is_some_and(|start| changed < start.unix_timestamp())
                {
                    continue;
                }
                let status = if conflict {
                    "Conflicting reports"
                } else if run.accepted {
                    "Accepted"
                } else if run.stale {
                    "Last reported, check status"
                } else if r.evidence_status == work_reports::EvidenceStatus::Unavailable {
                    "Evidence unavailable"
                } else {
                    match r.state {
                        work_reports::State::Running => "Running",
                        work_reports::State::Waiting => "Waiting",
                        work_reports::State::Stopped => "Stopped",
                        work_reports::State::Implemented => "Ready for review",
                    }
                };
                if !conflict
                    && !run.accepted
                    && !run.stale
                    && r.evidence_status == work_reports::EvidenceStatus::Current
                    && !r.next_step.trim().is_empty()
                    && !sensitive(&r.next_step)
                    && next_at.is_none_or(|at| changed > at)
                {
                    next_at = Some(changed);
                    next_step = Some(snippet(&r.next_step, 300));
                }
                let Some(at) = OffsetDateTime::from_unix_timestamp(changed)
                    .ok()
                    .and_then(|v| v.format(&Rfc3339).ok())
                else {
                    continue;
                };
                changes.push(Entry {
                    id: format!("work:{}", run.receipt.id),
                    kind: status.into(),
                    title: snippet(&r.task_title, 120),
                    detail: if r.revision.len() >= 7
                        && r.revision.chars().all(|c| c.is_ascii_hexdigit())
                    {
                        snippet(&format!("{} ({})", r.summary, &r.revision[..7]), 400)
                    } else {
                        snippet(&r.summary, 400)
                    },
                    at,
                });
            }
        }
        changes
            .sort_by_cached_key(|e| std::cmp::Reverse(OffsetDateTime::parse(&e.at, &Rfc3339).ok()));
        changes.truncate(12);
        if let Some(item) = changes.iter().find(|c| c.kind == "Conflicting reports") {
            next_step = Some(format!("Compare the reports for {}", item.title));
        }
        if next_step.is_none() {
            next_step = reviews
                .first()
                .map(|r| format!("Check newer evidence for {}", r.title))
                .or_else(|| {
                    open.iter()
                        .find(|item| item.kind == "Open")
                        .map(|item| item.detail.clone())
                });
        }
        Ok(Report {
            fact_keys: recent_keys(conn, &namespace)?,
            namespace,
            since,
            generated_at,
            changes,
            reviews,
            open,
            next_step,
            facts,
        })
    })
}
