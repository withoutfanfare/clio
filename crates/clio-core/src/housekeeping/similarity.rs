//! Read-only comparisons. Similar wording never establishes which claim is true.
use super::{Finding, Record};
use crate::error::Result;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Keep the subject intact. Changing a ticket number or date alone is not a
/// contradiction. Only abstract quantities in statements about limits.
fn policy(text: &str) -> (String, bool) {
    let text = text.to_lowercase().replace('’', "'");
    let words = text
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty());
    let quantity = numbers(&text).count() == 1
        && words.clone().any(|w| {
            matches!(
                w,
                "limit" | "maximum" | "minimum" | "timeout" | "expires" | "retention" | "threshold"
            )
        });
    let mut negative = false;
    let mut subject = Vec::new();
    for word in words {
        let term = match word {
            "do" | "does" | "must" | "should" | "always" | "can" | "may" | "an" | "the" | "a" => {
                continue;
            }
            "no" | "not" | "never" | "cannot" | "don't" | "doesn't" | "mustn't" | "shouldn't"
            | "can't" => {
                negative = true;
                continue;
            }
            "disallow" | "deny" | "forbid" | "avoid" => {
                negative = true;
                "allow"
            }
            "forbidden" | "prohibited" | "disallowed" | "denied" => {
                negative = true;
                "allowed"
            }
            "disable" => {
                negative = true;
                "enable"
            }
            "disabled" => {
                negative = true;
                "enabled"
            }
            "false" => {
                negative = true;
                "true"
            }
            "optional" => {
                negative = true;
                "required"
            }
            _ if quantity && word.chars().all(|c| c.is_ascii_digit()) => "#",
            _ => word,
        };
        subject.push(term);
    }
    (subject.join(" "), negative)
}

fn numbers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
}

/// Structured or explicit conflicts take precedence over any similarity score.
fn contradictions(
    conn: &Connection,
    rows: &[Record],
    ids: &HashMap<&str, usize>,
) -> Result<BTreeMap<(usize, usize), &'static str>> {
    let mut pairs = BTreeMap::new();
    let mut links = conn.prepare(
        "SELECT from_memory_id, to_memory_id FROM memory_links WHERE relationship = 'contradicts'",
    )?;
    let mut links = links.query([])?;
    while let Some(link) = links.next()? {
        if let (Some(&a), Some(&b)) = (
            ids.get(link.get::<_, String>(0)?.as_str()),
            ids.get(link.get::<_, String>(1)?.as_str()),
        ) {
            if a != b && rows[a].namespace == rows[b].namespace {
                pairs.insert(
                    (a.min(b), a.max(b)),
                    "The records have an explicit contradiction link.",
                );
            }
        }
    }
    let mut subjects = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let (subject, negative) = policy(&row.content);
        if subject.split_whitespace().count() < 2 {
            continue;
        }
        let quantity = subject.contains('#');
        let (j, previous) = *subjects
            .entry((&row.namespace, subject))
            .or_insert((i, negative));
        if negative != previous {
            pairs
                .entry((j, i))
                .or_insert("The same statement has opposing instructions or polarity.");
        } else if quantity && j != i && numbers(&rows[j].content).ne(numbers(&row.content)) {
            pairs
                .entry((j, i))
                .or_insert("The same limit appears with different values.");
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

fn compatible(a: &Record, b: &Record) -> bool {
    [(&a.content, &b.content), (&a.title, &b.title)]
        .iter()
        .all(|(x, y)| {
            x == y
                || (numbers(x).eq(numbers(y))
                    && crate::capture::review_reason(x, y) != "possible_conflict"
                    && crate::capture::review_reason(y, x) != "possible_conflict"
                    && policy(x).1 == policy(y).1)
        })
}

/// High cosine alone also retrieves accounts of different events. Only
/// suggest a conflict when the polarity changes on a closely shared topic.
fn opposite(a: &str, b: &str) -> bool {
    let (left, negative) = policy(a);
    let (right, other_negative) = policy(b);
    if negative == other_negative || numbers(a).ne(numbers(b)) {
        return false;
    }
    let x: HashSet<_> = left.split_whitespace().collect();
    let y: HashSet<_> = right.split_whitespace().collect();
    let common = x.intersection(&y).count();
    common >= 4 && 5 * common >= 4 * x.len().max(y.len())
}

pub(super) fn scan(conn: &Connection, rows: &[Record], deep: bool) -> Result<Vec<Finding>> {
    let ids: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.as_str(), i))
        .collect();
    let mut conflicts = contradictions(conn, rows, &ids)?;
    let mut duplicates = Vec::new();

    let mut vectors = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT memory_id, model, embedding FROM memory_embeddings
         WHERE typeof(model) = 'text' AND trim(model) != '' AND typeof(embedding) = 'blob'
           AND dimensions > 0 AND typeof(dimensions) = 'integer' AND length(embedding) = dimensions * 4"
    )?;
    let mut embeddings = stmt.query([])?;
    while let Some(row) = embeddings.next()? {
        if let Some(&i) = ids.get(row.get::<_, String>(0)?.as_str()) {
            if let Some(v) = normalise(&row.get::<_, Vec<u8>>(2)?) {
                vectors.insert(i, (row.get::<_, String>(1)?, v));
            }
        }
    }

    // Compare only to keepers. A~B and B~C never implies A~C.
    let mut order: Vec<_> = (0..rows.len())
        .filter(|i| {
            !rows[*i].open && rows[*i].kind != "task" && !rows[*i].content.trim().is_empty()
        })
        .collect();
    order.sort_by_key(|&i| {
        std::cmp::Reverse((rows[i].importance, &rows[i].updated_at, &rows[i].id))
    });
    let mut exact = HashMap::new();
    let mut spaces: HashMap<_, Vec<(usize, &[f32])>> = HashMap::new();
    for i in order {
        let row = &rows[i];
        let key = (&row.namespace, row.content.trim());
        let mut matched = exact
            .get(&key)
            .copied()
            .filter(|&j| compatible(&rows[j], row))
            .map(|j| {
                (
                    j,
                    "Identical wording within the same namespace.".to_string(),
                )
            });

        if let Some((model, v)) = vectors.get(&i) {
            let keepers = spaces.entry((&row.namespace, model, v.len())).or_default();
            let mut best = if matched.is_some() { 1.0 } else { 0.0 };
            for &(j, other) in keepers.iter() {
                let cross_kind = rows[j].kind != row.kind;
                let threshold = if !deep || cross_kind { 0.95 } else { 0.91 };
                let Some(score) = cosine_above(v, other, threshold) else {
                    continue;
                };
                if opposite(&row.content, &rows[j].content) {
                    conflicts.entry((i.min(j), i.max(j))).or_insert(
                        "Closely matching statements differ in their instructions or polarity.",
                    );
                } else if score > best && (!cross_kind || deep) && compatible(&rows[j], row) {
                    best = score;
                    let reason = format!(
                        "Same namespace and model, with a cosine similarity of {score:.3}."
                    );
                    matched = Some((j, reason));
                }
            }
            if matched.is_none() {
                keepers.push((i, v));
            }
        }
        if let Some((j, reason)) = matched {
            duplicates.push((j, i, reason));
        } else {
            exact.entry(key).or_insert(i);
        }
    }

    // A later comparison can uncover a conflict involving an earlier match.
    let mut findings = Vec::new();
    let mut blocked = HashSet::new();
    for ((a, b), reason) in conflicts {
        blocked.extend([a, b]);
        findings.push(Finding::new(
            "contradiction",
            &[&rows[a], &rows[b]],
            reason.into(),
            "Check both sources and their scope. Keep both until a correction is confirmed.",
        ));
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
    fn protects_tasks_and_limits_exact_matches_to_the_same_namespace() {
        let (conn, mut rows) = sample(&["Always sign new releases."; 5]);
        rows[1].importance = 4;
        rows[2].namespace = "project:two".into();
        rows[3].open = true;
        rows[4].kind = "task".into();
        conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let found = scan(&conn, &rows, true).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "duplicate");
        assert_eq!(found[0].records[0].id, "m1");
        assert_eq!(found[0].records[1].id, "m0");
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
        assert!(scan(&conn, &rows, false).unwrap().is_empty());
        let found = scan(&conn, &rows, true).unwrap();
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
        assert!(scan(&conn, &rows, false).unwrap().is_empty());
        let found = scan(&conn, &rows, true).unwrap();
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
        let found = scan(&conn, &rows, false).unwrap();
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|item| item.category == "contradiction"));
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
                scan(&conn, &rows, true)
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
        let found = scan(&conn, &rows, true).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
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
        let found = scan(&conn, &rows, true).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "contradiction");
    }
}
