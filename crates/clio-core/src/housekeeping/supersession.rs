//! Flag possible changes of state for review. A match never retires the earlier
//! memory or changes the cited project summary.
use super::{Finding, Record, Report, terms};
use crate::consolidate::{CONSOLIDATED_SOURCE, ConsolidationDoc};
use crate::error::Result;
use crate::repository::is_identifier;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

struct Subject<'a> {
    row: &'a Record,
    at: OffsetDateTime,
    words: HashSet<String>,
    identifiers: HashSet<String>,
    outcome: bool,
    closed: bool,
    reversal: bool,
    problem: bool,
}

fn subject(row: &Record) -> Option<Subject<'_>> {
    if row.skip_supersession
        || row.open
        || !matches!(
            row.kind.as_str(),
            "fact" | "observation" | "note" | "decision" | "process"
        )
    {
        return None;
    }
    let at = OffsetDateTime::parse(&row.updated_at, &Rfc3339).ok()?;
    let text = format!("{} {}", row.title, row.content).to_lowercase();
    let mut reversal = false;
    let mut completed = false;
    let mut closed = false;
    let mut problem = false;
    let mut tentative = text.contains('?');
    let mut identifiers = HashSet::new();
    let mut words = terms(&text);
    // Require a statement of outcome. Plans and mixed results cannot establish
    // that an older problem has gone away. Keep these markers out of the score.
    for word in text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '#' | '-' | '_')) {
        match word {
            "blocked" | "fails" | "failed" | "failing" | "unresolved" | "pending"
            | "outstanding" | "overdue" => {
                problem = true;
                tentative = true;
            }
            "broken" | "bug" | "failure" | "error" | "missing" | "crashes" | "regression"
            | "incorrectly" | "leaks" => problem = true,
            "reverted" | "reversed" | "reinstated" | "superseded" | "replaced" | "rescinded"
            | "overturned" => reversal = true,
            "merged" | "closed" => closed = true,
            "fixed" | "corrected" | "resolved" | "repaired" | "completed" | "restored" => {
                completed = true
            }
            "not" | "never" | "no" | "cannot" | "isn" | "wasn" | "hasn" | "haven" | "didn"
            | "weren" | "doesn" | "won" | "if" | "unless" | "might" | "may" | "could" | "will"
            | "must" | "should" | "planned" | "proposed" | "possibly" | "partially" | "partial"
            | "unverified" | "unconfirmed" | "awaiting" | "yet" | "still" | "would" | "needs"
            | "attempted" | "unfixed" | "incomplete" | "unreleased" | "but" | "remains" => {
                tentative = true
            }
            "issue" | "update" | "status" | "release" | "tests" | "deployment" | "build"
            | "requires" | "require" | "required" | "always" | "pull" | "request" => {}
            "live" | "production" | "staging" | "sandbox" | "local" => {
                identifiers.insert(word.to_owned());
            }
            word if is_identifier(word)
                || (!word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()))
                || word
                    .strip_prefix('#')
                    .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())) =>
            {
                identifiers.insert(word.to_owned());
            }
            _ => continue,
        }
        words.remove(word.trim_start_matches('#'));
    }
    let outcome = completed || closed || reversal;
    // A defect can be the direct object of its own fix. Do not waive
    // the mixed-outcome guard for a separate symptom elsewhere in the note.
    if completed && problem {
        let mut terms = text.split_whitespace().peekable();
        let mut named = false;
        let mut unresolved = false;
        while let Some(word) = terms.next() {
            match word.trim_matches(|c: char| !c.is_alphanumeric()) {
                "regression" | "error" | "bug" | "failure" => {
                    if !word.ends_with(['.', ';', '!', ','])
                        && matches!(
                            terms.peek().map(|s| s.trim_end_matches(['.', '!'])),
                            Some("fixed" | "corrected" | "resolved" | "repaired")
                        )
                    {
                        named = true;
                    } else {
                        unresolved = true;
                    }
                }
                "broken" | "missing" | "crashes" | "incorrectly" | "leaks" => unresolved = true,
                _ => {}
            }
        }
        if named && !unresolved {
            problem = false;
        }
    }
    // Do not infer a fix from a separate sentence or from a report that
    // still describes a failure in another component.
    if outcome && (tentative || problem) {
        return None;
    }
    if outcome {
        let mut subject_words = HashSet::new();
        for clause in row.content.to_lowercase().split(['.', ';', '!', '\n', ',']) {
            if clause.split(|c: char| !c.is_alphanumeric()).any(|w| {
                matches!(
                    w,
                    "fixed"
                        | "corrected"
                        | "resolved"
                        | "repaired"
                        | "completed"
                        | "restored"
                        | "merged"
                        | "closed"
                        | "reverted"
                        | "reversed"
                        | "reinstated"
                        | "superseded"
                        | "replaced"
                        | "rescinded"
                        | "overturned"
                )
            }) {
                subject_words.extend(terms(clause));
            }
        }
        if subject_words.is_empty() && !closed {
            return None;
        }
        words.retain(|word| subject_words.contains(word));
    }
    if !outcome && !problem && !matches!(row.kind.as_str(), "decision" | "process") {
        return None;
    }
    Some(Subject {
        row,
        at,
        words,
        identifiers,
        outcome,
        closed,
        reversal,
        problem,
    })
}

// Index at most 64 outcomes per word. A word that common cannot establish a
// specific match, but another, more distinctive word can still find the pair.
fn matches<'a>(group: &[&'a Record], disputed: &HashSet<&str>) -> Vec<(&'a Record, &'a Record)> {
    const LIMIT: usize = 64;
    let rows: Vec<_> = group
        .iter()
        .filter(|r| !disputed.contains(r.id.as_str()))
        .filter_map(|r| subject(r))
        .collect();
    let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, new) in rows.iter().enumerate().filter(|(_, r)| r.outcome) {
        for word in new.words.iter().chain(&new.identifiers) {
            let hits = index.entry(word).or_default();
            if hits.len() <= LIMIT {
                hits.push(i);
            }
        }
    }
    let mut pairs = Vec::new();
    for old in rows.iter().filter(|r| !r.outcome) {
        let mut shared = HashSet::new();
        for word in old.words.iter().chain(&old.identifiers) {
            if let Some(hits) = index.get(word.as_str()).filter(|list| list.len() <= LIMIT) {
                shared.extend(hits.iter().copied());
            }
        }
        let best = shared
            .into_iter()
            .filter_map(|i| {
                let new = &rows[i];
                if new.at <= old.at
                    || (!old.problem && !new.reversal)
                    || old.identifiers != new.identifiers
                {
                    return None;
                }
                let common = old.words.intersection(&new.words).count();
                let specific = old
                    .identifiers
                    .iter()
                    .any(|id| id.starts_with('#') || is_identifier(id));
                let enough = if specific {
                    // A bare PR status can stand on its own exact number.
                    (new.closed
                        && old.words.is_empty()
                        && new.words.is_empty()
                        && old.identifiers.len() == 1
                        && old.identifiers.iter().all(|id| id.starts_with('#')))
                        || (common >= 2 && 2 * common >= old.words.len().min(new.words.len()))
                } else {
                    common >= 3 && 3 * common >= 2 * old.words.len().max(new.words.len())
                };
                enough.then_some((new.at, new.reversal, common, i))
            })
            .max();
        if let Some((_, reversed, _, i)) = best
            && !(old.problem && reversed)
        {
            pairs.push((old.row, rows[i].row));
        }
    }
    pairs
}

// Only the exact structured citation can associate a summary with a finding.
// The summary can contain unrelated sensitive material, so omit its prose.
pub(super) fn summaries(
    conn: &Connection,
    now: &str,
) -> Result<HashMap<String, (Record, HashSet<String>)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT m.namespace,m.id,m.updated_at,m.importance,
                CASE WHEN json_valid(m.metadata_json) THEN json_extract(m.metadata_json,'$.citations') END
         FROM memories m WHERE m.source=?1 AND m.archived_at IS NULL
         AND (m.valid_from IS NULL OR julianday(m.valid_from)<=julianday(?2))
         AND (m.valid_until IS NULL OR julianday(m.valid_until)>julianday(?2)) {}",
         crate::knowledge::CURRENT_SQL))?;
    let mut result = HashMap::new();
    let mut rows = stmt.query([CONSOLIDATED_SOURCE, now])?;
    while let Some(row) = rows.next()? {
        let Some(json) = row.get_ref(4)?.as_str().ok() else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<ConsolidationDoc>(json) else {
            continue;
        };
        let cited = doc
            .sections
            .into_iter()
            .flat_map(|s| s.statements)
            .flat_map(|s| s.cites)
            .collect();
        let summary = Record {
            namespace: row.get(0)?,
            id: row.get(1)?,
            updated_at: row.get(2)?,
            importance: row.get(3)?,
            source: CONSOLIDATED_SOURCE.into(),
            kind: "summary".into(),
            title: "Project summary".into(),
            ..Default::default()
        };
        result.insert(summary.namespace.clone(), (summary, cited));
    }
    Ok(result)
}

pub(super) fn scan(
    summaries: &HashMap<String, (Record, HashSet<String>)>,
    groups: &BTreeMap<&str, Vec<&Record>>,
    report: &mut Report,
) {
    let disputed = report
        .findings
        .iter()
        .filter(|f| f.category == "contradiction")
        .flat_map(|f| f.records.iter().map(|r| r.id.as_str()))
        .collect();
    let mut additions = Vec::new();
    let mut changed = HashSet::new();
    for (ns, group) in groups {
        if ns
            .strip_prefix("project:")
            .is_none_or(|s| s.trim().is_empty())
        {
            continue;
        }
        for (old, new) in matches(group, &disputed) {
            let mut records = vec![old, new];
            if let Some((summary, _)) = summaries
                .get(*ns)
                .filter(|(_, cites)| cites.contains(&old.id))
            {
                records.push(summary);
            }
            let proposal = if records.len() == 3 {
                "Check both sources and the passage citing the earlier memory. Preserve the history and correct only confirmed stale guidance."
            } else {
                "Check dates and scope against the source. Link a replacement only if confirmed and keep the earlier history."
            };
            changed.insert((old.id.as_str(), new.id.as_str()));
            additions.push(Finding::new(
                "supersession",
                &records,
                "A later fix, completion or reversal may change the earlier account.".into(),
                proposal,
            ));
        }
    }
    // An observation followed by its resolution is not a duplicate.
    report.findings.retain(|f| {
        if let [a, b] = f.records.as_slice() {
            let pair = (a.id.as_str(), b.id.as_str());
            if matches!(f.category.as_str(), "duplicate" | "workflow") {
                return !changed.contains(&pair) && !changed.contains(&(pair.1, pair.0));
            }
        }
        true
    });
    report.findings.extend(additions);
}
