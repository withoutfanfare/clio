//! Restrict conditional rules to the work they govern. Unrecognised
//! safeguards, mixed action requests and session-start briefs stay intact.
use super::{Intent, Task, any, words};
use crate::models::Memory;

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
    "reset",
    "truncate",
    "prune",
    "erase",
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

impl Intent {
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
            return self.review() || any(&self.terms, &["patch", "reviewing", "diffs", "pull"]);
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
