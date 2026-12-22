//! Private, read-only housekeeping. A finding is evidence for a human decision.
//! Never feed a preview directly to repair, link or attention mutations.
use crate::error::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[cfg(feature = "capture")]
mod review;
mod similarity;
mod supersession;
#[cfg(feature = "capture")]
pub use review::{ReviewProgress, advise};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Cadence {
    Weekly,
    Monthly,
    Quarterly,
    Historical,
}

#[derive(Deserialize)]
pub struct Inventory {
    hosts: Vec<Host>,
    github: Github,
}

#[derive(Deserialize)]
struct Host {
    name: String,
    complete: bool,
    projects: Vec<String>,
}

#[derive(Deserialize)]
struct Github {
    complete: bool,
    active: Vec<String>,
    archived: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct Record {
    id: String,
    namespace: String,
    kind: String,
    title: String,
    content: String,
    updated_at: String,
    importance: i32,
    open: bool,
    source: String,
    skip_supersession: bool,
    private: bool,
    questioned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Evidence {
    // Old previews did not retain privacy metadata. Keep them local.
    #[serde(default)]
    pub provider_eligible: bool,
    pub id: String,
    pub title: String,
    pub excerpt: String,
    pub kind: String,
    pub updated_at: String,
    pub importance: i32,
    pub open: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub category: String,
    #[serde(skip)]
    explicit_contradiction: bool,
    pub namespace: String,
    pub records: Vec<Evidence>,
    pub reason: String,
    pub proposal: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub advice: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub generated_at: String,
    pub cadence: Cadence,
    pub scanned: usize,
    pub namespaces: usize,
    pub warnings: Vec<String>,
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_review: Option<String>,
}

pub(crate) fn sensitive(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "[withheld]",
        "password",
        "passphrase",
        "pass phrase",
        "glpat-",
        "secret",
        "token",
        "authorization",
        "credential",
        "x-api-key",
        "api-key",
        "xoxb-",
        "passwd",
        "mysql_pwd",
        "wi-fi code",
        "wifi code",
        "recovery phrase",
        "bearer ",
        "api_key",
        "api key",
        "signature=",
        "private key",
        "recovery code",
        "recovery-code",
        "recovery_code",
        "backup code",
        "sshpass",
        "--pass",
        "--auth",
        "sk-",
        "ghp-",
        "github_pat_",
        "://",
        "@",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower.as_bytes().windows(20).any(|w| {
            matches!(&w[..4], b"akia" | b"asia") && w[4..].iter().all(u8::is_ascii_alphanumeric)
        })
        || lower.split(|c: char| !c.is_alphanumeric()).any(|word| {
            word == "pin" || word.strip_prefix("pin").is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        })
        || lower.match_indices(':').any(|(i,_)| lower[..i].trim_end().ends_with("cookie"))
        // Short command arguments can carry credentials even without a label.
        || (lower.contains("redis-cli") || lower.contains("valkey-cli"))
            && (lower.contains("-a") || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "auth"))
        || (lower.contains("docker") || lower.contains("podman"))
            && lower.contains("login") && lower.contains("-p")
        || lower.contains("mysql") && lower.contains("-p")
        || lower.contains("curl") && (lower.contains("-u") || lower.contains("--user")
            || lower.contains("--cookie") || lower.contains("-b"))
        // Eight numeric groups, including a recovery key with no label.
        || value.split(|c: char| !c.is_ascii_digit() && c != '-').any(|token| {
            token.trim_matches('-').split('-').take_while(|s| !s.is_empty()).count() >= 8
        })
        || value.split_whitespace().any(|word| {
            word.len() >= 28
                && word.chars().any(|c| c.is_ascii_digit())
                && word.chars().any(|c| c.is_ascii_alphabetic())
        })
}

// Omit sensitive-looking material from the evidence, even in the private report.
pub(crate) fn snippet(value: &str, limit: usize) -> String {
    if sensitive(value) {
        return "[withheld]".into();
    }
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s: String = text.chars().take(limit).collect();
    if text.len() > s.len() {
        s.push('…');
    }
    s
}

impl Finding {
    fn new(category: &str, rows: &[&Record], reason: String, proposal: &str) -> Self {
        let records = rows
            .iter()
            .map(|r| Evidence {
                provider_eligible: !r.private
                    && !sensitive(&r.title)
                    && !sensitive(&r.content)
                    && !sensitive(&r.source),
                id: r.id.clone(),
                title: if r.private {
                    "[withheld]".into()
                } else {
                    snippet(
                        if r.title.trim().is_empty() {
                            &r.content
                        } else {
                            &r.title
                        },
                        140,
                    )
                },
                excerpt: if r.private {
                    "[withheld]".into()
                } else {
                    snippet(&r.content, 340)
                },
                source: if r.private {
                    "[withheld]".into()
                } else {
                    snippet(&r.source, 60)
                },
                kind: r.kind.clone(),
                importance: r.importance,
                updated_at: r.updated_at.clone(),
                open: r.open,
            })
            .collect();
        Self {
            category: category.into(),
            explicit_contradiction: false,
            namespace: rows[0].namespace.clone(),
            records,
            reason,
            proposal: proposal.into(),
            advice: None,
        }
    }
}

/// Pin one consistent read transaction. Never run migrations, initialise a database
/// or update access, feedback, delivery or capture counters during a scan.
pub fn preview(path: &Path, cadence: Cadence, inventory: Option<&Inventory>) -> Result<Report> {
    let mut connection = crate::db::open_existing_read_only(path)?;
    let tx = connection.transaction()?;
    let report = scan(&tx, cadence, inventory)?;
    tx.commit()?;
    Ok(report)
}

fn scan(conn: &Connection, cadence: Cadence, inventory: Option<&Inventory>) -> Result<Report> {
    let generated_at = crate::models::now_utc();
    let mut stmt=conn.prepare(&format!("SELECT m.id,m.namespace,m.kind,coalesce(m.title,''),m.content,m.updated_at,
        m.importance,coalesce(a.status IN ('open','snoozed'),0),coalesce(m.source,''),
        CASE WHEN json_valid(m.metadata_json) THEN
            json_type(m.metadata_json,'$.private') IS NOT NULL
            OR json_type(m.metadata_json,'$.sensitive') IS NOT NULL
        ELSE 1 END OR EXISTS (SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id
            AND lower(t.tag) IN ('private','sensitive')),
        CASE WHEN json_valid(m.metadata_json) THEN coalesce(json_extract(m.metadata_json,'$.pinned')=1,0) ELSE 0 END
        OR EXISTS (SELECT 1 FROM memory_tags t WHERE t.memory_id=m.id AND t.tag='pinned'),
        EXISTS (SELECT 1 FROM memory_events e WHERE e.memory_id=m.id
                   AND e.event_type='feedback' AND e.reason IN ('stale','wrong') AND {})
        OR EXISTS (SELECT 1 FROM memory_links l JOIN memories other
                   ON other.id = CASE WHEN l.from_memory_id=m.id THEN l.to_memory_id ELSE l.from_memory_id END
                   WHERE l.relationship='contradicts' AND (l.from_memory_id=m.id OR l.to_memory_id=m.id)
                   AND other.id != m.id AND other.archived_at IS NULL
                   AND (other.valid_until IS NULL OR julianday(other.valid_until)>julianday(?1))
                   AND (other.valid_from IS NULL OR julianday(other.valid_from)<=julianday(?1))
                   AND NOT EXISTS (SELECT 1 FROM memory_links s WHERE s.to_memory_id=other.id
                                   AND s.relationship='supersedes'))
        FROM memories m LEFT JOIN attention_items a ON a.memory_id=m.id
        WHERE m.archived_at IS NULL AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday(?1))
        AND (m.valid_from IS NULL OR julianday(m.valid_from)<=julianday(?1))
        AND coalesce(m.source,'') != ?2 AND m.namespace=?3 {}
        ORDER BY m.updated_at DESC,m.id",
        crate::knowledge::FEEDBACK_FOR_REVISION,crate::knowledge::CURRENT_SQL))?;
    let make_report = || Report {
        generated_at: generated_at.clone(),
        cadence,
        scanned: 0,
        namespaces: 0,
        findings: vec![],
        resume_review: None,
        warnings: vec![],
    };
    let mut report = make_report();
    let now = time::OffsetDateTime::now_utc();
    let tasks = attention(conn)?;
    let summaries = supersession::summaries(conn, &generated_at)?;
    let stale = if cadence == Cadence::Weekly {
        HashSet::new()
    } else {
        stale_workflows(conn)?
    };
    // Reserve space for explicit links even in the last workspace. Keep
    // only a bounded sample of inferred pairs until every link is known.
    let mut remaining = similarity::MAX_CONFLICTS;
    let mut inferred = Vec::new();
    let mut omitted = false;
    // Limit SQLite sorting as well as Rust body and vector storage to one
    // workspace. Every namespace still shares the same read transaction.
    let mut ns = conn.prepare(
        "SELECT DISTINCT namespace FROM memories WHERE archived_at IS NULL ORDER BY namespace",
    )?;
    for namespace in ns.query_map([], |row| row.get::<_, String>(0))? {
        let namespace = namespace?;
        let batch = stmt
            .query_map(
                [
                    generated_at.as_str(),
                    crate::consolidate::CONSOLIDATED_SOURCE,
                    namespace.as_str(),
                ],
                |r| {
                    Ok(Record {
                        id: r.get(0)?,
                        namespace: r.get(1)?,
                        kind: r.get(2)?,
                        title: r.get(3)?,
                        content: r.get(4)?,
                        updated_at: r.get(5)?,
                        importance: r.get(6)?,
                        open: r.get(7)?,
                        source: r.get(8)?,
                        private: r.get(9)?,
                        questioned: r.get(11)?,
                        skip_supersession: r.get::<_, bool>(9)?
                            || r.get::<_, bool>(10)?
                            || r.get::<_, bool>(11)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            continue;
        }
        let mut part = make_report();
        let group: Vec<_> = batch.iter().collect();
        part.findings = similarity::scan(
            conn,
            &batch,
            matches!(cadence, Cadence::Historical | Cadence::Quarterly),
            &mut part.warnings,
        )?;
        follow_ups(&group, &tasks, now, &mut part);
        let groups = BTreeMap::from([(namespace.as_str(), group)]);
        if cadence != Cadence::Weekly {
            repositories(&groups, inventory, now, &mut part);
            workflows(&stale, &groups, &mut part);
        }
        supersession::scan(&summaries, &groups, &mut part);
        if cadence != Cadence::Weekly {
            revalidation(&groups, now, &mut part);
        }
        report.scanned += batch.len();
        report.namespaces += 1;
        for f in part.findings {
            if f.category != "contradiction" {
                report.findings.push(f);
            } else if f.explicit_contradiction && remaining > 0 {
                remaining -= 1;
                report.findings.push(f);
            } else if inferred.len() < remaining {
                inferred.push(f);
            } else {
                omitted = true;
            }
        }
        for warning in part.warnings {
            if !report.warnings.contains(&warning) {
                report.warnings.push(warning);
            }
        }
    }
    if (omitted || inferred.len() > remaining)
        && !report.warnings.contains(&similarity::limit_warning())
    {
        report.warnings.push(similarity::limit_warning());
    }
    report.findings.extend(inferred.into_iter().take(remaining));
    report.findings.sort_by(|a, b| {
        (&a.category, &a.namespace, &a.records[0].id).cmp(&(
            &b.category,
            &b.namespace,
            &b.records[0].id,
        ))
    });
    Ok(report)
}

fn age_days(date: &str, now: time::OffsetDateTime) -> Option<i64> {
    time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|then| (now - then).whole_days())
}

// Age invites a source check. It does not make a fact false. Keep these
// previews manageable and do not ask twice about evidence already flagged.
fn revalidation(
    groups: &BTreeMap<&str, Vec<&Record>>,
    now: time::OffsetDateTime,
    report: &mut Report,
) {
    let flagged: HashSet<_> = report
        .findings
        .iter()
        .flat_map(|f| f.records.iter().map(|r| r.id.clone()))
        .collect();
    for (namespace, rows) in groups {
        if !namespace.starts_with("project:") {
            continue;
        }
        let mut candidates = rows
            .iter()
            .copied()
            .filter(|r| {
                r.kind == "fact" && !r.open && !r.skip_supersession && !flagged.contains(&r.id)
            })
            .filter_map(|r| Some((r, age_days(&r.updated_at, now)?)))
            .filter(|(_, days)| *days >= 90)
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(r, days)| std::cmp::Reverse((r.importance, *days)));
        for (record, days) in candidates.into_iter().take(5) {
            let mut finding = Finding::new(
                "revalidation",
                &[record],
                format!("Project fact last updated {days} days ago."),
                "Check the current source. Keep the original unless there is evidence of a change.",
            );
            finding.records[0].provider_eligible = false;
            report.findings.push(finding);
        }
    }
}

fn repositories(
    groups: &BTreeMap<&str, Vec<&Record>>,
    inventory: Option<&Inventory>,
    now: time::OffsetDateTime,
    report: &mut Report,
) {
    let Some(inv) = inventory else {
        report.warnings.push(
            "Repository check skipped. Both Macs and GitHub need a current inventory.".into(),
        );
        return;
    };
    let slug = |s: &str| crate::context::slugify(s).replace('_', "-");
    let hosts: HashSet<_> = inv
        .hosts
        .iter()
        .filter(|h| h.complete && !h.projects.is_empty() && !h.name.trim().is_empty())
        .map(|h| h.name.trim().to_ascii_lowercase())
        .collect();
    let complete = hosts.len() >= 2 && inv.github.complete && !inv.github.active.is_empty();
    if !complete {
        report.warnings.push("Inventory incomplete. Missing folders cannot identify retired projects. Only explicit GitHub archives are considered.".into());
    }
    let local: HashSet<_> = inv
        .hosts
        .iter()
        .flat_map(|h| &h.projects)
        .map(|s| slug(s))
        .collect();
    let active: HashSet<_> = inv.github.active.iter().map(|s| slug(s)).collect();
    let archived: HashSet<_> = inv.github.archived.iter().map(|s| slug(s)).collect();
    for (ns, group) in groups {
        let Some(name) = ns.strip_prefix("project:").map(slug) else {
            continue;
        };
        if name.is_empty() || active.contains(&name) {
            continue;
        }
        let archived = archived.contains(&name);
        let Some(days) = age_days(&group[0].updated_at, now) else {
            continue;
        };
        if !archived && (!complete || days < 60 || local.contains(&name)) {
            continue;
        }
        let why = if archived {
            if local.contains(&name) {
                "GitHub archive with a local copy"
            } else {
                "GitHub archive"
            }
        } else {
            "No matching repository in either Mac inventory or accessible GitHub repositories"
        };
        let open = group.iter().filter(|r| r.open).count();
        report.findings.push(Finding::new("repository",&group[..group.len().min(3)],
            format!("{why}. {} current memories, {open} open or snoozed follow-ups. Last updated {days} days ago. Showing the latest examples.",group.len()),
            "Check for a rename, transfer or non-repository project. Preserve reusable decisions and outstanding work before considering archival."));
    }
}

#[derive(Default)]
struct Task {
    id: String,
    updated: String,
    due: Option<String>,
    reminder: Option<String>,
    deliveries: usize,
}

fn attention(conn: &Connection) -> Result<HashMap<String, Task>> {
    let mut stmt = conn.prepare(
        "WITH tasks AS MATERIALIZED (
           SELECT a.memory_id,a.id,a.updated_at,a.due_at,a.remind_at,
             MAX(julianday('now','-30 days'), julianday(a.updated_at), julianday(m.updated_at),
                 coalesce(julianday(a.due_at),0), coalesce(julianday(a.remind_at),0),
                 coalesce((SELECT MAX(julianday(p.created_at)) FROM memory_events p
                           WHERE p.memory_id=a.memory_id AND p.event_type IN
                           ('acted','acknowledged','snoozed','dismissed','resolution_candidate')),0)) AS since
             FROM attention_items a JOIN memories m ON m.id=a.memory_id WHERE a.status='open'
         )
         SELECT t.memory_id,t.id,t.updated_at,t.due_at,t.remind_at,COUNT(DISTINCT e.session_id)
           FROM tasks t LEFT JOIN memory_events e
             ON e.memory_id=t.memory_id AND e.event_type='surfaced' AND e.actor='resume:ack'
            AND e.reason IN ('overdue','reminder_due','waiting','project_session','dormant')
            AND julianday(e.created_at) BETWEEN t.since AND julianday('now')
           GROUP BY t.id",
    )?;
    Ok(stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                Task {
                    id: r.get(1)?,
                    updated: r.get(2)?,
                    due: r.get(3)?,
                    reminder: r.get(4)?,
                    deliveries: r.get(5)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(str::to_lowercase)
        .filter(|s| {
            s.len() >= 4
                && !matches!(
                    s.as_str(),
                    "this"
                        | "that"
                        | "with"
                        | "should"
                        | "from"
                        | "have"
                        | "will"
                        | "then"
                        | "into"
                        | "they"
                        | "when"
                        | "user"
                        | "after"
                        | "before"
                        | "current"
                        | "project"
                        | "workflow"
                        | "using"
                        | "must"
                        | "their"
                        | "been"
                        | "than"
                        | "only"
                        | "check"
                        | "confirm"
                        | "which"
                        | "were"
                        | "follow-up"
                        | "please"
                        | "system"
                        | "work"
                        | "need"
                        | "needs"
                )
        })
        .collect()
}

#[derive(Default)]
struct Signals<'a> {
    records: Vec<&'a Record>,
    by_term: HashMap<String, Vec<usize>>,
}

// Count shared terms only in records reached through the namespace's index.
// A match suggests where to look, never that the action was completed.
fn corroboration<'a>(record: &Record, candidates: &Signals<'a>, since: &str) -> Option<&'a Record> {
    let target = terms(&format!("{} {}", record.title, record.content));
    if target.len() < 3 {
        return None;
    }
    let mut counts = HashMap::new();
    for term in &target {
        if let Some(indices) = candidates.by_term.get(term) {
            for &i in indices {
                // The scan visits each namespace in descending update order.
                if candidates.records[i].updated_at.as_str() <= since {
                    break;
                }
                *counts.entry(i).or_insert(0usize) += 1;
            }
        }
    }
    counts
        .into_iter()
        .filter(|&(_, common)| common >= 3 && 100 * common >= 45 * target.len())
        // Preserve the previous tie-break in scan order.
        .max_by_key(|&(i, common)| (common, i))
        .map(|(i, _)| candidates.records[i])
}

fn signal_words(text: &str) -> String {
    format!(
        " {} ",
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    )
}

// A time clause may follow a completed action. Only index the claim itself,
// so a conditional instruction cannot borrow a marker from another sentence.
fn claim_terms(text: &str, words: &str, markers: &[String]) -> HashSet<String> {
    let matches = |claim: &str| markers.iter().any(|m| claim.contains(m));
    if !matches(words) {
        return HashSet::new();
    }
    let uncertain = |s: &str| {
        [
            " if ",
            " unless ",
            " whether ",
            " would have ",
            " could have ",
            " should have ",
            " might have ",
            " may have ",
        ]
        .iter()
        .any(|w| s.contains(w))
    };
    if !uncertain(words) && !words.contains(" when ") && !words.contains(" once ") {
        return terms(text);
    }
    let mut result = HashSet::new();
    // Keep wrapped instructions and versions such as "If v1.2 passes,"
    // in the same sentence as the action they qualify.
    let mut start = 0;
    for end in text
        .match_indices(['.', ';', '!'])
        .filter(|(i, mark)| *mark != "." || text[*i + 1..].starts_with(char::is_whitespace))
        .map(|(i, _)| i + 1)
        .chain(std::iter::once(text.len()))
    {
        let sentence = &text[start..end];
        start = end;
        let words = signal_words(sentence);
        if uncertain(&words) {
            continue;
        }
        let end = [" when ", " once "]
            .iter()
            .filter_map(|w| words.find(w))
            .min();
        let claim = end.map_or(words.as_str(), |i| &words[..=i]);
        if !matches(claim) {
            continue;
        }
        if end.is_some() {
            // Require an assertion of completion before the time clause.
            // Instructions such as "report as verified once ..." lack one.
            if !markers.iter().any(|marker| {
                claim.split_once(marker).is_some_and(|(before, _)| {
                    matches!(
                        before.split_whitespace().next_back(),
                        Some("was" | "were" | "been" | "had" | "we" | "they" | "i")
                    )
                })
            }) {
                continue;
            }
            result.extend(terms(claim));
        } else {
            result.extend(terms(sentence));
        }
    }
    result
}

fn signals<'a>(group: &[&'a Record], markers: &[&str]) -> Signals<'a> {
    let mut index = Signals::default();
    let markers: Vec<_> = markers.iter().map(|m| format!(" {} ", m.trim())).collect();
    for &r in group {
        if r.open || r.questioned || r.kind == "task" {
            continue;
        }
        // A question about completion is not evidence that it happened.
        let text = format!("{} {}", r.title, r.content).to_lowercase();
        if text.contains(['?', '？']) {
            continue;
        }
        let words = signal_words(&text);
        if [
            " not ",
            " never ",
            " pending ",
            " yet ",
            " unverified ",
            " unresolved ",
            " incomplete ",
            " hasn t ",
            " haven t ",
            " didn t ",
            " weren t ",
            " isn t ",
            " wasn t ",
            " still needs ",
            " should be ",
            " will be ",
            " must be ",
        ]
        .iter()
        .any(|w| words.contains(w))
        {
            continue;
        }
        let evidence = claim_terms(&text, &words, &markers);
        if !evidence.is_empty() {
            for term in evidence {
                index
                    .by_term
                    .entry(term)
                    .or_default()
                    .push(index.records.len());
            }
            index.records.push(r);
        }
    }
    index
}

#[test]
fn withhold_key_identifiers_but_not_place_names() {
    assert!(!sensitive("Asia Pacific support hours"));
    for prefix in ["ASIA", "AKIA"] {
        assert!(sensitive(&format!("Key={prefix}0000000000000000")));
    }
}

#[test]
fn disputed_evidence_cannot_corroborate_completion() {
    let mut r = Record {
        content: "Copper invoice reconciliation verified".into(),
        ..Default::default()
    };
    assert_eq!(signals(&[&r], &["verified"]).records.len(), 1);
    r.content = "When copper invoice reconciliation is completed, notify finance".into();
    assert!(signals(&[&r], &["completed"]).records.is_empty());
    r.content = "Has copper invoice reconciliation shipped?".into();
    assert!(signals(&[&r], &["shipped"]).records.is_empty());
    r.content = "We haven't deployed copper invoice reconciliation".into();
    assert!(signals(&[&r], &["deployed"]).records.is_empty());
    r.content = "Copper invoice reconciliation verified".into();
    r.questioned = true;
    assert!(signals(&[&r], &["verified"]).records.is_empty());
}

fn follow_ups(
    group: &[&Record],
    tasks: &HashMap<String, Task>,
    now: time::OffsetDateTime,
    report: &mut Report,
) {
    if !group.iter().any(|r| r.open) {
        return;
    }
    let evidence = signals(
        group,
        &[
            "completed",
            "resolved",
            "shipped",
            "deployed",
            "verified",
            "implemented",
            "cancelled",
            "abandoned",
            "no longer needed",
            "fixed",
            "closed",
            "superseded",
        ],
    );
    for &r in group {
        let Some(task) = tasks.get(&r.id) else {
            continue;
        };
        if [task.due.as_ref(), task.reminder.as_ref()]
            .into_iter()
            .flatten()
            .any(|date| {
                time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc3339)
                    .map_or(true, |when| when > now)
            })
        {
            continue;
        }
        let Some(days) = age_days(task.updated.as_str().max(&r.updated_at), now) else {
            continue;
        };
        let later = corroboration(r, &evidence, task.updated.as_str().max(&r.updated_at));
        let repeated = task.deliveries >= 3;
        if days < 30 && later.is_none() && !repeated {
            continue;
        }
        let mut records = vec![r];
        let next = if let Some(other) = later {
            records.push(other);
            "Compare the later activity with the original commitment. Resolve only with confirmed evidence or cancel if explicitly abandoned."
        } else {
            "Confirm whether this is still outstanding. Keep it open unless completion or cancellation is verified."
        };
        let mut finding = Finding::new(
            "follow_up",
            &records,
            format!(
                "Follow-up {} has been open without an update for {days} days. {}",
                task.id,
                if later.is_some() {
                    "Related later activity may change its status."
                } else {
                    "No matching resolution found."
                }
            ),
            next,
        );
        if repeated {
            finding.reason.push_str(&format!(
                " Shown in {} sessions in the past 30 days without a recorded response. Consider rescheduling.",
                task.deliveries
            ));
            for record in &mut finding.records {
                record.provider_eligible = false;
            }
        }
        report.findings.push(finding);
    }
}

fn stale_workflows(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT m.id FROM memory_events e JOIN memories m ON m.id=e.memory_id
        WHERE e.event_type='feedback' AND e.reason='stale' AND {}",
        crate::knowledge::FEEDBACK_FOR_REVISION
    ))?;
    Ok(stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn workflows(stale: &HashSet<String>, groups: &BTreeMap<&str, Vec<&Record>>, report: &mut Report) {
    for group in groups.values() {
        let replacements = signals(
            group,
            &[
                "replaced by",
                "replaces ",
                "replacing ",
                "instead of",
                "migrated to",
                "switched to",
                "retired",
                "deprecated",
                "no longer",
                "now uses",
                "superseded",
                "stop using",
                "removed the",
            ],
        );
        for &r in group {
            if r.open || r.kind == "task" {
                continue;
            }
            let lower = format!("{} {}", r.title, r.content).to_lowercase();
            if r.kind != "process"
                && ![
                    "workflow",
                    "always ",
                    "must ",
                    "use ",
                    "run ",
                    "command",
                    "script",
                    "hook ",
                    "pipeline",
                    "deploy ",
                    "scheduled ",
                    "automation",
                ]
                .iter()
                .any(|s| lower.contains(s))
            {
                continue;
            }
            let mut records = vec![r];
            let reason = if let Some(new) = corroboration(r, &replacements, &r.updated_at) {
                records.push(new);
                "Later change mentions the same procedure. It may replace part of this instruction."
            } else if stale.contains(&r.id) {
                "This revision has been marked stale."
            } else {
                continue;
            };
            report.findings.push(Finding::new("workflow",&records,reason.into(),
                "Check the current procedure against the source. Link a confirmed replacement and keep historical decisions accessible."));
        }
    }
}
