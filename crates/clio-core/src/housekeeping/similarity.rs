//! Read-only comparisons. Similar wording never establishes which claim is true.
use super::{Finding, Record};
use crate::error::Result;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Keep the positions of the negated predicates in the normalised subject.
/// "Disable A and enable B" differs from "Enable A and disable B".
fn policy(text: &str) -> (String, Vec<usize>) {
    let text = text.to_lowercase().replace('’', "'");
    let words = text
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '-' | '_' | '#' | '.'))
        .flat_map(|w| {
            let w = w.trim_matches('.');
            if decimal(w) {
                vec![w]
            } else {
                w.split('.').filter(|s| !s.is_empty()).collect()
            }
        });
    let mut negative = Vec::new();
    let mut negate_next = false;
    let mut subject = Vec::new();
    for word in words {
        let (term, inverse) = match word {
            "do" | "does" | "must" | "should" | "always" | "can" | "may" | "an" | "the" | "a" => {
                continue;
            }
            "no" | "not" | "never" | "cannot" | "don't" | "doesn't" | "mustn't" | "shouldn't"
            | "can't" => {
                negate_next = !negate_next;
                continue;
            }
            "disallow" | "deny" | "forbid" | "avoid" => ("allow", true),
            "forbidden" | "prohibited" | "disallowed" | "denied" => ("allowed", true),
            "disable" => ("enable", true),
            "disabled" => ("enabled", true),
            "false" => ("true", true),
            "optional" => ("required", true),
            _ => (word, false),
        };
        if negate_next ^ inverse {
            negative.push(subject.len());
        }
        negate_next = false;
        subject.push(term);
    }
    (subject.join(" "), negative)
}

fn decimal(value: &str) -> bool {
    value.split_once('.').is_some_and(|(a, b)| {
        [a, b]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
    })
}

/// Abstract a value only when the preceding words identify it as a limit.
/// Ticket numbers, dates and other identifiers remain part of the subject.
fn limit_templates(subject: &str) -> impl Iterator<Item = (&str, &str)> {
    // Normalised subjects use single spaces. Borrow both sides of each
    // value so a compound rule only needs one copy of its full text.
    let mut offset = 0;
    let mut expect_value = false;
    subject.split(' ').filter_map(move |word| {
        let start = offset;
        offset += word.len() + 1;
        match word {
            "limit" | "maximum" | "minimum" | "timeout" | "expires" | "retention" | "threshold" => {
                expect_value = true;
            }
            "of" | "is" | "be" | "set" | "to" | "at" | "in" | "after" => {}
            value
                if expect_value
                    && (decimal(value) || value.bytes().all(|c| c.is_ascii_digit())) =>
            {
                expect_value = false;
                return Some((&subject[..start], &subject[start + value.len()..]));
            }
            _ => expect_value = false,
        }
        None
    })
}

fn numbers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
}

// A dense dispute can generate quadratically many pairs. Retain a bounded
// sample but exclude every disputed record from duplicate proposals.
pub(super) const MAX_CONFLICTS: usize = 1000;

pub(super) fn limit_warning() -> String {
    format!(
        "Only {MAX_CONFLICTS} contradiction pairs are shown. Other disputed records still cannot be proposed as duplicates."
    )
}

enum Conflict {
    Link,
    Inferred(&'static str),
}

#[derive(Default)]
struct Conflicts {
    pairs: BTreeMap<(usize, usize), Conflict>,
    blocked: HashSet<usize>,
    omitted: bool,
}

impl Conflicts {
    fn record(&mut self, (a, b): (usize, usize), reason: Conflict) {
        self.blocked.extend([a, b]);
        if self.pairs.len() < MAX_CONFLICTS {
            self.pairs.entry((a, b)).or_insert(reason);
        } else if !self.omitted && !self.pairs.contains_key(&(a, b)) {
            self.omitted = true;
        }
    }
}

/// Structured or explicit conflicts take precedence over any similarity score.
fn contradictions(
    conn: &Connection,
    rows: &[Record],
    ids: &HashMap<&str, usize>,
) -> Result<Conflicts> {
    let mut pairs = Conflicts::default();
    let mut links = conn.prepare(
        "SELECT from_memory_id, to_memory_id FROM json_each(?1) i CROSS JOIN memory_links l
         ON l.from_memory_id=i.value WHERE relationship = 'contradicts'
         ORDER BY l.from_memory_id, l.to_memory_id",
    )?;
    let mut links = links.query([serde_json::to_string(&ids.keys().collect::<Vec<_>>())?])?;
    while let Some(link) = links.next()? {
        if let (Some(&a), Some(&b)) = (
            ids.get(link.get::<_, String>(0)?.as_str()),
            ids.get(link.get::<_, String>(1)?.as_str()),
        ) {
            if a != b && rows[a].namespace != rows[b].namespace {
                // Keep cross-project evidence out of the scoped findings.
                pairs.blocked.extend([a, b]);
            } else if a != b {
                pairs.record((a.min(b), a.max(b)), Conflict::Link);
            }
        }
    }
    let policies: Vec<_> = rows.iter().map(|row| policy(&row.content)).collect();
    let mut subjects = HashMap::new();
    let mut limits = HashMap::new();
    let mut disputed = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let (subject, negative) = &policies[i];
        if subject.split_whitespace().count() < 2 {
            continue;
        }
        if negative.is_empty() {
            for template in limit_templates(subject) {
                let j = *limits.entry((&row.namespace, template)).or_insert(i);
                if j != i && numbers(&rows[j].content).ne(numbers(&row.content)) {
                    disputed.insert(j);
                    pairs.record(
                        (j, i),
                        Conflict::Inferred("The same limit appears with different values."),
                    );
                }
            }
        }
        let (j, previous) = subjects
            .entry((&row.namespace, subject))
            .or_insert((i, negative));
        if *previous != negative {
            disputed.insert(*j);
            pairs.record(
                (*j, i),
                Conflict::Inferred("The same statement has opposing instructions or polarity."),
            );
        }
    }
    // A representative stands in for all matching copies, including those
    // seen before the conflict. Avoid generating every possible pair.
    if !disputed.is_empty() {
        for (i, row) in rows.iter().enumerate() {
            let subject = &policies[i].0;
            if subjects
                .get(&(&row.namespace, subject))
                .is_some_and(|(j, _)| disputed.contains(j))
                || limit_templates(subject).any(|key| {
                    limits
                        .get(&(&row.namespace, key))
                        .is_some_and(|j| disputed.contains(j))
                })
            {
                pairs.blocked.insert(i);
            }
        }
    }
    Ok(pairs)
}

fn normalise(blob: &[u8]) -> Option<Vec<f32>> {
    let mut values: Vec<_> = blob
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let norm = values.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    for v in &mut values {
        *v /= norm;
    }
    Some(values)
}

/// For unit vectors squared distance is twice (1 - cosine). Stop as soon
/// as even a perfect match in the remaining dimensions could not qualify.
fn cosine_above(a: &[f32], b: &[f32], threshold: f32) -> Option<f32> {
    let mut distance = 0.0;
    for (left, right) in a.chunks(16).zip(b.chunks(16)) {
        distance += left
            .iter()
            .zip(right)
            .map(|(x, y)| (x - y) * (x - y))
            .sum::<f32>();
        if distance > 2.0 * (1.0 - threshold) {
            return None;
        }
    }
    Some(1.0 - distance / 2.0)
}

// In a paraphrase, extra words can shift the position of a predicate.
// Only compare positions when the normalised words agree exactly.
fn polarity_differs(left: &(String, Vec<usize>), right: &(String, Vec<usize>)) -> bool {
    left.1.is_empty() != right.1.is_empty() || (left.0 == right.0 && left.1 != right.1)
}

fn compatible(a: &Record, b: &Record) -> bool {
    [(&a.content, &b.content), (&a.title, &b.title)]
        .iter()
        .all(|(x, y)| {
            x == y
                || (numbers(x).eq(numbers(y))
                    && crate::capture::review_reason(x, y) != "possible_conflict"
                    && crate::capture::review_reason(y, x) != "possible_conflict"
                    && !polarity_differs(&policy(x), &policy(y)))
        })
}

/// High cosine alone also retrieves accounts of different events. Only
/// suggest a conflict when the polarity changes on a closely shared topic.
fn opposite(a: &str, b: &str) -> bool {
    let left = policy(a);
    let right = policy(b);
    if !polarity_differs(&left, &right) || numbers(a).ne(numbers(b)) {
        return false;
    }
    let x: HashSet<_> = left.0.split_whitespace().collect();
    let y: HashSet<_> = right.0.split_whitespace().collect();
    let common = x.intersection(&y).count();
    common >= 4 && 5 * common >= 4 * x.len().max(y.len())
}

// Use the signs of eight disjoint sets of ten components to find candidates.
// Any matching set qualifies. Short vectors reuse components. Cosine distance
// still decides every proposed match, never the sign pattern alone.
const BANDS: usize = 8;
const PER_BAND: usize = 16;
const CANDIDATE_LIMIT: usize = BANDS * PER_BAND;

fn signatures(v: &[f32]) -> impl Iterator<Item = (usize, u16)> + '_ {
    (0..BANDS).map(move |band| {
        let signs = (0..10).fold(0u16, |bits, bit| {
            (bits << 1) | u16::from(v[(band + bit * BANDS) % v.len()].is_sign_negative())
        });
        (band, signs)
    })
}

type Candidate<'a> = (usize, &'a [f32], bool);

#[derive(Default)]
struct Space<'a> {
    seen: Vec<Candidate<'a>>,
    buckets: HashMap<(usize, u16), Vec<usize>>,
}

impl<'a> Space<'a> {
    fn shortlist(&self, v: &[f32]) -> Vec<Candidate<'a>> {
        let mut positions = Vec::with_capacity(CANDIDATE_LIMIT);
        for signature in signatures(v) {
            if let Some(bucket) = self.buckets.get(&signature) {
                // Retain both the highest-priority anchors and later records
                // that may be the only evidence of a contradiction.
                positions.extend(bucket.iter().take(PER_BAND / 2).copied());
                positions.extend(bucket.iter().rev().take(PER_BAND / 2).copied());
            }
        }
        positions.sort_unstable();
        positions.dedup();
        positions.into_iter().map(|p| self.seen[p]).collect()
    }

    fn add(&mut self, candidate: Candidate<'a>, deep: bool) {
        if !deep {
            for key in signatures(candidate.1) {
                self.buckets.entry(key).or_default().push(self.seen.len());
            }
        }
        self.seen.push(candidate);
    }
}

pub(super) fn scan(
    conn: &Connection,
    rows: &[Record],
    deep: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<Finding>> {
    let ids: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.as_str(), i))
        .collect();
    let mut conflicts = contradictions(conn, rows, &ids)?;
    let mut duplicates = Vec::new();

    let mut vectors = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT memory_id, model, embedding FROM json_each(?1) i CROSS JOIN memory_embeddings e ON e.memory_id=i.value
         WHERE typeof(model) = 'text' AND trim(model) != '' AND typeof(embedding) = 'blob'
           AND dimensions > 0 AND typeof(dimensions) = 'integer' AND length(embedding) = dimensions * 4"
    )?;
    let mut embeddings = stmt.query([serde_json::to_string(&ids.keys().collect::<Vec<_>>())?])?;
    while let Some(row) = embeddings.next()? {
        if let Some(&i) = ids.get(row.get::<_, String>(0)?.as_str()) {
            if let Some(v) = normalise(&row.get::<_, Vec<u8>>(2)?) {
                vectors.insert(i, (row.get::<_, String>(1)?, v));
            }
        }
    }

    // A matched vector can still be the only evidence of a conflict. Only
    // keepers can anchor duplicate proposals, so A~B and B~C never imply A~C.
    let mut order: Vec<_> = (0..rows.len())
        .filter(|i| {
            !rows[*i].open && rows[*i].kind != "task" && !rows[*i].content.trim().is_empty()
        })
        .collect();
    order.sort_by_key(|&i| {
        std::cmp::Reverse((rows[i].importance, &rows[i].updated_at, &rows[i].id))
    });
    // Index every distinct wording before semantic matches can eliminate
    // representatives. An unembedded copy still has its exact counterpart.
    let mut exact: HashMap<_, Vec<usize>> = HashMap::new();
    let mut exact_copies = HashSet::new();
    for &i in &order {
        let row = &rows[i];
        if row.questioned || conflicts.blocked.contains(&i) {
            continue;
        }
        let key = (
            &row.namespace,
            row.content.trim(),
            numbers(&row.title).collect::<Vec<_>>(),
        );
        let keepers = exact.entry(key).or_default();
        if let Some(&j) = keepers.iter().find(|&&j| compatible(&rows[j], row)) {
            duplicates.push((
                j,
                i,
                "Identical wording within the same namespace.".to_string(),
            ));
            exact_copies.insert(i);
        } else {
            keepers.push(i);
        }
    }
    let mut spaces: HashMap<_, Space<'_>> = HashMap::new();
    let mut limited = false;
    for i in order {
        let row = &rows[i];
        if let Some((model, v)) = vectors.get(&i) {
            let space = spaces.entry((&row.namespace, model, v.len())).or_default();
            let shortlist;
            let candidates = if !deep && space.seen.len() > CANDIDATE_LIMIT {
                limited = true;
                shortlist = space.shortlist(v);
                &shortlist
            } else {
                &space.seen
            };
            let eligible =
                !row.questioned && !conflicts.blocked.contains(&i) && !exact_copies.contains(&i);
            let mut matched = None;
            let mut best = 0.0;
            for &(j, other, keeper) in candidates {
                if rows[j].content == row.content {
                    continue;
                }
                let cross_kind = rows[j].kind != row.kind;
                let threshold = if !deep || cross_kind { 0.95 } else { 0.91 };
                let Some(score) = cosine_above(v, other, threshold) else {
                    continue;
                };
                if opposite(&row.content, &rows[j].content) {
                    conflicts.record(
                        (i.min(j), i.max(j)),
                        Conflict::Inferred(
                            "Closely matching statements differ in their instructions or polarity.",
                        ),
                    );
                } else if eligible
                    && keeper
                    && score > best
                    && (!cross_kind || deep)
                    && compatible(&rows[j], row)
                {
                    best = score;
                    let reason = format!(
                        "Same namespace and model, with a cosine similarity of {score:.3}."
                    );
                    matched = Some((j, reason));
                }
            }
            space.add((i, v, eligible && matched.is_none()), deep);
            if let Some((j, reason)) = matched {
                duplicates.push((j, i, reason));
            }
        }
    }
    if limited {
        warnings.push(format!(
            "Similarity checks compared at most {CANDIDATE_LIMIT} candidates per memory. A quarterly or historical preview checks every eligible vector pair."
        ));
    }

    // A later comparison can uncover a conflict involving an earlier match.
    let mut findings = Vec::new();
    if conflicts.omitted {
        warnings.push(limit_warning());
    }
    let blocked = conflicts.blocked;
    for ((a, b), reason) in conflicts.pairs {
        let mut finding = Finding::new(
            "contradiction",
            &[&rows[a], &rows[b]],
            match reason {
                Conflict::Link => "The records have an explicit contradiction link.",
                Conflict::Inferred(text) => text,
            }
            .into(),
            "Check both sources and their scope. Keep both until a correction is confirmed.",
        );
        finding.explicit_contradiction = matches!(reason, Conflict::Link);
        findings.push(finding);
    }
    for (j, i, reason) in duplicates {
        if !blocked.contains(&j) && !blocked.contains(&i) {
            let row = &rows[i];
            let proposal = if row.kind == rows[j].kind {
                "Compare the sources. If equivalent, retain the first record and preserve both histories."
            } else {
                "Check whether these different kinds serve distinct purposes before combining anything."
            };
            findings.push(Finding::new(
                "duplicate",
                &[&rows[j], row],
                reason,
                proposal,
            ));
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, embeddings::store_embedding};

    #[test]
    fn decimal_limits_and_numbered_titles_are_distinct() {
        let (conn, mut rows) = sample(&[
            "Timeout is 0.5 seconds.",
            "Timeout is 0.8 seconds.",
            "same",
            "same",
            "same",
        ]);
        rows[2].title = "Release 1".into();
        rows[3].title = "Release 2".into();
        rows[4].title = "Release 1".into();
        let results = scan(&conn, &rows, false, &mut vec![]).unwrap();
        assert_eq!(
            results
                .iter()
                .filter(|f| f.category == "contradiction")
                .count(),
            1
        );
        let dup: Vec<_> = results
            .iter()
            .filter(|f| f.category == "duplicate")
            .collect();
        assert_eq!(dup.len(), 1);
        assert!(dup[0].records.iter().all(|r| r.title == "Release 1"));
    }

    fn sample(bodies: &[&str]) -> (Connection, Vec<Record>) {
        let conn = db::open_in_memory().unwrap();
        let rows = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| {
                let id = format!("m{i}");
                conn.execute(
                    "INSERT INTO memories (id,namespace,kind,content,created_at,updated_at)
                 VALUES (?1,'project:one','fact',?2,datetime('now'),datetime('now'))",
                    rusqlite::params![id, body],
                )
                .unwrap();
                Record {
                    id,
                    namespace: "project:one".into(),
                    kind: "fact".into(),
                    content: body.to_string(),
                    importance: 3,
                    ..Default::default()
                }
            })
            .collect();
        (conn, rows)
    }

    #[test]
    fn disputed_copies_do_not_become_keepers() {
        for (instruction, opposite) in [
            ("Enable exports", "Disable exports"),
            ("Timeout is 30", "Timeout is 40"),
        ] {
            let (db, mut rows) = sample(&[instruction, instruction, opposite, instruction]);
            rows[1].importance = 5;
            let findings = scan(&db, &rows, true, &mut vec![]).unwrap();
            assert!(!findings.is_empty());
            assert!(findings.iter().all(|f| f.category == "contradiction"));
        }
    }

    #[test]
    fn cross_project_disputes_block_both_ends_without_revealing_either() {
        let (db, mut rows) = sample(&["Shared fact"; 4]);
        rows[2].namespace = "project:two".into();
        rows[3].namespace = "project:two".into();
        db.execute(
            "INSERT INTO memory_links(from_memory_id,to_memory_id,relationship,created_at)
            VALUES ('m0','m2','contradicts',datetime('now'))",
            [],
        )
        .unwrap();
        assert!(scan(&db, &rows, true, &mut vec![]).unwrap().is_empty());
    }

    #[test]
    fn a_questioned_copy_cannot_outrank_current_evidence() {
        let (db, mut rows) = sample(&["Shared fact"; 3]);
        rows[1].questioned = true;
        rows[1].importance = 5;
        let findings = scan(&db, &rows, true, &mut vec![]).unwrap();
        assert_eq!(findings.len(), 1);
        assert!(findings[0].records.iter().all(|r| r.id != "m1"));
    }

    #[test]
    fn protects_tasks_and_limits_exact_matches_to_the_same_namespace() {
        let (conn, mut rows) = sample(&["Always sign new releases."; 5]);
        rows[1].importance = 4;
        rows[2].namespace = "project:two".into();
        rows[3].open = true;
        rows[4].kind = "task".into();
        conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "duplicate");
        assert_eq!(found[0].records[0].id, "m1");
        assert_eq!(found[0].records[1].id, "m0");
    }

    #[test]
    fn an_incompatible_title_does_not_mask_later_exact_matches() {
        let (conn, mut rows) = sample(&["Use the signed artefact."; 3]);
        rows[0].importance = 5;
        rows[0].title = "Release 1".into();
        rows[1].importance = 4;
        rows[1].title = "Release 2".into();
        rows[2].title = "Release 2".into();
        let found = scan(&conn, &rows, false, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "duplicate");
        assert_eq!(found[0].records[0].id, "m1");
        assert_eq!(found[0].records[1].id, "m2");
    }

    #[test]
    fn exact_copies_survive_an_earlier_semantic_match_without_inferring_a_chain() {
        let (conn, mut rows) = sample(&[
            "Backups must be encrypted.",
            "Encrypt all backup files.",
            "Encrypt all backup files.",
        ]);
        rows[0].importance = 5;
        rows[1].importance = 4;
        for row in &rows[..2] {
            store_embedding(&conn, &row.id, "same", 2, &[1., 0.]).unwrap();
        }
        for deep in [false, true] {
            let found = scan(&conn, &rows, deep, &mut vec![]).unwrap();
            assert_eq!(found.len(), 2);
            assert_eq!(found[0].records[0].id, "m1");
            assert_eq!(found[0].records[1].id, "m2");
            assert!(found[0].reason.starts_with("Identical"));
            assert_eq!(found[1].records[0].id, "m0");
            assert_eq!(found[1].records[1].id, "m1");
        }
    }

    #[test]
    fn shortlist_is_bounded_even_for_dense_buckets() {
        let mut space = Space::default();
        let mut vectors = Vec::new();
        for band in 0..BANDS {
            let mut v = [-1.0; 80];
            for bit in 0..10 {
                v[band + BANDS * bit] = 1.0;
            }
            vectors.push(v);
        }
        for i in 0..10_000 {
            space.add((i, &vectors[i % BANDS], false), false);
        }
        let candidates = space.shortlist(&[1.; 80]);
        assert_eq!(candidates.len(), CANDIDATE_LIMIT);
        assert_eq!(candidates[0].0, 0);
        assert_eq!(candidates.last().unwrap().0, 9_999);
    }

    #[test]
    fn shallow_scan_warns_at_the_cap_and_keeps_matched_vectors_for_conflicts() {
        let mut bodies = vec!["An unrelated statement."; CANDIDATE_LIMIT + 3];
        bodies[0] = "Allow automatic production deployment during business hours.";
        bodies[1] = bodies[0];
        *bodies.last_mut().unwrap() =
            "Never allow automatic production deployment during normal business hours.";
        let (conn, mut rows) = sample(&bodies);
        rows[0].importance = 5;
        rows[1].importance = 4;
        rows.last_mut().unwrap().importance = 2;
        for (i, row) in rows.iter().enumerate().skip(1) {
            let vector = if i == 1 || i == rows.len() - 1 {
                [1., 0.]
            } else {
                [0., 1.]
            };
            store_embedding(&conn, &row.id, "same", 2, &vector).unwrap();
        }
        for deep in [false, true] {
            let mut warnings = Vec::new();
            let found = scan(&conn, &rows, deep, &mut warnings).unwrap();
            assert_eq!(warnings.len(), usize::from(!deep));
            assert!(found.iter().any(|f| f.category == "contradiction"
                && f.records[0].id == "m1"
                && f.records[1].id == rows.last().unwrap().id));
            assert!(
                found
                    .iter()
                    .all(|f| f.category != "duplicate" || f.records[1].id != "m1")
            );
        }
    }

    #[test]
    fn checks_model_dimensions_and_invalid_vectors_before_scoring() {
        let (conn, mut rows) = sample(&[
            "Keep backups encrypted.",
            "Encrypt backup files.",
            "Protect backup copies.",
            "Secure backups.",
            "Encrypt backup archives.",
            "Secure all copies.",
            "Archive encrypted snapshots.",
            "Safeguard backups.",
        ]);
        let vectors: &[&[f32]] = &[
            &[1., 0.],
            &[2., 0.],
            &[1., 0.],
            &[1., 0., 0.],
            &[0., 0.],
            &[f32::NAN, 0.],
            &[1., 0.],
            &[1., 0.],
        ];
        for (i, v) in vectors.iter().enumerate() {
            store_embedding(
                &conn,
                &rows[i].id,
                if i == 2 { "other" } else { "same" },
                v.len(),
                v,
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE memory_embeddings SET dimensions=3 WHERE memory_id='m6'",
            [],
        )
        .unwrap();
        rows[7].namespace = "project:two".into();
        rows[1].kind = "decision".into();
        assert!(scan(&conn, &rows, false, &mut vec![]).unwrap().is_empty());
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "duplicate");
        assert_eq!(found[0].records[0].id, "m1");
        assert_eq!(found[0].records[1].id, "m0");
    }

    #[test]
    fn deep_scans_expand_recall_without_chaining_weak_matches() {
        let (conn, mut rows) = sample(&[
            "Sign all releases.",
            "Ensure releases are signed.",
            "Check release signatures.",
        ]);
        rows[0].importance = 5;
        rows[1].importance = 4;
        // A-B and B-C each score 0.93, but A-C scores only 0.74.
        for (row, v) in rows.iter().zip([[1., 0.], [0.93, 0.36], [0.74, 0.67]]) {
            store_embedding(&conn, &row.id, "test", 2, &v).unwrap();
        }
        assert!(scan(&conn, &rows, false, &mut vec![]).unwrap().is_empty());
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].records[0].id, "m0");
        assert_eq!(found[0].records[1].id, "m1");
    }

    #[test]
    fn opposing_policies_and_changed_limits_are_reviews_even_without_vectors() {
        let (conn, rows) = sample(&[
            "Do not publish to main.",
            "Publish to main.",
            "New user registration is disabled.",
            "New user registration is enabled.",
            "The timeout is 30 seconds.",
            "The timeout is 45 seconds.",
            "CLIO-42 is closed.",
            "CLIO-43 is closed.",
        ]);
        let found = scan(&conn, &rows, false, &mut vec![]).unwrap();
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|item| item.category == "contradiction"));
    }

    #[test]
    fn every_limit_in_a_compound_rule_can_change() {
        let (conn, rows) = sample(&[
            "The timeout is 30 seconds and retention is 7 days.",
            "The timeout is 30 seconds and retention is 90 days.",
        ]);
        assert_eq!(scan(&conn, &rows, false, &mut vec![]).unwrap().len(), 1);
    }

    #[test]
    fn dense_disputes_bound_the_report_and_block_even_unlisted_duplicates() {
        let mut bodies = vec!["Enable automatic exports of all data."; 33];
        bodies.extend(["Disable automatic exports of all data."; 33]);
        let (conn, rows) = sample(&bodies);
        for row in &rows {
            store_embedding(&conn, &row.id, "test", 2, &[1., 0.]).unwrap();
        }
        let mut warnings = vec![];
        let found = scan(&conn, &rows, true, &mut warnings).unwrap();
        assert_eq!(found.len(), MAX_CONFLICTS);
        assert!(found.iter().all(|item| item.category == "contradiction"));
        assert!(warnings.iter().any(|w| w.contains("contradiction pairs")));
    }

    #[test]
    fn compound_rules_retain_the_polarity_of_each_action() {
        let (conn, rows) = sample(&[
            "Enable uploads and disable downloads.",
            "Disable uploads and enable downloads.",
        ]);
        let found = scan(&conn, &rows, false, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
        assert!(!compatible(&rows[0], &rows[1]));
        let (conn, rows) = sample(&[
            "Do not disable uploads and do not enable downloads.",
            "Enable uploads and disable downloads.",
        ]);
        assert!(scan(&conn, &rows, false, &mut vec![]).unwrap().is_empty());
    }

    #[test]
    fn grammatical_negation_reverses_a_negative_predicate() {
        let (conn, rows) = sample(&[
            "Do not disable automatic exports.",
            "Enable automatic exports.",
            "Automatic imports are not forbidden.",
            "Automatic imports are allowed.",
            "The receipt is not required.",
            "The receipt is optional.",
        ]);
        assert!(scan(&conn, &rows, false, &mut vec![]).unwrap().is_empty());
        let (conn, rows) = sample(&[
            "Do not disable automatic exports.",
            "Disable automatic exports.",
        ]);
        assert_eq!(
            scan(&conn, &rows, false, &mut vec![]).unwrap()[0].category,
            "contradiction"
        );
    }

    #[test]
    fn limits_preserve_identifiers_and_compare_polarity_on_the_actual_value() {
        for bodies in [
            [
                "The timeout is not 30 seconds.",
                "The timeout is 45 seconds.",
            ],
            [
                "The timeout is not 30 seconds.",
                "The timeout is not 45 seconds.",
            ],
            [
                "Fix CLIO-42 before changing the timeout.",
                "Fix CLIO-43 before changing the timeout.",
            ],
            [
                "Check the timeout in CLIO-42.",
                "Check the timeout in CLIO-43.",
            ],
            [
                "Change the limit for tenant 42.",
                "Change the limit for tenant 43.",
            ],
        ] {
            let (conn, rows) = sample(&bodies);
            assert!(scan(&conn, &rows, false, &mut vec![]).unwrap().is_empty());
        }
        let (conn, rows) = sample(&[
            "The timeout is not 30 seconds.",
            "The timeout is 45 seconds.",
            "The timeout is 30 seconds.",
            "CLIO-42 has a limit of 15 runs.",
            "CLIO-42 has a limit of 20 runs.",
        ]);
        let pairs = scan(&conn, &rows, false, &mut vec![])
            .unwrap()
            .into_iter()
            .map(|item| {
                assert_eq!(item.category, "contradiction");
                (item.records[0].id.clone(), item.records[1].id.clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            pairs,
            [
                ("m0".into(), "m2".into()),
                ("m1".into(), "m2".into()),
                ("m3".into(), "m4".into())
            ]
        );
    }

    #[test]
    fn never_combines_version_changes_or_flipped_rules_even_with_identical_vectors() {
        for bodies in [
            ["Install release v1.4.0.", "Use release v1.4.1."],
            ["Always enable export.", "Never allow export."],
            ["Allow direct updates.", "Forbid direct updates."],
        ] {
            let (conn, rows) = sample(&bodies);
            for row in &rows {
                store_embedding(&conn, &row.id, "test", 2, &[1., 0.]).unwrap();
            }
            assert!(
                scan(&conn, &rows, true, &mut vec![])
                    .unwrap()
                    .iter()
                    .all(|item| item.category != "duplicate")
            );
        }
    }

    #[test]
    fn a_semantic_policy_conflict_blocks_overlapping_duplicate_proposals() {
        let (conn, mut rows) = sample(&[
            "Allow automatic production deployment during business hours.",
            "Allow automatic production deployment during business hours.",
            "Never allow automatic production deployment during normal business hours.",
        ]);
        rows[0].importance = 5;
        rows[1].importance = 4;
        store_embedding(&conn, "m0", "test", 2, &[1., 0.]).unwrap();
        store_embedding(&conn, "m2", "test", 2, &[0.99, 0.1]).unwrap();
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
    }

    #[test]
    fn a_matched_record_can_be_the_only_vector_for_a_conflict() {
        let (conn, mut rows) = sample(&[
            "Allow automatic production deployment during business hours.",
            "Allow automatic production deployment during business hours.",
            "Never allow automatic production deployment during normal business hours.",
        ]);
        rows[0].importance = 5;
        rows[1].importance = 4;
        store_embedding(&conn, "m1", "test", 2, &[1., 0.]).unwrap();
        store_embedding(&conn, "m2", "test", 2, &[0.99, 0.1]).unwrap();
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
        assert_eq!(found[0].records[0].id, "m1");
        assert_eq!(found[0].records[1].id, "m2");
    }

    #[test]
    fn directed_conflicts_are_counted_once_and_only_for_visible_endpoints() {
        let (conn, mut rows) = sample(&[
            "Use Atlas.",
            "Use Atlas.",
            "Another statement.",
            "A distinct claim.",
        ]);
        conn.execute_batch(
            "INSERT INTO memory_links (from_memory_id,to_memory_id,relationship,created_at)
             VALUES ('m0','m1','contradicts',datetime('now')), ('m1','m0','contradicts',datetime('now')),
                    ('m1','m2','auto:relates_to',datetime('now')), ('m1','m3','contradicts',datetime('now'));"
        ).unwrap();
        rows.pop();
        let found = scan(&conn, &rows, true, &mut vec![]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
    }
}
