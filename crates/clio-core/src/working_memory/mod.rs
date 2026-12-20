//! Project working sets are a read-time projection. No archive flag, original
//! text, link or tag changes when the 50th and 51st memories exchange places.
pub mod digest;

use crate::error::{ClioError, Result};
use crate::models::RecallQuery;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CAP: usize = 50;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Working,
    LongTerm,
    Protected,
    All,
}

impl std::str::FromStr for Tier {
    type Err = ClioError;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "working" => Ok(Self::Working),
            "long_term" | "long-term" => Ok(Self::LongTerm),
            "protected" => Ok(Self::Protected),
            "all" => Ok(Self::All),
            _ => Err(ClioError::Validation(
                "Choose working, long_term, protected or all.".into(),
            )),
        }
    }
}

// Rank *before* caller filters, counts, pagination or sorting. Search activity
// is throttled by touch_accessed. Automatic briefs never write that signal.
// A deliberate recent read gives a fortnight's boost, each importance step a
// week and a useful verdict a month. A new revision retires the old verdict.
fn ranked(scope: &str) -> String {
    let current = crate::knowledge::CURRENT_SQL;
    let revision = crate::knowledge::FEEDBACK_FOR_REVISION;
    format!("WITH eligible AS MATERIALIZED (
      SELECT m.id, m.namespace, m.kind, m.importance, m.updated_at,
        CASE
          WHEN m.kind IN ('task','preference','constraint') THEN m.kind
          WHEN a.status IN ('open','snoozed') THEN 'active follow-up'
          WHEN m.source='clio-consolidate' THEN 'project summary'
          WHEN json_extract(m.metadata_json,'$.pinned')=1 OR EXISTS (
            SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id AND t.tag='pinned'
          ) THEN 'pinned'
        END AS protection,
        (SELECT max(CASE e.reason WHEN 'useful' THEN 1 WHEN 'stale' THEN 2 WHEN 'wrong' THEN 3 END)
           FROM memory_events e WHERE e.memory_id=m.id AND e.event_type='feedback' AND {revision}) AS verdict,
        CASE WHEN julianday(m.last_accessed_at) >= julianday(m.updated_at)
          AND julianday(m.last_accessed_at) >= julianday('now','-14 days')
          THEN julianday(m.last_accessed_at) END AS recent_read
      FROM memories m LEFT JOIN attention_items a ON a.memory_id=m.id
      WHERE m.namespace GLOB 'project:?*' {scope} AND m.archived_at IS NULL
        AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday('now'))
        AND (m.valid_from IS NULL OR julianday(m.valid_from)<=julianday('now'))
        {current}
    )
    SELECT *, row_number() OVER (PARTITION BY namespace, protection IS NOT NULL ORDER BY
        coalesce(verdict>=2,0),
        coalesce(recent_read+14,julianday(updated_at)) + 7*(importance-3)
          + CASE WHEN verdict=1 THEN 30 ELSE 0 END DESC,
        updated_at DESC, id) AS position
    FROM eligible")
}

/// Supply a set of allowed IDs to both ordinary and linked recall. Direct
/// keyword and semantic searches can always rediscover long-term knowledge.
pub(crate) fn filter(q: &RecallQuery, namespace_param: Option<usize>) -> Option<String> {
    let scope = namespace_param
        .map(|i| format!(" AND m.namespace=?{i}"))
        .unwrap_or_default();
    scoped_filter(q, &scope)
}

// ?1 contains the linked IDs. Rank each complete target project, including
// its unlinked peers, without scanning the rest of the store.
pub(crate) fn linked_filter(q: &RecallQuery) -> Option<String> {
    scoped_filter(
        q,
        " AND m.namespace IN (
        SELECT target.namespace FROM json_each(?1) ids
        CROSS JOIN memories target ON target.id=ids.value)",
    )
}

fn scoped_filter(q: &RecallQuery, scope: &str) -> Option<String> {
    let condition = match q.tier {
        Some(Tier::All) => return None,
        Some(Tier::Protected) => "protection IS NOT NULL".into(),
        Some(Tier::Working) => format!("protection IS NULL AND position<={CAP}"),
        Some(Tier::LongTerm) => format!("protection IS NULL AND position>{CAP}"),
        None if q.query.as_deref().is_none_or(|s| s.trim().is_empty())
            && !q.include_archived
            && !q.archived_only
            && q.exclude_expired
            && q.scoring.as_ref().is_some_and(|s| s.working_memory) =>
        {
            format!("protection IS NOT NULL OR position<={CAP}")
        }
        None => return None,
    };
    let outside = if q.tier.is_none() {
        "m.namespace NOT GLOB 'project:?*' OR "
    } else {
        ""
    };
    Some(format!(
        " AND ({outside}m.id IN (SELECT id FROM ({}) WHERE {condition}))",
        ranked(scope)
    ))
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub generated_at: String,
    pub cap: usize,
    pub preview_only: bool,
    pub excluded_non_project: usize,
    pub projects: Vec<Project>,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub namespace: String,
    pub working: usize,
    pub long_term: usize,
    pub protected: usize,
    pub items: Vec<Item>,
    pub groups: Vec<digest::Group>,
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub updated_at: String,
    pub importance: i32,
    pub tier: Tier,
    pub reason: String,
    pub rank: Option<usize>,
}

fn group_candidates(conn: &Connection, ns: &str) -> Result<Vec<digest::Group>> {
    if !ns
        .strip_prefix("project:")
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(ClioError::Validation(
            "Choose one project namespace.".into(),
        ));
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM ({}) WHERE protection IS NULL AND position>{CAP} ORDER BY position",
        ranked(" AND m.namespace=?1")
    ))?;
    let ids = stmt
        .query_map([ns], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    digest::groups(conn, ns, &ids)
}

/// Read an existing snapshot without migrating it, reading provider settings,
/// updating access counters, publishing digests or activating the policy.
pub fn preview(path: &Path) -> Result<Preview> {
    let mut db = crate::db::open_existing_read_only(path)?;
    let conn = db.transaction()?;
    let mut report = Preview {
        generated_at: crate::models::now_utc(),
        cap: CAP,
        preview_only: true,
        excluded_non_project: conn.query_row(&format!(
            "SELECT count(*) FROM memories m WHERE namespace NOT GLOB 'project:?*'
             AND archived_at IS NULL AND (valid_from IS NULL OR julianday(valid_from)<=julianday('now'))
             AND (valid_until IS NULL OR julianday(valid_until)>julianday('now')) {}",
             crate::knowledge::CURRENT_SQL), [], |r| r.get(0))?,
        projects: Vec::new(),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT r.namespace,r.id,r.kind,r.updated_at,r.importance,r.protection,r.position,
            r.verdict,r.recent_read,coalesce(m.title,''),
            (json_type(m.metadata_json,'$.private') IS NOT NULL OR
             json_type(m.metadata_json,'$.sensitive') IS NOT NULL OR
             EXISTS (SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id AND lower(t.tag) IN ('private','sensitive')))
         FROM ({}) r JOIN memories m ON m.id=r.id
         ORDER BY r.namespace,r.protection IS NOT NULL,r.position",
        ranked("")
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let namespace: String = row.get(0)?;
        if report
            .projects
            .last()
            .is_none_or(|p| p.namespace != namespace)
        {
            report.projects.push(Project {
                namespace,
                working: 0,
                long_term: 0,
                protected: 0,
                items: Vec::new(),
                groups: Vec::new(),
            });
        }
        let project = report.projects.last_mut().unwrap();
        let protection: Option<String> = row.get(5)?;
        let position: usize = row.get(6)?;
        let verdict: Option<i64> = row.get(7)?;
        let used: Option<f64> = row.get(8)?;
        let (tier, rank, reason) = if let Some(label) = protection {
            project.protected += 1;
            (Tier::Protected, None, format!("Protected {label}"))
        } else {
            let tier = if position <= CAP {
                project.working += 1;
                Tier::Working
            } else {
                project.long_term += 1;
                Tier::LongTerm
            };
            let reason = match verdict {
                Some(3) => "Flagged as wrong",
                Some(2) => "Flagged as stale",
                Some(1) => "Marked useful on this revision",
                _ if used.is_some() => "Recently retrieved",
                _ => "Ranked by importance and recency",
            };
            (tier, Some(position), reason.into())
        };
        let title: String = row.get(9)?;
        let title = if row.get::<_, bool>(10)? {
            "[withheld]".into()
        } else if title.trim().is_empty() {
            "Untitled memory".into()
        } else {
            crate::housekeeping::snippet(&title, 180)
        };
        project.items.push(Item {
            id: row.get(1)?,
            title,
            kind: row.get(2)?,
            updated_at: row.get(3)?,
            importance: row.get(4)?,
            tier,
            reason,
            rank,
        });
    }
    drop(rows);
    drop(stmt);
    for project in &mut report.projects {
        if project.long_term < 2 {
            continue;
        }
        let ids = project
            .items
            .iter()
            .filter(|i| i.tier == Tier::LongTerm)
            .map(|i| i.id.clone())
            .collect::<Vec<_>>();
        project.groups = digest::groups(&conn, &project.namespace, &ids)?;
    }
    report
        .projects
        .sort_by_key(|p| std::cmp::Reverse(p.long_term));
    conn.commit()?;
    Ok(report)
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub namespace: String,
    pub generated_at: String,
    pub model: String,
    pub document: crate::consolidate::ConsolidationDoc,
}

/// A digest is a cache. Re-evaluate the membership and revisions in the
/// same snapshot, including time-based demotions and newly protected items.
pub fn current_digest(conn: &Connection, namespace: &str) -> Result<Option<Summary>> {
    use rusqlite::OptionalExtension;
    crate::db::read_snapshot(conn, || {
        let row = conn
            .query_row(
                "SELECT generated_at, model, fingerprint, document_json
             FROM working_memory_digests WHERE namespace=?1",
                [namespace],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((generated_at, model, fingerprint, json)) = row else {
            return Ok(None);
        };
        let groups = group_candidates(conn, namespace)?;
        if groups.is_empty() || digest::fingerprint(&groups) != fingerprint {
            return Ok(None);
        }
        Ok(Some(Summary {
            namespace: namespace.to_owned(),
            generated_at,
            model,
            document: serde_json::from_str(&json)?,
        }))
    })
}

// A paid attempt survives invalidation of the digest itself. Two overlapping
// scheduled processes must not both spend money before either one publishes.
fn claim_week(conn: &Connection, namespace: &str) -> Result<bool> {
    Ok(conn.execute(
        "INSERT INTO working_memory_digest_runs(namespace,claimed_at) VALUES (?1,?2)
         ON CONFLICT(namespace) DO UPDATE SET claimed_at=excluded.claimed_at
         WHERE julianday(claimed_at)<=julianday('now','-7 days')",
        rusqlite::params![namespace, crate::models::now_utc()],
    )? == 1)
}

// The selection may have changed while preparing the request, even if
// every selected revision still exists. Check before spending a claim.
fn confirm_sources(
    conn: &Connection,
    namespace: &str,
    groups: &[digest::Group],
    if_due: bool,
) -> Result<bool> {
    crate::db::with_savepoint(conn, "confirm_sources", || {
        if group_candidates(conn, namespace)? != groups {
            return Err(ClioError::Conflict(
                "The long-term sources changed. Retry the digest.".into(),
            ));
        }
        if if_due {
            claim_week(conn, namespace)
        } else {
            Ok(true)
        }
    })
}

/// Generate one project's digest without holding a database lock during a
/// model request. Compare the inputs again inside the publication transaction.
pub fn refresh_digest(
    conn: &Connection,
    namespace: &str,
    settings: &crate::settings::Settings,
    hosted: bool,
    if_due: bool,
) -> Result<bool> {
    if !settings.scoring.working_memory {
        return Err(ClioError::Config("Working memory is disabled.".into()));
    }
    if !conn.is_autocommit() {
        return Err(ClioError::Validation(
            "Run digest generation outside a transaction.".into(),
        ));
    }
    let model = if hosted { "gpt-4.1-mini" } else { "local" };
    let Some((groups, mut doc)) = crate::db::read_snapshot(conn, || {
        let groups = group_candidates(conn, namespace)?;
        if groups.is_empty()
            || (if_due && digest_current(conn, namespace, &digest::fingerprint(&groups), model)?)
        {
            return Ok(None);
        }
        let doc = digest::local_summary(conn, namespace, &groups)?;
        Ok(Some((groups, doc)))
    })?
    else {
        return Ok(false);
    };
    if hosted {
        let Some(refined) = digest::refine(doc, &settings.capture, || {
            confirm_sources(conn, namespace, &groups, if_due)
        })?
        else {
            return Ok(false);
        };
        doc = refined;
    }
    publish_digest(conn, namespace, &groups, model, &doc, if_due)
}

fn digest_current(conn: &Connection, namespace: &str, key: &str, model: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM working_memory_digests WHERE namespace=?1
          AND fingerprint=?2 AND (?3='local' OR model=?3))",
        rusqlite::params![namespace, key, model],
        |r| r.get::<_, bool>(0),
    )?)
}

fn publish_digest(
    conn: &Connection,
    namespace: &str,
    groups: &[digest::Group],
    model: &str,
    doc: &crate::consolidate::ConsolidationDoc,
    if_due: bool,
) -> Result<bool> {
    let key = digest::fingerprint(groups);
    crate::db::with_savepoint(conn, "publish_digest", || {
        // Another worker may have published for the same inputs in the meantime.
        if if_due && digest_current(conn, namespace, &key, model)? {
            return Ok(false);
        }
        if group_candidates(conn, namespace)? != groups {
            return Err(ClioError::Conflict(
                "The long-term sources changed. Retry the digest.".into(),
            ));
        }
        conn.execute(
            "INSERT INTO working_memory_digests(namespace,generated_at,fingerprint,model,document_json)
             VALUES (?1,?2,?3,?4,?5) ON CONFLICT(namespace) DO UPDATE SET
             generated_at=excluded.generated_at,fingerprint=excluded.fingerprint,
             model=excluded.model,document_json=excluded.document_json",
            rusqlite::params![namespace,crate::models::now_utc(),key,model,serde_json::to_string(&doc)?])?;
        Ok(true)
    })
}

/// The automatic sweep has no hosted route. Sending excerpts requires an
/// explicit, single-project invocation of refresh_digest.
pub fn weekly_local_digests(
    conn: &Connection,
    settings: &crate::settings::Settings,
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT namespace FROM memories WHERE namespace GLOB 'project:?*' AND archived_at IS NULL
         GROUP BY namespace HAVING count(*)>?1",
    )?;
    let projects = stmt
        .query_map([CAP], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut refreshed = 0;
    let mut failures = Vec::new();
    for ns in projects {
        match refresh_digest(conn, &ns, settings, false, true) {
            Ok(changed) => refreshed += usize::from(changed),
            Err(error) => failures.push(format!("{ns}: {error}")),
        }
    }
    if !failures.is_empty() {
        return Err(ClioError::Storage(format!(
            "Refreshed {refreshed} summaries. Failed to refresh {}: {}",
            failures.len(),
            failures.join(", ")
        )));
    }
    Ok(refreshed)
}

pub fn render(summary: Option<&Summary>) -> String {
    use std::fmt::Write;
    let Some(summary) = summary else {
        return "No current long-term summary.".into();
    };
    let mut text = format!(
        "Long-term summary for {} ({})\n",
        summary.namespace, summary.generated_at
    );
    for section in &summary.document.sections {
        let _ = writeln!(text, "\n## {}", section.heading);
        for statement in &section.statements {
            let _ = writeln!(
                text,
                "- {} [{}]",
                statement.text,
                statement.cites.join(", ")
            );
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paid_week_is_claimed_once_even_when_the_digest_is_invalidated() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("test.db");
        let db = crate::db::open(&path).unwrap();
        let other = crate::db::open(&path).unwrap();
        let ns = "project:shop";
        assert!(claim_week(&db, ns).unwrap());
        assert!(!claim_week(&other, ns).unwrap());
        db.execute_batch(
            "INSERT INTO memories(id,namespace,content,created_at,updated_at)
             VALUES ('a','project:shop','First','2020-01-01','2020-01-01'),
                    ('b','project:shop','Second','2020-01-01','2020-01-01');
             INSERT INTO working_memory_digests VALUES
                ('project:shop','2020-01-01','sample','local','[\"a\"]');
             UPDATE memories SET content='Unrelated change' WHERE id='b';",
        )
        .unwrap();
        let cached = || {
            db.query_row("SELECT count(*) FROM working_memory_digests", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(cached(), 1);
        db.execute(
            "UPDATE memories SET content='New revision' WHERE id='a'",
            [],
        )
        .unwrap();
        assert_eq!(cached(), 0);
        assert!(!claim_week(&other, ns).unwrap());
        assert!(claim_week(&other, "project:another").unwrap());
        db.execute(
            "UPDATE working_memory_digest_runs SET claimed_at='2000-01-01'",
            [],
        )
        .unwrap();
        assert!(claim_week(&other, ns).unwrap());
    }
}
