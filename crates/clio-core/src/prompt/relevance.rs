//! Restrict conditional rules to the work they govern. Unrecognised
//! safeguards, mixed action requests and session-start briefs stay intact.
use super::{Intent, Task, any, words};
use crate::models::Memory;
use std::collections::{HashMap, HashSet};

pub(super) const MUTATIONS: &[&str] = &[
    "delete",
    "deletion",
    "deleting",
    "deleted",
    "deletes",
    "deletions",
    "remove",
    "removed",
    "removing",
    "removal",
    "wipe",
    "wiped",
    "wiping",
    "clear",
    "purge",
    "purging",
    "purged",
    "discard",
    "dispose",
    "empty",
    "cleaning",
    "shred",
    "drop",
    "destroy",
    "destroyed",
    "destroying",
    "reset",
    "truncate",
    "prune",
    "erase",
    "erased",
    "erasing",
    "erasure",
    "forget",
    "archive",
    "unarchive",
    "clean",
    "cleanup",
    "housekeeping",
    "restore",
    "merge",
    "overwrite",
    "replace",
    "migrate",
    "destructive",
    "backups",
    "backup",
    "retention",
    "uninstall",
    "update",
    "deploy",
    "implement",
    "edit",
    "change",
    "modify",
    "send",
    "release",
    "publish",
    "start",
    "stop",
    "write",
    "create",
    "charge",
    "refund",
];

pub(crate) fn measured_unit<S: std::borrow::Borrow<str> + std::hash::Hash + Eq>(
    body: &str,
    terms: &std::collections::HashSet<S>,
) -> bool {
    let lower = body.to_lowercase();
    let mut number = false;
    for word in lower.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        if number && (terms.contains(word) || terms.contains(word.trim_end_matches('s'))) {
            return true;
        }
        number = word.parse::<u32>().is_ok();
    }
    false
}

/// Match a quantity per time period, excluding dates and totals per device.
pub(crate) fn rate_positions(lower: &str) -> impl Iterator<Item = usize> + '_ {
    lower.match_indices(" per ").filter_map(|(at, _)| {
        let (before, after) = lower.split_at(at);
        let mut unit = after.split_whitespace().skip(1);
        let mut period = unit.next()?;
        if matches!(period, "utc" | "calendar" | "working" | "business") {
            period = unit.next()?;
        }
        if !matches!(
            period.trim_end_matches(['.', ',']),
            "hour" | "day" | "week" | "month" | "year"
        ) {
            return None;
        }
        before
            .split_whitespace()
            .rev()
            .take(4)
            .any(|w| w.parse::<u32>().is_ok())
            .then_some(at)
    })
}

fn without_period<'a>(parts: &'a [&'a str]) -> &'a [&'a str] {
    match parts {
        [
            rest @ ..,
            "in",
            "attempts" | "requests" | "runs" | "calls",
            "per",
            "hour" | "day" | "week" | "month" | "year",
        ]
        | [rest @ .., "per", "hour" | "day" | "week" | "month" | "year"]
        | [
            rest @ ..,
            "per",
            "utc" | "calendar" | "working" | "business",
            "hour" | "day" | "week" | "month" | "year",
        ] => rest,
        _ => parts,
    }
}

// Keep named owners separate. "MacBook and MacBook Pro" asks for two
// settings even though the second name contains every word in the first.
pub(super) fn reading_owners(parts: &[&str]) -> Vec<Vec<String>> {
    let parts = without_period(parts);
    let subjects = match parts {
        ["how", "many" | "much" | "often" | "long", rest @ ..] => {
            // “Does Atlas allow on weekdays” names Atlas. With “do we
            // have on Atlas” the device follows the preposition instead.
            let subject = rest
                .iter()
                .position(|w| matches!(*w, "does" | "do" | "did"))
                .and_then(|i| {
                    let tail = &rest[i + 1..];
                    let end = tail.iter().position(|w| {
                        matches!(*w, "allow" | "have" | "get" | "support" | "permit" | "use")
                    })?;
                    Some(&tail[..end])
                });
            if let Some(name) =
                subject.filter(|s| !matches!(*s, [] | ["we" | "you" | "i" | "it" | "they"]))
            {
                name
            } else if let Some(i) = rest.iter().rposition(|w| *w == "on") {
                &rest[i + 1..]
            } else if let Some(i) = rest.iter().rposition(|w| *w == "for") {
                &rest[i + 1..]
            } else {
                return vec![];
            }
        }
        ["compare" | "what" | "which", rest @ ..]
            if rest.iter().any(|w| matches!(*w, "and" | "versus" | "vs")) =>
        {
            let start = rest
                .iter()
                .position(|w| matches!(*w, "on" | "for"))
                .map_or(0, |i| i + 1);
            &rest[start..]
        }
        _ => return vec![],
    };
    if subjects.len() > 14
        || (subjects.contains(&"both") && !subjects.contains(&"and"))
        || subjects
            .windows(2)
            .any(|w| matches!(w, ["and", "do" | "does" | "did" | "are" | "is" | "can"]))
        || subjects.iter().any(|w| {
            matches!(
                *w,
                "all" | "each" | "when" | "where" | "why" | "how" | "before" | "after"
            )
        })
    {
        return vec![];
    }
    subjects
        .split(|w| matches!(*w, "and" | "versus" | "vs"))
        .map(|s| {
            s.iter()
                .copied()
                .filter(|w| {
                    !crate::repository::FTS_STOPWORDS.contains(w)
                        && !matches!(*w, "current" | "daily" | "today" | "s" | "right")
                })
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

// Short, direct questions often name a device we have never seen. Treat
// "the East Pier loading limit" and "the loading limit on East Pier"
// alike. Leave comparisons and questions with further clauses to ranking.
pub(super) fn reading_target(parts: &[&str]) -> Vec<String> {
    let terms = match without_period(parts) {
        ["what" | "which", "is" | "was" | "s", rest @ ..] | ["which", rest @ ..] => rest,
        _ => return vec![],
    };
    if terms.len() > 11
        || terms.iter().any(|w| {
            [
                "and", "or", "both", "each", "all", "per", "when", "before", "after", "that", "if",
                "who", "where", "why", "how", "would", "could", "should", "can", "does", "did",
                "have", "has",
            ]
            .contains(w)
        })
    {
        return vec![];
    }
    terms
        .iter()
        .copied()
        .filter(|w| {
            !crate::repository::FTS_STOPWORDS.contains(w)
                && ![
                    "current",
                    "currently",
                    "latest",
                    "known",
                    "s",
                    "previous",
                    "previously",
                    "original",
                    "initial",
                    "formerly",
                    "historical",
                    "old",
                    "right",
                    "today",
                    "applies",
                    "daily",
                    "weekly",
                    "monthly",
                    "yearly",
                ]
                .contains(w)
        })
        .map(str::to_owned)
        .collect()
}

impl Intent {
    /// Narrow structured observations before conflicts, expiry or muting
    /// remove the requested reading. Another setting must never stand in
    /// for it. Independent matches survive a comparison.
    pub(crate) fn scope_readings(&self, found: &mut Vec<(Memory, &str)>, named: &HashSet<String>) {
        let mut matches = HashMap::new();
        let mut excluded = HashSet::new();
        for (m, _) in found.iter() {
            let Some(key) = super::fact_key(m) else {
                continue;
            };
            if !matches!(m.kind.as_str(), "fact" | "note" | "observation")
                || matches.contains_key(key)
                || !crate::capture::Observation::valid_key(key)
                || crate::continuity::fact_value(m).is_none()
                || !crate::continuity::safe(m)
            {
                continue;
            }
            let Some((owner, property)) = key.rsplit_once('.') else {
                continue;
            };
            let mut covered = words(owner);
            let owner_terms = covered.len();
            covered.retain(|w| self.terms.contains(w));
            let setting = words(property);
            let mut targets = Vec::new();
            if self.reading_owners.is_empty() {
                // Prefer an exact device over a longer model name only when
                // the question actually names it. Keep general lists intact.
                let extra = if self.reading_target.is_empty() || covered.is_empty() {
                    0
                } else {
                    owner_terms - covered.len()
                };
                targets.push((0, extra));
            } else {
                let device: HashSet<_> = owner.split(['.', '-', '_']).collect();
                for (i, requested) in self.reading_owners.iter().enumerate() {
                    let name: HashSet<_> = requested
                        .iter()
                        .map(String::as_str)
                        .filter(|w| {
                            !setting.contains(*w) && !setting.contains(w.trim_end_matches('s'))
                        })
                        .collect();
                    if !name.is_empty() && name.is_subset(&device) {
                        targets.push((i, device.len() - name.len()));
                    }
                }
                if targets.is_empty() {
                    excluded.insert(key.to_owned());
                    continue;
                }
            }
            // Plural settings often apply to several devices. A plural
            // device family should not favour one model over another.
            covered.extend(
                setting
                    .into_iter()
                    .filter(|w| self.terms.contains(w) || self.terms.contains(&format!("{w}s"))),
            );
            // A named property alone cannot establish a missing scope.
            // In particular, never substitute "west" for an unknown "north".
            if let Some(label) = property.rsplit(['-', '_']).next()
                && self.reading_target.iter().any(|w| w == label)
            {
                let explicit: HashSet<_> = key.split(['.', '-', '_']).collect();
                // A source can qualify a fully named setting, but a
                // device mentioned only in the source cannot own it.
                let statement = (m.source.as_deref() != Some(crate::continuity::DESKTOP_SOURCE)
                    || explicit.iter().all(|w| covered.contains(*w)))
                .then(|| words(&m.content));
                if self.reading_target.iter().any(|w| {
                    !explicit.contains(w.as_str())
                        && statement.as_ref().is_none_or(|s| !s.contains(w))
                }) {
                    excluded.insert(key.to_owned());
                }
            }
            matches.insert(key, (covered, targets));
        }
        for (key, (matched, targets)) in &matches {
            // A model can match more than one requested name. Keep it if
            // it is the best match for any one of them. A closer name must
            // still cover the same setting (capture limit vs backup limit).
            if targets.iter().all(|(i, extra)| {
                matches.values().any(|(other, alternatives)| {
                    other.len() >= 2
                        && matched.is_subset(other)
                        && alternatives.iter().any(|(j, remaining)| {
                            i == j
                                && (remaining < extra
                                    || (remaining == extra && other.len() > matched.len()))
                        })
                })
            }) {
                excluded.insert((*key).to_owned());
            }
        }
        if !excluded.is_empty() {
            found.retain(|(m, _)| {
                named.contains(&m.id)
                    || !matches!(m.kind.as_str(), "fact" | "note" | "observation")
                    || super::fact_key(m).is_none_or(|k| !excluded.contains(k))
            });
        }
    }

    // A bare date or a test count is weak evidence for a limit. Require a
    // time unit, a numeric rate and agreement with the subject in its vicinity.
    pub(super) fn supports_rate(&self, m: &Memory) -> bool {
        if !self.quantity || !m.content.contains(" per ") {
            return false;
        }
        let lower = m.content.to_lowercase();
        rate_positions(&lower).any(|at| {
            let prefix = &lower[..at];
            let nearby = prefix.char_indices().rev().nth(260).map_or(0, |(i, _)| i);
            let end = lower[at..]
                .char_indices()
                .nth(160)
                .map_or(lower.len(), |(i, _)| i + at);
            let window = &lower[nearby..end];
            let terms = words(window);
            self.terms.intersection(&terms).take(2).count() == 2
                && self.terms.intersection(&terms).any(|t| {
                    !matches!(
                        t.as_str(),
                        "limit"
                            | "limits"
                            | "budget"
                            | "cap"
                            | "per"
                            | "day"
                            | "daily"
                            | "hour"
                            | "week"
                            | "month"
                            | "year"
                    )
                })
        })
    }

    pub(crate) fn writing(&self) -> bool {
        matches!(self.task, Task::Writing)
    }

    pub(crate) fn review(&self) -> bool {
        matches!(self.task, Task::Review)
    }

    pub(crate) fn applicable(&self, m: &Memory) -> bool {
        let style = m.kind == "preference" && m.namespace == "global" && self.writing();
        if !style && (m.kind != "constraint" || self.terms.is_empty() || self.safety) {
            return true;
        }
        let title = m.title.as_deref().unwrap_or_default().to_lowercase();
        let content = m.content.to_lowercase();
        let context = format!("{title} {content}");
        let rule = words(&context);
        if style {
            if !crate::continuity::safe(m) {
                return false;
            }
            return any(
                &rule,
                &[
                    "writing",
                    "prose",
                    "tone",
                    "spelling",
                    "english",
                    "paragraphs",
                    "headings",
                    "punctuation",
                    "correspondence",
                    "greeting",
                    "signoff",
                    "wording",
                ],
            ) || !self.terms.is_disjoint(&rule);
        }
        // An important approval requirement still applies to a question
        // about its subject even when no action verb is repeated.
        if m.importance >= 5
            && any(&rule, &["approval", "permission", "consent"])
            && !self.terms.is_disjoint(&rule)
        {
            return true;
        }
        // Only suppress an explicitly conditional deletion rule for an
        // unrelated quantity question. Keep all unrecognised safeguards.
        if self.read_only
            && self.quantity
            && [
                "deletion of ",
                "deleting ",
                "when deleting ",
                "before deleting ",
                "when removing ",
                "before removing ",
            ]
            .iter()
            .any(|p| content.starts_with(p) || title.starts_with(p))
            && !["never ", "do not ", "don't ", "no ", "always "]
                .iter()
                .any(|p| content.starts_with(p) || title.starts_with(p))
            && !measured_unit(&context, &self.terms)
        {
            return false;
        }
        if m.importance >= 5 {
            return true;
        }
        if [
            "diff review",
            "reviewing a diff",
            "reviewing the diff",
            "code review",
            "patch review",
            "for reviews",
            "when reviewing",
        ]
        .iter()
        .any(|s| context.contains(s))
        {
            return self.review()
                || any(
                    &self.terms,
                    &[
                        "patch",
                        "review",
                        "reviews",
                        "reviewing",
                        "diff",
                        "diffs",
                        "pull",
                    ],
                );
        }
        if [
            "when deploying",
            "before deploying",
            "during deployment",
            "for deployments",
        ]
        .iter()
        .any(|s| context.contains(s))
        {
            return matches!(self.task, Task::Deployment)
                || any(
                    &self.terms,
                    &[
                        "deploying",
                        "deployment",
                        "production",
                        "staging",
                        "migration",
                        "rollback",
                    ],
                );
        }
        if [
            "when writing",
            "when drafting",
            "for correspondence",
            "for emails",
        ]
        .iter()
        .any(|s| context.contains(s))
        {
            return self.writing()
                || any(
                    &self.terms,
                    &["email", "emails", "writing", "tone", "spelling"],
                );
        }
        true
    }
}
