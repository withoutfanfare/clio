//! Selection for automatic prompts only. Explicit recall remains available
//! for investigating older evidence and competing claims.
use crate::models::Memory;
use std::collections::HashSet;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn any(tokens: &HashSet<String>, options: &[&str]) -> bool {
    options.iter().any(|t| tokens.contains(*t))
}

// Treat alternate wording as supporting evidence only when the action,
// medium, document and intended disclosure all agree. A photograph alone
// says nothing about the rule for sharing a list of people.
const REDACTION: &[&str] = &["blur", "obscure", "mask", "redact", "hide", "pixelate"];
const IMAGES: &[&str] = &[
    "photo",
    "photograph",
    "image",
    "picture",
    "screenshot",
    "scan",
];
const SHARING: &[&str] = &[
    "send", "share", "sharing", "post", "posting", "publish", "forward", "upload",
];
fn register_redaction(tokens: &HashSet<String>) -> bool {
    any(tokens, REDACTION)
        && any(tokens, IMAGES)
        && any(tokens, SHARING)
        && any(
            tokens,
            &["manifest", "register", "roster", "directory", "list"],
        )
        && any(
            tokens,
            &[
                "passenger",
                "passengers",
                "travellers",
                "travelers",
                "attendees",
                "attendance",
                "guests",
                "members",
                "participants",
                "names",
                "surnames",
                "contacts",
                "customers",
                "personal",
                "staff",
                "employees",
                "email",
                "people",
            ],
        )
}

pub(crate) fn confirmation(text: &str) -> bool {
    let text = text
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    matches!(
        text.as_str(),
        "ok" | "okay"
            | "yes"
            | "no"
            | "thanks"
            | "thank you"
            | "go ahead"
            | "yes please"
            | "please continue"
            | "continue"
            | "sounds good"
    )
}

fn date(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

const RUNTIME: &[&str] = &[
    "deployed",
    "deployment",
    "installed",
    "running",
    "runtime",
    "revision",
    "build",
    "release",
    "version",
];

#[derive(Clone, Copy)]
enum Task {
    History,
    Deployment,
    Debugging,
    Review,
    Planning,
    Research,
    Development,
    General,
}

impl Task {
    fn classify(tokens: &HashSet<String>, history: bool, runtime: bool) -> Self {
        if history {
            Self::History
        } else if runtime || any(tokens, &["deploy", "rollout", "release", "publish"]) {
            Self::Deployment
        } else if any(
            tokens,
            &["debug", "failing", "error", "crash", "fix", "exception"],
        ) {
            Self::Debugging
        } else if any(tokens, &["review", "reviews", "audit", "security"]) {
            Self::Review
        } else if any(
            tokens,
            &[
                "plan", "promised", "promise", "pending", "due", "remind", "roadmap",
            ],
        ) {
            Self::Planning
        } else if any(tokens, &["why", "research", "explain", "compare", "chose"]) {
            Self::Research
        } else if any(
            tokens,
            &["implement", "create", "develop", "build", "code", "test"],
        ) {
            Self::Development
        } else {
            Self::General
        }
    }

    fn favours(self, kind: &str) -> bool {
        match self {
            Self::Debugging | Self::Development => matches!(kind, "snippet" | "process" | "fact"),
            Self::Deployment => matches!(kind, "fact" | "process"),
            Self::Review => matches!(kind, "preference" | "constraint"),
            Self::Planning => matches!(kind, "task" | "decision"),
            Self::Research => kind == "decision",
            Self::General | Self::History => false,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Intent {
    terms: HashSet<String>,
    task: Task,
    pub(crate) current: bool,
    pub(crate) comparing: bool,
    safety: bool,
    redaction_retry: bool,
    runtime: bool,
    now: OffsetDateTime,
}

impl Intent {
    pub(crate) fn new(query: &str, now: &str) -> Self {
        let tokens = words(query);
        let present = any(
            &tokens,
            &[
                "current",
                "currently",
                "latest",
                "now",
                "today",
                "nowadays",
                "still",
            ],
        );
        let dated = tokens.iter().any(|s| {
            s.len() == 4
                && s.parse::<u32>()
                    .is_ok_and(|year| (1900..=2100).contains(&year))
        });
        let comparison = any(
            &tokens,
            &[
                "timeline",
                "between",
                "compare",
                "comparing",
                "versus",
                "vs",
                "change",
                "changes",
            ],
        );
        let history = (!present || comparison)
            && (any(
                &tokens,
                &[
                    "previous",
                    "previously",
                    "original",
                    "initial",
                    "history",
                    "historical",
                    "formerly",
                    "was",
                    "were",
                ],
            ) || (dated && any(&tokens, &["back", "did", "between", "before"])));
        let runtime = !history
            && any(&tokens, RUNTIME)
            && any(
                &tokens,
                &[
                    "what",
                    "which",
                    "running",
                    "installed",
                    "deployed",
                    "revision",
                    "runtime",
                    "latest",
                    "current",
                    "currently",
                ],
            );
        let task = Task::classify(&tokens, history, runtime);
        let current = !history && (runtime || present);
        let comparing = history && comparison;
        let safety = any(&tokens, &["safe", "safely", "safety", "dangerous", "risk"]);
        let terms = tokens
            .into_iter()
            .filter(|s| {
                !crate::repository::FTS_STOPWORDS.contains(&s.as_str())
                    && !(comparing
                        && matches!(
                            s.as_str(),
                            "compare" | "comparing" | "versus" | "vs" | "versions" | "builds"
                        ))
                    && !matches!(
                        s.as_str(),
                        "current"
                            | "currently"
                            | "latest"
                            | "explain"
                            | "tell"
                            | "give"
                            | "initial"
                            | "original"
                            | "previously"
                            | "happened"
                            | "check"
                            | "previous"
                            | "show"
                            | "find"
                            | "remember"
                    )
            })
            .collect();
        Self {
            terms,
            comparing,
            safety,
            redaction_retry: false,
            task,
            current,
            runtime,
            now: date(now).unwrap_or_else(OffsetDateTime::now_utc),
        }
    }

    // The lexical leg may otherwise miss a deployment record phrased as a
    // runtime observation. Keep the original prompt for the semantic leg.
    pub(crate) fn expand(&self, text: &mut String) {
        if self.runtime {
            text.push_str(" deployed runtime installed");
        }
    }

    /// A narrow keyword retry for a paraphrase below the semantic threshold.
    /// Do not relax that threshold for the rest of the workspace.
    pub(crate) fn redaction_query(&self) -> Option<(String, Self)> {
        if self.runtime || !register_redaction(&self.terms) {
            return None;
        }
        Some((
            REDACTION.join(" "),
            Self {
                redaction_retry: true,
                ..self.clone()
            },
        ))
    }

    pub(crate) fn retired(&self, m: &Memory) -> bool {
        if matches!(self.task, Task::History)
            || !matches!(
                m.kind.as_str(),
                "fact" | "decision" | "note" | "observation"
            )
        {
            return false;
        }
        // Explicit retirement language can be the only evidence on legacy
        // records. It does not create a link or modify either record.
        let body = m
            .content
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | '!' | '?'))
            .to_lowercase();
        let last = body
            .rsplit(['.', '!', '?', '\n'])
            .next()
            .unwrap_or("")
            .trim();
        m.title
            .as_deref()
            .is_some_and(|t| t.to_lowercase().starts_with("retired "))
            || (last.starts_with("this ")
                && [
                    "has been superseded",
                    "has expired",
                    "is obsolete",
                    "is no longer valid",
                ]
                .iter()
                .any(|phrase| last.ends_with(phrase)))
    }

    pub(crate) fn prioritise(&self, found: &mut Vec<(Memory, &str)>, named: &HashSet<String>) {
        if self.current {
            found.retain(|(m, _)| {
                let Some(observed) = observed_at(m) else {
                    return false;
                };
                let age = self.now - observed;
                !age.is_negative()
                    && m.knowledge_state.warning().is_none()
                    && (!matches!(m.kind.as_str(), "fact" | "note")
                        || age < time::Duration::days(90))
                    && !((m.metadata.get("evidence").and_then(|v| v.as_str()) == Some("runtime")
                        || (self.runtime && runtime_claim(m)))
                        && age >= time::Duration::hours(72))
            });
        }
        if self.redaction_retry {
            found.retain(|(m, _)| register_redaction(&words(&m.content)));
            // A broad paraphrase cannot distinguish competing policies.
            if found.len() > 1 {
                found.clear();
            }
            return;
        }
        let subject: HashSet<_> = self
            .terms
            .iter()
            .filter(|s| {
                !RUNTIME.contains(&s.as_str())
                    && !matches!(
                        s.as_str(),
                        "commit" | "production" | "sha" | "server" | "right" | "desktop" | "apps"
                    )
            })
            .cloned()
            .collect();
        // Re-rank the whole candidate window before budgeting. An old direct
        // match must be able to beat recent partial matches on a history query.
        let mut scores = std::collections::HashMap::new();
        let mut supported = HashSet::new();
        for (m, _) in found.iter() {
            let mut text = words(&m.content);
            let title = words(m.title.as_deref().unwrap_or_default());
            // Both the heading and the supporting text can corroborate a
            // short subject within a longer conversational question.
            if !title.is_disjoint(&self.terms) && !text.is_disjoint(&self.terms) {
                supported.insert(m.id.clone());
            }
            text.extend(title);
            text.extend(words(m.summary.as_deref().unwrap_or_default()));
            for tag in &m.tags {
                text.extend(words(tag));
            }
            let coverage = if self.runtime && !subject.is_empty() && subject.is_disjoint(&text) {
                0
            } else {
                self.terms.intersection(&text).count()
            };
            scores.insert(m.id.clone(), coverage);
        }
        if self.current {
            // A revision can omit the subject named in earlier evidence.
            // Transfer only the matching score within a declared fact, never
            // the old content or its authority.
            found.sort_by_cached_key(|(m, _)| std::cmp::Reverse((authority(m).0, observed_at(m))));
            let mut winners = std::collections::HashMap::new();
            found.retain(|(m, _)| {
                let Some(key) = m
                    .metadata
                    .get("fact_key")
                    .and_then(|k| k.as_str())
                    .filter(|k| !k.trim().is_empty())
                else {
                    return true;
                };
                let winner = winners
                    .entry(key.to_owned())
                    .or_insert_with(|| m.id.clone());
                if *winner == m.id {
                    return true;
                }
                if supported.contains(&m.id) {
                    supported.insert(winner.clone());
                }
                scores.insert(winner.clone(), scores[winner].max(scores[&m.id]));
                false
            });
        }
        let best = scores.values().copied().max().unwrap_or_default();
        let threshold = self.terms.len().clamp(1, 3);
        found.retain(|(m, reason)| {
            let covered = scores[&m.id];
            named.contains(&m.id)
                // FTS also recognises word stems. For an explicit safety
                // question keep a matched prohibition even on weak overlap.
                || (self.safety && best < threshold && *reason == "matches task terms"
                    && matches!(m.kind.as_str(), "constraint" | "decision" | "process")
                    && ["never ", "do not ", "must not "].iter().any(|p|m.content.to_lowercase().contains(p)))
                || (matches!(*reason, "similar in meaning to the task" | "matches task terms and meaning")
                    && best < threshold && !self.runtime)
                || (covered >= threshold && covered + 1 >= best)
                || (covered >= 2 && covered == best && supported.contains(&m.id))
                || (self.runtime && runtime_claim(m) && covered >= 1)
                || (matches!(self.task, Task::Planning) && m.kind == "task" && covered >= 1)
        });
        if !self.current {
            found.sort_by_key(|(m, _)| {
                std::cmp::Reverse((
                    named.contains(&m.id),
                    scores[&m.id],
                    self.task.favours(&m.kind),
                ))
            });
            return;
        }
        found.sort_by_cached_key(|(m, _)| {
            std::cmp::Reverse((
                named.contains(&m.id),
                self.runtime && runtime_claim(m),
                authority(m).0,
                self.runtime && revision(m),
                scores[&m.id],
                self.task.favours(&m.kind),
                observed_at(m),
            ))
        });
    }

    pub(crate) fn explanation(&self, m: &Memory) -> Option<String> {
        if self.redaction_retry {
            return Some("matches a rule for sharing an image of a list of people".into());
        }
        if !self.current {
            if matches!(self.task, Task::History) {
                return Some("matches a historical question, check the date".into());
            }
            if self.task.favours(&m.kind) {
                return Some(format!(
                    "matches the task and its {} context",
                    match self.task {
                        Task::Deployment => "deployment",
                        Task::Debugging => "debugging",
                        Task::Development => "development",
                        Task::Review => "review",
                        Task::Planning => "planning",
                        Task::Research => "research",
                        _ => return None,
                    }
                ));
            }
            return None;
        }
        let (rank, label) = authority(m);
        let basis = if m.metadata.get("observed_at").is_some() {
            "observed"
        } else {
            "updated"
        };
        let date = observed_at(m)?.date();
        Some(if rank == 0 {
            format!("unverified record {basis} {date}, check the source")
        } else {
            format!("{label} {basis} {date}, check before acting")
        })
    }
}

fn observed_at(m: &Memory) -> Option<OffsetDateTime> {
    match m.metadata.get("observed_at") {
        Some(v) => date(v.as_str()?),
        None => date(&m.updated_at),
    }
}

// These are provenance declarations, never a live check by Clio. Do not
// grant authority to content merely because it claims to be verified.
fn authority(m: &Memory) -> (u8, &'static str) {
    if m.source_ref
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty())
    {
        match m.metadata.get("evidence").and_then(|e| e.as_str()) {
            Some("runtime") if m.metadata.get("observed_at").is_some() => {
                return (5, "runtime evidence");
            }
            Some("config" | "documentation") => return (4, "documented source"),
            Some("user") => return (3, "user decision"),
            Some("observation") => return (2, "observation"),
            Some("inference") => return (0, "inference"),
            _ => return (1, "source record"),
        }
    }
    (0, "unverified")
}

fn revision(m: &Memory) -> bool {
    m.summary
        .as_deref()
        .unwrap_or(&m.content)
        .split_whitespace()
        .any(|s| {
            let token = s.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            ((7..=40).contains(&token.len())
                && token.bytes().all(|b| b.is_ascii_hexdigit())
                && token.bytes().any(|b| b.is_ascii_digit()))
                || (token.contains('.')
                    && token
                        .trim_start_matches('v')
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())))
        })
}

fn runtime_claim(m: &Memory) -> bool {
    m.metadata.get("evidence").and_then(|v| v.as_str()) == Some("runtime")
        || std::iter::once(m.content.as_str())
            .chain(m.summary.as_deref())
            .any(|text| {
                any(
                    &words(text),
                    &["deployed", "installed", "runtime", "running"],
                )
            })
}
