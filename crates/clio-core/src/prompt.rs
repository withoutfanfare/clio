//! Selection for prompts and current-state briefs. Explicit recall remains available
//! for investigating older evidence and competing claims.
mod relevance;
mod replacements;

use crate::continuity::fact_key;
use crate::models::Memory;
pub(crate) use relevance::{measured_unit, rate_positions};
use std::collections::{HashMap, HashSet};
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
const FIELDS: &[&[&str]] = &[
    &["name", "names", "surnames", "surname"],
    &["email", "emails"],
    &["phone", "telephone"],
];
const SHARING: &[&str] = &[
    "send", "sending", "sent", "share", "sharing", "shared", "post", "posting", "publish",
    "forward", "upload",
];
const QUALIFIERS: &[&str] = &["external", "internal", "outside", "other", "local", "new"];
const PURPOSES: &[&str] = &[
    "protect", "keep", "avoid", "prevent", "comply", "preserve", "respect", "ensure", "meet",
];
// Match the policy subject and the recipients independently. A missing
// qualifier can be harmless, but an explicit disagreement is not.
#[derive(Clone)]
struct Disclosure {
    group: Option<String>,
    fields: HashSet<usize>,
    open_fields: bool,
    // (qualifier, noun): "external auditors" and "external volunteers" differ.
    recipient: Option<(Option<String>, String)>,
}

impl Disclosure {
    fn parse(text: &str, tokens: &HashSet<String>) -> Option<Self> {
        if !any(tokens, REDACTION)
            || !any(tokens, IMAGES)
            || !any(tokens, SHARING)
            || !any(
                tokens,
                &["manifest", "register", "roster", "directory", "list"],
            )
        {
            return None;
        }
        // A comma leaves one "|" and a semicolon "| ; |"; the end of a
        // sentence leaves two "|" together.
        let lower = text
            .to_lowercase()
            .replace(',', " | ")
            .replace(';', " | ; | ")
            .replace(['.', '!', '?', '\n'], " | | ");
        let parts: Vec<&str> = lower
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '|' | ';'))
            .filter(|s| !s.is_empty())
            .collect();
        let noun = |word: &str| {
            match word {
                "helper" | "helpers" | "volunteer" | "volunteers" => "volunteer",
                "employees" => "staff",
                _ => word,
            }
            .to_owned()
        };
        let mut recipient_words = 0..0;
        let recipient = parts
            .iter()
            .position(|word| SHARING.contains(word))
            .and_then(|start| {
                let mut i = start + 1;
                while i < parts.len() {
                    let word = parts[i];
                    i += 1;
                    if !matches!(word, "with" | "to" | "for") {
                        continue;
                    }
                    let mut rest =
                        parts.iter().copied().enumerate().skip(i).filter(|(_, w)| {
                            !matches!(*w, "a" | "an" | "the" | "our" | "my" | "your")
                        });
                    let Some((index, first)) = rest.next() else {
                        break;
                    };
                    // Ignore the entire purpose clause, including prepositions
                    // such as "with" in "to comply with privacy rules".
                    if PURPOSES.contains(&first) {
                        while i < parts.len() && parts[i] != "|" {
                            i += 1;
                        }
                        continue;
                    }
                    let (qualifier, (index, person)) = if QUALIFIERS.contains(&first) {
                        (Some(first.to_owned()), rest.next()?)
                    } else {
                        (None, (index, first))
                    };
                    // "Staff members" describes one recipient group.
                    let end = index + 1;
                    recipient_words = index..end + usize::from(parts.get(end) == Some(&"members"));
                    return Some((qualifier, noun(person)));
                }
                None
            });
        // Ignore only the recipient phrase. A staff manifest can also
        // be shared with staff.
        let groups = [
            &["passenger", "passengers", "travellers", "travelers"][..],
            &["employees", "staff", "employee"],
            &["attendees", "attendance", "guests", "participants"],
            &["customers", "clients"],
            &["members"],
        ];
        let group = groups
            .iter()
            .find(|group| {
                parts
                    .iter()
                    .enumerate()
                    .any(|(i, word)| !recipient_words.contains(&i) && group.contains(word))
            })
            .map(|group| group[0]);
        // A group can qualify the document ("contractor directory") or
        // the field ("contractor names in a directory"). Ignore bare fields.
        // Look past "full", "visible" or "first and last" to the owner of the names.
        let subject_before = |i: usize| {
            // "Legal names" are a kind of name, but a "Legal directory" or
            // "Legal emails" belong to the Legal team.
            let descriptor = |word: &str| match word {
                "full" | "first" | "last" | "visible" | "legible" | "readable" | "real"
                | "personal" => true,
                "legal" => FIELDS[0].contains(&parts[i]),
                _ => false,
            };
            let mut before = &parts[..i];
            loop {
                before = match before {
                    // "Clearly visible" is one descriptor; "family visible" is not.
                    [
                        rest @ ..,
                        "clearly" | "plainly" | "publicly" | "easily" | "readily" | "directly"
                        | "partially" | "partly" | "fully" | "barely",
                        "visible" | "legible" | "readable",
                    ] => rest,
                    [rest @ .., word] if descriptor(word) => rest,
                    [rest @ .., word, "and" | "or"] if descriptor(word) => &before[..=rest.len()],
                    _ => break,
                };
            }
            match before {
                [.., owner, "s"] => Some(*owner),
                []
                | [
                    ..,
                    "|" | "a" | "an" | "the" | "our" | "my" | "your" | "this" | "that" | "any"
                    | "each" | "every" | "all" | "both" | "their" | "only" | "just" | "on" | "in"
                    | "of" | "from" | "and" | "or" | "attached" | "enclosed" | "uploaded",
                ] => None,
                [.., word] if REDACTION.contains(word) || SHARING.contains(word) => None,
                [.., qualifier] => Some(*qualifier),
            }
        };
        let group = group
            .or_else(|| {
                let i = parts
                    .iter()
                    .position(|word| matches!(*word, "manifest" | "directory"))?;
                match &parts[i + 1..] {
                    ["of", "the" | "our" | "a" | "an", subject, ..] | ["of", subject, ..] => {
                        return Some(*subject);
                    }
                    _ => {}
                }
                let is_field =
                    |i: &usize| FIELDS.iter().any(|aliases| aliases.contains(&parts[*i]));
                let field_owner =
                    |range: std::ops::Range<usize>| range.filter(is_field).find_map(subject_before);
                let sentence = |i: usize| {
                    let ends = |pair: &[&str]| pair == ["|", "|"];
                    let start = parts[..i].windows(2).rposition(ends).map_or(0, |n| n + 2);
                    let end = parts[i..].windows(2).position(ends);
                    start..end.map_or(parts.len(), |n| i + n)
                };
                // The first sentence that says which fields to redact. Only its
                // clauses that ask for redaction can name the owner.
                let redacted_owner = || {
                    let range = (0..parts.len())
                        .filter(|i| REDACTION.contains(&parts[*i]))
                        .map(sentence)
                        .find(|range| range.clone().any(|i| is_field(&i)))?;
                    let mut start = range.start;
                    parts[range].split(|word| *word == ";").find_map(|clause| {
                        let clause_start = start;
                        start += clause.len() + 1;
                        let redacts = clause.iter().enumerate().any(|(i, word)| {
                            REDACTION.contains(word)
                                && !matches!(clause[..i].last(), Some(&("not" | "never" | "t")))
                        });
                        redacts
                            .then(|| field_owner(clause_start..clause_start + clause.len()))
                            .flatten()
                    })
                };
                // "Personal" names the document only when the redaction names
                // no owner. Names mentioned elsewhere are weaker evidence.
                subject_before(i)
                    .or_else(redacted_owner)
                    .or_else(|| {
                        parts[..i]
                            .last()
                            .copied()
                            .filter(|word| *word == "personal")
                    })
                    .or_else(|| field_owner(0..parts.len()))
                    .or((parts[i] == "manifest").then_some("passenger"))
            })
            .map(|group| {
                // Treat "contractors' directory" and "directory of contractors"
                // like "contractor directory", without shortening "business".
                group
                    .strip_suffix('s')
                    .filter(|stem| stem.len() > 2 && !stem.ends_with(['s', 'u', 'i']))
                    .unwrap_or(group)
                    .to_owned()
            });
        // An empty set of recognised fields is not a wildcard. Only a
        // question asking what to hide can use a field-specific rule.
        let open_fields = parts.iter().enumerate().any(|(i, word)| {
            REDACTION.contains(word)
                && parts[..i].iter().any(|w| matches!(*w, "what" | "which"))
                && matches!(
                    parts.get(i + 1).copied(),
                    None | Some("|" | "in" | "on" | "from" | "before" | "when" | "for")
                )
                && (!parts[..i].contains(&"which")
                    || any(tokens, &["fields", "details", "information"]))
        });
        let fields: HashSet<_> = FIELDS
            .iter()
            .enumerate()
            .filter_map(|(i, aliases)| any(tokens, aliases).then_some(i))
            .collect();
        (group.is_some()
            || !fields.is_empty()
            || (open_fields && tokens.contains("directory"))
            || any(tokens, &["contacts", "personal", "people"]))
        .then_some(Self {
            group,
            fields,
            open_fields,
            recipient,
        })
    }

    fn compatible(&self, rule: &Self) -> bool {
        (rule.group.is_none() || rule.group == self.group)
            && (self.open_fields || !self.fields.is_empty())
            && self.fields.is_subset(&rule.fields)
            && self
                .recipient
                .as_ref()
                .zip(rule.recipient.as_ref())
                .is_none_or(|(a, b)| {
                    a.1 == b.1 && a.0.as_ref().zip(b.0.as_ref()).is_none_or(|(x, y)| x == y)
                })
    }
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

const DEBUGGING: &[&str] = &["debug", "failing", "error", "crash", "fix", "exception"];
const PLATFORMS: &[&str] = &["ios", "android", "windows", "macos", "linux", "ipados"];

#[derive(Clone, Copy)]
enum PastDeployment {
    Day(time::Date),
    Period,
}

// A year can be part of a build number or the name of the feature it ships.
// Only a date phrase such as "in 2025" or "during March 2025" dates the event.
fn past_deployment(query: &str, parts: &[&str], today: time::Date) -> Option<PastDeployment> {
    // A date can follow the deployment itself or its destination.
    // Do not attach a feature's introduction date to the deployment.
    // An adverb may sit between them: "ran successfully on Atlas".
    // List the adverbs, because "Italy" and "Grammarly" also end in "ly".
    let adverb = |word: &str| {
        matches!(
            word,
            "successfully"
                | "briefly"
                | "initially"
                | "originally"
                | "previously"
                | "recently"
                | "finally"
                | "temporarily"
                | "partially"
                | "fully"
                | "correctly"
                | "properly"
                | "safely"
                | "reliably"
                | "continuously"
                | "constantly"
                | "consistently"
                | "intermittently"
                | "smoothly"
                | "cleanly"
                | "automatically"
                | "manually"
                | "quietly"
                | "publicly"
                | "internally"
                | "officially"
                | "only"
                | "daily"
        )
    };
    // In "deployed on Atlas for customers whose client was installed on
    // Windows", the second verb describes the customers. "Deployed for
    // customers and ran" returns to the build.
    let describes_customers = |before: &[&str]| {
        let main = before.iter().enumerate().position(|(i, word)| {
            matches!(
                *word,
                "ran" | "deployed" | "installed" | "shipped" | "running" | "live" | "released"
            ) && !matches!(
                before.get(i + 1),
                Some(&("build" | "version" | "release" | "revision"))
            )
        });
        main.is_some_and(|main| {
            let rest = &before[main + 1..];
            // "Once it ran" returns to the build, unless "it" can be
            // something of the customers': "whose client broke once it ran".
            let returns = |i: &usize| match rest[*i] {
                "and" | "or" | "but" | "then" | "when" | "while" | "before" | "after" => true,
                "once" | "until" | "since" => {
                    rest.get(i + 1) == Some(&"it")
                        && !rest[..*i].iter().any(|w| matches!(*w, "who" | "whose"))
                }
                _ => false,
            };
            let start = (0..rest.len()).rfind(returns).map_or(0, |i| i + 1);
            rest[start..]
                .iter()
                .any(|word| matches!(*word, "who" | "whose" | "for" | "with"))
        })
    };
    let follows = |context: &[&str], verbs: &[&str]| {
        // Length of the context without its trailing adverbs.
        let trimmed = |context: &[&str]| {
            context
                .iter()
                .rposition(|word| !adverb(word))
                .map_or(0, |i| i + 1)
        };
        let ends_with_verb = |context: &[&str]| {
            matches!(
                &context[..trimmed(context)],
                [before @ .., verb] if verbs.contains(verb) && !describes_customers(before)
            )
        };
        // "Deployed on Atlas" or "deployed on only Atlas".
        let ends_with_destination = |context: &[&str]| {
            let before = &context[..context.len().saturating_sub(1)];
            matches!(
                &before[..trimmed(before)],
                [rest @ .., "in" | "on" | "to" | "at"] if ends_with_verb(rest)
            )
        };
        // Try the full context before dropping a trailing adverb: a
        // destination can be called "Daily".
        let mut context = context;
        loop {
            if ends_with_verb(context) || ends_with_destination(context) {
                return true;
            }
            match context {
                [rest @ .., last] if adverb(last) => context = rest,
                _ => return false,
            }
        }
    };
    let event = |context: &[&str]| {
        context.is_empty() || follows(context, &["ran", "deployed", "installed", "shipped"])
    };
    // Preserve the separators to validate a calendar date before treating
    // "deployed on 2025-11-15" as history, including earlier this year.
    if query.contains('-') {
        let dated: Vec<_> = query
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .filter(|s| !s.is_empty())
            .collect();
        let format = time::macros::format_description!("[year]-[month]-[day]");
        for (i, pair) in dated.windows(2).enumerate() {
            if pair[0] == "on"
                && event(&dated[..i])
                && let Ok(day) = time::Date::parse(pair[1], format)
                && day < today
            {
                return Some(PastDeployment::Day(day));
            }
        }
    }
    let current_year = today.year();
    let present = parts
        .iter()
        .any(|w| matches!(*w, "is" | "are" | "has" | "have"));
    parts.iter().enumerate().find_map(|(i, word)| {
        let year = word.parse::<i32>().ok()?;
        if word.len() != 4 || !(1900..=current_year).contains(&year) {
            return None;
        }
        let written_date = |day: &str, month: &str| {
            let text = format!("{day} {month} {year}");
            let long = time::macros::format_description!(
                "[day padding:none] [month repr:long case_sensitive:false] [year]"
            );
            let short = time::macros::format_description!(
                "[day padding:none] [month repr:short case_sensitive:false] [year]"
            );
            time::Date::parse(&text, long).or_else(|_| time::Date::parse(&text, short))
        };
        if let [context @ .., "on", first, second] = &parts[..i] {
            // A date on a feature ("rules introduced on ...") cannot date
            // the build. Check both written orders against the calendar.
            let (day, month) = if first.parse::<u8>().is_ok() {
                (first, second)
            } else {
                (second, first)
            };
            if let Ok(date) = written_date(day, month) {
                return (date < today && event(context)).then_some(PastDeployment::Day(date));
            }
        }
        let mut before = &parts[..i];
        let mut past_month = false;
        if let [prefix @ .., month] = before {
            if let Ok(start) = written_date("1", month) {
                if start > today {
                    return None;
                }
                past_month = start.month() != today.month();
                before = prefix;
            } else if matches!(*month, "early" | "mid" | "late") && year != current_year {
                before = prefix;
            }
        }
        // A bare current year is ambiguous; an earlier month this year is not.
        if year == current_year && !past_month && before.last() != Some(&"before") {
            return None;
        }
        let context = match before {
            [rest @ .., "in" | "during" | "by" | "before" | "throughout"]
            | [rest @ .., "as", "of"] => rest,
            _ => return None,
        };
        // An earlier month this year must date the deployment itself.
        let running = follows(context, &["running", "live", "released"]);
        if year == current_year && past_month && !event(context) && !running {
            return None;
        }
        // In a present-tense question, "rules introduced in 2025" dates
        // the rules. Accept a leading date or one attached to the verb.
        (!present || event(context)).then_some(PastDeployment::Period)
    })
}

#[derive(Clone, Copy)]
enum Task {
    History,
    Deployment,
    Debugging,
    Review,
    Planning,
    Research,
    Writing,
    Resuming,
    Development,
    General,
}

impl Task {
    fn classify(tokens: &HashSet<String>, history: bool, runtime: bool) -> Self {
        if history {
            Self::History
        } else if any(
            tokens,
            &[
                "draft",
                "rewrite",
                "reword",
                "proofread",
                "compose",
                "wording",
            ],
        ) || (any(tokens, &["write", "writing", "reply", "respond"])
            && any(
                tokens,
                &[
                    "email", "letter", "message", "response", "post", "note", "copy", "slack",
                    "update", "report",
                ],
            ))
        {
            Self::Writing
        } else if any(tokens, &["resume", "resuming", "continue", "handover"])
            || (tokens.contains("left") && tokens.contains("off"))
            || (tokens.contains("pick") && tokens.contains("up"))
        {
            Self::Resuming
        } else if runtime || any(tokens, &["deploy", "rollout", "release", "publish"]) {
            Self::Deployment
        } else if any(tokens, DEBUGGING) {
            Self::Debugging
        } else if any(tokens, &["review", "reviews", "audit", "security", "diff"]) {
            Self::Review
        } else if any(
            tokens,
            &[
                "plan",
                "planning",
                "prioritise",
                "promised",
                "promise",
                "pending",
                "due",
                "remind",
                "roadmap",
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
            Self::Planning | Self::Resuming => matches!(kind, "task" | "decision"),
            Self::Writing => kind == "preference",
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
    quantity: bool,
    reading_target: Vec<String>,
    reading_owners: Vec<Vec<String>>,
    read_only: bool,
    expansion: Vec<&'static str>,
    disclosure: Option<Disclosure>,
    redaction_retry: bool,
    runtime: bool,
    past_deployment: Option<PastDeployment>,
    activation: bool,
    app_targets: HashSet<String>,
    platforms: HashSet<String>,
    pub(crate) now: OffsetDateTime,
}

impl Intent {
    pub(crate) fn resolves_facts(&self) -> bool {
        !matches!(self.task, Task::History)
    }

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
        let disclosure = Disclosure::parse(query, &tokens);
        let now = date(now).unwrap_or_else(OffsetDateTime::now_utc);
        let years = tokens
            .iter()
            .filter(|s| {
                s.len() == 4
                    && s.parse::<u32>()
                        .is_ok_and(|year| (1900..=2100).contains(&year))
            })
            .count();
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
        // Read the tense at the deployment verb. Ignore both introductory
        // wording ("I was asked which") and follow-ups ("and when?").
        let lower = query.to_lowercase();
        let parts: Vec<_> = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        let before_after = parts.windows(3).any(|w| w == ["before", "and", "after"]);
        let comparison = comparison || before_after;
        let deployment = parts
            .iter()
            .position(|word| matches!(*word, "deployed" | "installed" | "running"));
        let clause = &parts[..deployment.unwrap_or(parts.len())];
        let past = clause
            .iter()
            .rev()
            .take_while(|word| !matches!(**word, "what" | "which" | "when" | "where" | "how"))
            .any(|word| matches!(*word, "was" | "were"));
        let past_deployment = if (!present || comparison)
            && years > 0
            && any(
                &tokens,
                &["ran", "deployed", "installed", "shipped", "before"],
            ) {
            past_deployment(&lower, &parts, now.date())
        } else {
            None
        };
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
                ],
            ) || past
                || (tokens.contains("old")
                    && any(&tokens, &["what", "which"])
                    && any(
                        &tokens,
                        &["limit", "limits", "reading", "readings", "values"],
                    ))
                || before_after
                || (comparison && years >= 2)
                || (years > 0 && any(&tokens, &["back", "did", "between"]))
                || past_deployment.is_some());
        // A fix can qualify the build being requested. A question about
        // the cause of a build error still needs debugging evidence.
        let asking_deployment = (deployment.is_some()
            || (tokens.contains("production") && any(&tokens, &["build", "version", "release"])))
            && clause.iter().any(|word| matches!(*word, "what" | "which"))
            && clause
                .iter()
                .any(|word| matches!(*word, "is" | "are" | "has" | "have"))
            && !any(&tokens, &["cause", "causes", "causing"]);
        let runtime = !history
            && (asking_deployment || !any(&tokens, DEBUGGING))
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
        let mut task = Task::classify(&tokens, history, runtime);
        if matches!(task, Task::Planning)
            && lower.contains("remind me ")
            && any(&tokens, &["how", "what", "which", "whether"])
            && !any(&tokens, &["due", "promised", "pending", "tomorrow"])
        {
            task = Task::General;
        }
        let activation = !history
            && any(&tokens, &["is", "has", "have", "are", "did", "does", "was"])
            && (any(
                &tokens,
                &[
                    "live",
                    "enabled",
                    "activated",
                    "available",
                    "switched",
                    "shipped",
                ],
            ) || lower.contains("rolled out"));
        let current = !history
            && (runtime
                || present
                || activation
                || lower.contains("next step")
                || tokens.contains("yet")
                || (tokens.contains("where") && any(&tokens, &["can", "see", "find", "check"])));
        let comparing = history && comparison;
        let safety = any(&tokens, &["safe", "safely", "safety", "dangerous", "risk"]);
        let quantity = !history
            && (["how many", "how long", "how much", "how often", "how far"]
                .iter()
                .any(|s| lower.contains(s))
                || any(
                    &tokens,
                    &[
                        "allowance",
                        "quota",
                        "cap",
                        "budget",
                        "budgets",
                        "limit",
                        "limits",
                        "limited",
                        "ceiling",
                        "headroom",
                        "numbers",
                    ],
                ));
        let read_only = (lower.contains('?')
            || any(
                &tokens,
                &["how", "what", "which", "where", "when", "does", "why"],
            ))
            && !safety
            && !any(&tokens, relevance::MUTATIONS);
        let mut expansion = Vec::new();
        if quantity
            && any(
                &tokens,
                &[
                    "allowed",
                    "allowance",
                    "quota",
                    "budget",
                    "budgets",
                    "ceiling",
                    "headroom",
                    "limited",
                    "wait",
                    "waits",
                ],
            )
        {
            expansion.push("limit");
        }
        if quantity && any(&tokens, &["calls", "requests", "runs", "tries"]) {
            expansion.push("attempts");
        }
        if quantity
            && (any(&tokens, &["extractions", "extraction"])
                || (any(&tokens, &["saving", "recording", "save", "record", "hooks"])
                    && any(
                        &tokens,
                        &["memory", "memories", "sessions", "session", "conversations"],
                    )))
        {
            expansion.push("capture");
        }
        if quantity
            && any(
                &tokens,
                &[
                    "laptop",
                    "desktop",
                    "computers",
                    "computer",
                    "machines",
                    "devices",
                ],
            )
        {
            expansion.push("machine");
        }
        let mut terms: HashSet<_> = tokens
            .into_iter()
            .filter(|s| {
                !crate::repository::FTS_STOPWORDS.contains(&s.as_str())
                    && !(current && matches!(s.as_str(), "whether" | "needs" | "doing"))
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
        terms.extend(expansion.iter().map(|s| s.to_string()));
        // An app qualifier is more specific than a shared product or site.
        let mut app_targets = HashSet::new();
        let mut platforms = HashSet::new();
        if runtime && any(&terms, &["app", "application"]) {
            for &platform in PLATFORMS {
                if terms.contains(platform) {
                    platforms.insert(platform.to_owned());
                }
            }
            for (i, word) in parts.iter().enumerate() {
                if !matches!(*word, "app" | "application") {
                    continue;
                }
                // Both "iOS and Android app" and "iOS app and Android app".
                let mut names = parts[..i].iter().rev().copied();
                while let Some(name) = names.next() {
                    if platforms.contains(name) || matches!(name, "and" | "or") {
                        continue;
                    }
                    if !terms.contains(name)
                        || RUNTIME.contains(&name)
                        || matches!(name, "desktop" | "mobile" | "app" | "application")
                    {
                        break;
                    }
                    app_targets.insert(name.to_owned());
                    if !matches!(names.next(), Some("and" | "or")) {
                        break;
                    }
                }
            }
        }
        Self {
            terms,
            quantity,
            reading_target: relevance::reading_target(&parts),
            reading_owners: relevance::reading_owners(&parts),
            expansion,
            read_only,
            app_targets,
            platforms,
            comparing,
            safety,
            disclosure,
            redaction_retry: false,
            task,
            current,
            runtime,
            past_deployment,
            activation,
            now,
        }
    }

    // The lexical leg may otherwise miss a deployment record phrased as a
    // runtime observation. Keep the original prompt for the semantic leg.
    pub(crate) fn expand(&self, text: &mut String) {
        for term in &self.expansion {
            text.push(' ');
            text.push_str(term);
        }
        if self.runtime {
            text.push_str(" deployed runtime installed");
        }
        if self.activation {
            text.push_str(" enabled activated");
            if any(&self.terms, &["limit", "cap"]) {
                text.push_str(" limit cap");
            }
        }
    }

    /// Whether `content` is a disclosure rule this question can rely on.
    pub(crate) fn has_rule(&self, content: &str) -> bool {
        self.disclosure.as_ref().is_some_and(|query| {
            Disclosure::parse(content, &words(content)).is_some_and(|rule| query.compatible(&rule))
        })
    }

    /// A narrow keyword retry for a paraphrase below the semantic threshold.
    /// Do not relax that threshold for the rest of the workspace.
    pub(crate) fn redaction_query(&self) -> Option<(String, Self)> {
        if self.runtime || self.disclosure.is_none() {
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
            || [
                "has been superseded",
                "has expired",
                "is obsolete",
                "is no longer valid",
            ]
            .iter()
            .any(|phrase| {
                matches!(
                    last.strip_suffix(phrase).map(str::trim_end),
                    Some(
                        "this"
                            | "this rule"
                            | "this record"
                            | "this instruction"
                            | "this policy"
                            | "this decision"
                            | "this period"
                            | "this guidance"
                            | "this checklist"
                            | "this note"
                            | "this information"
                            | "this fact"
                            | "this version"
                    )
                )
            })
    }

    // Only a bare build observation can omit qualifiers. An unexplained
    // name could be another product, even when the fact key was reused.
    fn abbreviated_build(&self, text: &HashSet<String>) -> bool {
        self.app_targets.len() <= 1
            && self.platforms.len() <= 1
            && any(text, RUNTIME)
            && text.iter().all(|word| {
                self.app_targets.contains(word)
                    || PLATFORMS.contains(&word.as_str())
                    || RUNTIME.contains(&word.as_str())
                    || crate::repository::FTS_STOPWORDS.contains(&word.as_str())
                    || matches!(word.as_str(), "app" | "application" | "currently")
                    || commit_id(word)
                    || word.trim_start_matches('v').parse::<u64>().is_ok()
            })
    }

    pub(crate) fn prioritise(&self, found: &mut Vec<(Memory, &str)>, named: &HashSet<String>) {
        let qualified = !self.app_targets.is_empty() || !self.platforms.is_empty();
        if self.current {
            found.retain(|(m, _)| {
                // Check qualified builds for conflicting targets before ageing them out.
                (qualified || current_evidence(m, self.now, self.runtime))
                    && (!(self.activation || self.runtime)
                        || m.kind != "task"
                        || named.contains(&m.id))
            });
        }
        if self.resolves_facts() && !self.current {
            // A durable explanation (for example an old build failure) may also
            // have a key. Age explicit measurements, not general knowledge.
            found.retain(|(m, _)| {
                fact_key(m).is_none()
                    || m.metadata.get("value").is_none()
                    || current_evidence(m, self.now, false)
            });
        }
        if let Some(query) = &self.disclosure {
            found.retain(
                |(m, _)| match Disclosure::parse(&m.content, &words(&m.content)) {
                    Some(rule) => query.compatible(&rule),
                    None => !self.redaction_retry,
                },
            );
        }
        if self.redaction_retry {
            // A broad paraphrase cannot distinguish competing policies.
            if found.len() > 1 {
                found.clear();
            }
            return;
        }
        // Never transplant a claim from a different environment. A request
        // to compare environments is allowed to include either one.
        let environments: Vec<_> = ["staging", "production", "sandbox"]
            .into_iter()
            .filter(|e| self.terms.contains(*e))
            .collect();
        if let [environment] = environments.as_slice() {
            found.retain(|(m, _)| {
                m.kind == "constraint"
                    || named.contains(&m.id)
                    || words(&m.content).contains(*environment)
                    || words(m.title.as_deref().unwrap_or_default()).contains(*environment)
                    || m.tags.iter().any(|tag| tag == environment)
            });
        }
        let subject: HashSet<_> = self
            .terms
            .iter()
            .filter(|s| {
                !RUNTIME.contains(&s.as_str())
                    && !matches!(
                        s.as_str(),
                        "commit"
                            | "production"
                            | "sha"
                            | "server"
                            | "right"
                            | "desktop"
                            | "apps"
                            | "app"
                            | "application"
                            | "asked"
                    )
            })
            .cloned()
            .collect();
        // Re-rank the whole candidate window before budgeting. An old direct
        // match must be able to beat recent partial matches on a history query.
        let mut first_match = HashMap::new();
        let mut first_platform = HashMap::new();
        let mut ambiguous = HashSet::new();
        let mut targets = HashMap::new();
        let mut scores = HashMap::new();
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
            // A short deployment observation may carry the requested year
            // only in its provenance. Its edit date is not evidence of that year.
            if self.comparing
                && let Some(observed) = m
                    .metadata
                    .get("observed_at")
                    .and_then(|v| v.as_str())
                    .and_then(date)
            {
                text.insert(observed.year().to_string());
            }
            text.extend(words(m.summary.as_deref().unwrap_or_default()));
            for tag in &m.tags {
                text.extend(words(tag));
            }
            if self.runtime {
                let hits = if !qualified {
                    subject.intersection(&text).count()
                } else {
                    let current = current_evidence(m, self.now, true);
                    let direct = (self.app_targets.is_empty()
                        || !self.app_targets.is_disjoint(&text))
                        && (self.platforms.is_empty() || !self.platforms.is_disjoint(&text));
                    if let Some(key) = fact_key(m) {
                        // Without a platform in the question, a single observed
                        // platform is consistent. A second one makes the key unsafe.
                        let other_platform =
                            PLATFORMS.iter().filter(|&&p| text.contains(p)).any(|&p| {
                                if self.platforms.is_empty() {
                                    *first_platform.entry(key).or_insert(p) != p
                                } else {
                                    !self.platforms.contains(p)
                                }
                            });
                        if other_platform || (!direct && !self.abbreviated_build(&text)) {
                            ambiguous.insert(key.to_owned());
                        } else if current && direct {
                            let at = observed_at(m);
                            let first = first_match.entry(key.to_owned()).or_insert(at);
                            *first = (*first).min(at);
                        }
                    }
                    if !current {
                        continue;
                    }
                    usize::from(direct)
                };
                targets.insert(m.id.clone(), hits);
            }
            // Questions often use the singular or an adjective while the
            // evidence uses a plural or a noun ("useful" and "usefulness").
            if self.current || self.quantity {
                for term in &self.terms {
                    let plural = term
                        .strip_suffix('y')
                        .map(|s| format!("{s}ies"))
                        .unwrap_or_else(|| format!("{term}s"));
                    if term.len() > 2
                        && (text.contains(&plural)
                            || text.contains(&format!("{term}ness"))
                            || (fact_key(m).is_some()
                                && term.strip_suffix('s').is_some_and(|s| text.contains(s))))
                    {
                        text.insert(term.clone());
                    }
                }
            }
            let mut hits = self.terms.intersection(&text).count();
            // A short build report can carry the date only in its evidence.
            // Use the observed day, never the edit time or a partial date.
            if let Some(PastDeployment::Day(day)) = self.past_deployment
                && hits > 0
                && runtime_claim(m)
                && m.metadata
                    .get("observed_at")
                    .and_then(|v| v.as_str())
                    .and_then(date)
                    .is_some_and(|at| at.date() == day)
            {
                hits += 2;
            }
            if self.quantity && hits >= 2 {
                // A measure of the requested unit beats a date or a ticket
                // number that happens to occur in a matching note.
                let measure = measured_unit(&m.content, &self.terms);
                let rate = self.supports_rate(m);
                if measure || rate || text.iter().any(|s| s.parse::<u32>().is_ok()) {
                    hits += 1;
                }
                if (measure || rate) && authority(m).0 >= 2 && current_evidence(m, self.now, false)
                {
                    hits += 2;
                }
            }
            // Activation questions often name a numeric threshold and a
            // subject, while the observation states the resulting limit.
            if self.activation
                && hits >= 2
                && authority(m).0 >= 2
                && (any(
                    &text,
                    &[
                        "enabled",
                        "activated",
                        "available",
                        "installed",
                        "live",
                        "deployed",
                        "disabled",
                    ],
                ) || self
                    .terms
                    .intersection(&text)
                    .any(|t| t.parse::<u32>().is_ok()))
            {
                hits = hits.max(3);
            }
            scores.insert(m.id.clone(), hits);
        }
        // Keep a short successor for normal authority and date reconciliation
        // only when the earlier observations identify a single target.
        if qualified {
            found.retain(|(m, _)| {
                let Some(hits) = targets.get(&m.id) else {
                    return false;
                };
                *hits > 0
                    || (numbered_build(m)
                        && fact_key(m).is_some_and(|key| {
                            !ambiguous.contains(key)
                                && first_match.get(key).is_some_and(|at| observed_at(m) > *at)
                        }))
            });
        }
        if self.resolves_facts() && found.iter().any(|(m, _)| fact_key(m).is_some()) {
            // A revision can omit the subject named in earlier evidence.
            // Transfer only the matching score within a declared fact, never
            // the old content or its authority.
            let mut winners = HashMap::new();
            for (m, _) in found.iter() {
                if let Some(key) = fact_key(m) {
                    let score = (authority(m).0, observed_at(m));
                    let best = winners
                        .entry(key.to_owned())
                        .or_insert((m.id.clone(), score));
                    if score > best.1 {
                        *best = (m.id.clone(), score);
                    }
                }
            }
            found.retain(|(m, _)| {
                let Some(key) = fact_key(m) else {
                    return true;
                };
                let winner = &winners[key].0;
                if *winner == m.id {
                    return true;
                }
                if supported.contains(&m.id) {
                    supported.insert(winner.clone());
                }
                if self.runtime {
                    targets.insert(winner.clone(), targets[winner].max(targets[&m.id]));
                }
                scores.insert(winner.clone(), scores[winner].max(scores[&m.id]));
                false
            });
        }
        // Source authority only breaks ties after identifying the requested
        // target. A generic "app version" match cannot name a platform.
        if self.runtime && !subject.is_empty() {
            let required = targets.values().copied().max().unwrap_or_default().max(1);
            found.retain(|(m, _)| {
                targets[&m.id] >= required || (self.app_targets.is_empty() && named.contains(&m.id))
            });
        }
        // A current runtime report covering every subject term outranks
        // old, unkeyed observations on that same question. This does not
        // retire decisions, constraints or any explicit historical lookup.
        if self.current
            && self.terms.len() >= 2
            && found
                .iter()
                .any(|(m, _)| authority(m).0 == 5 && scores[&m.id] >= self.terms.len())
        {
            found.retain(|(m, _)| {
                m.kind != "observation"
                    || named.contains(&m.id)
                    || authority(m).0 > 2
                    || observed_at(m).is_some_and(|v| self.now - v < time::Duration::hours(72))
            });
        }
        let best = found
            .iter()
            .map(|(m, _)| scores[&m.id])
            .max()
            .unwrap_or_default();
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
                || (covered >= 2 && covered + 2 >= best && supported.contains(&m.id)
                    && self.task.favours(&m.kind) && !self.runtime && !self.current)
                || (self.runtime && runtime_claim(m) && covered >= 1)
                || (matches!(self.task, Task::Planning) && m.kind == "task" && covered >= 1)
        });
        if self.resolves_facts() && !self.safety {
            replacements::suppress_old_rates(found, named, &self.terms, self.now);
        }
        if !self.current {
            found.sort_by_cached_key(|(m, _)| {
                std::cmp::Reverse((
                    named.contains(&m.id),
                    self.quantity
                        && scores[&m.id] >= 3
                        && authority(m).0 >= 2
                        && self.supports_rate(m),
                    scores[&m.id] >= 2 && self.task.favours(&m.kind) && supported.contains(&m.id),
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
                        Task::Resuming => "handover",
                        Task::Writing => "writing",
                        Task::Research => "research",
                        _ => return None,
                    }
                ));
            }
            return None;
        }
        let (rank, label) = authority(m);
        let basis = if m.metadata["evidence"] == "session" {
            "reported"
        } else if m.metadata.get("observed_at").is_some() {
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

pub(crate) fn valid_now(m: &Memory, now: OffsetDateTime) -> bool {
    m.archived_at.is_none()
        && m.valid_from
            .as_deref()
            .is_none_or(|v| date(v).is_some_and(|start| start <= now))
        && m.valid_until
            .as_deref()
            .is_none_or(|v| date(v).is_some_and(|end| end > now))
}

pub(crate) fn current_evidence(m: &Memory, now: OffsetDateTime, runtime: bool) -> bool {
    let Some(observed) = observed_at(m) else {
        return false;
    };
    let age = now - observed;
    valid_now(m, now)
        && !age.is_negative()
        && m.knowledge_state.warning().is_none()
        && (!matches!(m.kind.as_str(), "fact" | "note") || age < time::Duration::days(90))
        && !((m.metadata.get("evidence").and_then(|v| v.as_str()) == Some("runtime")
            || (runtime && runtime_claim(m)))
            && age >= time::Duration::hours(72))
}

pub(crate) fn observed_at(m: &Memory) -> Option<OffsetDateTime> {
    match m.metadata.get("observed_at") {
        Some(v) => date(v.as_str()?),
        None => date(&m.updated_at),
    }
}

// These are provenance declarations, never a live check by Clio. Do not
// grant authority to content merely because it claims to be verified.
pub(crate) fn authority(m: &Memory) -> (u8, &'static str) {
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
            Some("session") => return (2, "session report"),
            Some("inference") => return (0, "inference"),
            _ => return (1, "source record"),
        }
    }
    (0, "unverified")
}

fn commit_id(token: &str) -> bool {
    (7..=40).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_hexdigit())
        && token.bytes().any(|b| b.is_ascii_digit())
}

// Ranking words discard single digits. Check the original observation so
// "Build 5 deployed" can replace a version but "Build deployed" cannot.
fn numbered_build(m: &Memory) -> bool {
    std::iter::once(m.content.as_str())
        .chain(m.title.as_deref())
        .chain(m.summary.as_deref())
        .any(|text| {
            let mut label = false;
            for token in text
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
            {
                if commit_id(token)
                    || (label && token.parse::<u64>().is_ok())
                    || token
                        .strip_prefix(['v', 'V'])
                        .is_some_and(|n| n.parse::<u64>().is_ok())
                {
                    return true;
                }
                label = matches!(
                    token.to_ascii_lowercase().as_str(),
                    "version" | "build" | "revision" | "release"
                );
            }
            false
        })
        || revision(m)
}

fn revision(m: &Memory) -> bool {
    has_revision(m.summary.as_deref().unwrap_or(&m.content))
}

pub(crate) fn has_revision(text: &str) -> bool {
    text.split_whitespace().any(|s| {
        let token = s.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        commit_id(token)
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

#[cfg(test)]
mod tests {
    #[test]
    fn an_earlier_month_this_year_dates_the_deployment() {
        let today = time::macros::date!(2026 - 12 - 21);
        let dated = |query: &str| {
            let parts: Vec<_> = query.split(' ').collect();
            super::past_deployment(query, &parts, today).is_some()
        };
        assert!(dated("which build ran on atlas in march 2026"));
        assert!(!dated("which build ran on atlas in december 2026"));
        assert!(!dated("which build ran on atlas in 2026"));
        assert!(dated("what version was running on atlas in march 2026"));
        assert!(dated("which build was released in march 2026"));
        assert!(dated("which build ran successfully on atlas in march 2026"));
        assert!(dated("which build was deployed successfully in march 2026"));
        assert!(dated("what was running on atlas briefly in march 2026"));
        // A destination or product ending in "ly" is not an adverb.
        assert!(dated("which build ran successfully in italy in march 2026"));
        assert!(dated("which build ran in italy in march 2026"));
        // A destination can share its name with a listed adverb.
        assert!(dated("which build ran on daily in march 2026"));
        assert!(dated("which build ran on daily briefly in march 2026"));
        assert!(dated("which build ran continuously on atlas in march 2026"));
        assert!(dated(
            "which build was deployed automatically only on atlas in march 2026"
        ));
        assert!(dated("which build ran on atlas briefly only in march 2026"));
        assert!(dated(
            "which build was deployed to only atlas in march 2026"
        ));
        assert!(dated("which build ran on only daily in march 2026"));
        assert!(!dated(
            "which build is deployed on atlas for customers who installed grammarly in march 2025"
        ));
        // The month dates the customers' own installation, not the build.
        for customers in [
            "whose client was installed on only windows",
            "whose client was installed on windows",
            "with clients installed on windows",
        ] {
            for main in ["is deployed", "is running", "ran"] {
                let query =
                    format!("which build {main} on atlas for customers {customers} in march 2026");
                assert!(!dated(&query), "{query}");
            }
        }
        assert!(!dated(
            "which build is deployed on atlas for customers whose client was installed on only windows in march 2025"
        ));
        // A clause inside the customers' description does not end it.
        for customers in [
            "who have been active since their client was installed",
            "who upgraded once their client was installed",
            "who waited until their client was installed",
            "whose client broke once it was installed",
            "with clients active since they were installed",
        ] {
            let query = format!(
                "which build is deployed on atlas for customers {customers} on windows in march 2026"
            );
            assert!(!dated(&query), "{query}");
        }
        // These verbs still belong to the deployment being asked about.
        for query in [
            "which build was deployed for customers and ran on atlas in march 2026",
            "which deployed build for customers ran on atlas in march 2026",
            "which build was deployed for customers on atlas when it shipped in march 2026",
            "which build was deployed for customers once it ran on atlas in march 2026",
            "which build was running for customers until it shipped in march 2026",
            "which build was live for customers since it was deployed in march 2026",
        ] {
            assert!(dated(query), "{query}");
        }
        // The month dates the rules, not the build.
        assert!(!dated(
            "which build ran on atlas for the rules introduced in march 2026"
        ));
        assert!(!dated(
            "which build ran on atlas for the rules introduced quietly in march 2026"
        ));
    }

    #[test]
    fn a_name_modifier_keeps_the_group_before_it() {
        let group = |rule: &str| {
            let tokens = rule
                .to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .map(str::to_owned)
                .collect();
            super::Disclosure::parse(rule, &tokens).unwrap().group
        };
        for names in [
            "full names",
            "first and last names",
            "visible full names",
            "legal names",
            "names",
        ] {
            let rule = |owner: &str| {
                format!("Redact {owner}{names} from a directory screenshot before sharing it")
            };
            assert_eq!(group(&rule("contractor ")).as_deref(), Some("contractor"));
            assert_eq!(group(&rule("contractor's ")).as_deref(), Some("contractor"));
            assert_eq!(group(&rule("")), None);
            for word in ["both ", "their ", "only ", "all "] {
                assert_eq!(group(&rule(word)), None, "{word}{names}");
            }
        }
        for (rule, expected) in [
            (
                "Redact all publicly visible full names from a directory screenshot",
                None,
            ),
            (
                "Redact clearly visible full names from a directory screenshot",
                None,
            ),
            (
                "Redact contractor clearly visible names from a directory screenshot",
                Some("contractor"),
            ),
            (
                "Redact clearly visible and legible names from a directory screenshot",
                None,
            ),
            (
                "Redact family visible names from a directory screenshot",
                Some("family"),
            ),
            (
                "Redact names from the Legal directory screenshot",
                Some("legal"),
            ),
            (
                "Redact full legal names from the Legal directory screenshot",
                Some("legal"),
            ),
            (
                "Redact Legal emails from a directory screenshot",
                Some("legal"),
            ),
            (
                "Redact contractor names from the full directory screenshot",
                Some("contractor"),
            ),
            (
                "Redact contractor names from the real directory screenshot",
                Some("contractor"),
            ),
            (
                "Redact contractor names from the personal directory screenshot",
                Some("contractor"),
            ),
            (
                "Redact names from the personal directory screenshot",
                Some("personal"),
            ),
            ("Redact names from the real directory screenshot", None),
            (
                "Project names are already public. Redact names from the personal directory screenshot",
                Some("personal"),
            ),
            (
                "Do not post the personal directory screenshot as it is. Redact contractor names",
                Some("contractor"),
            ),
            (
                "For the personal directory screenshot, redact emails, contractor names",
                Some("contractor"),
            ),
            (
                "For the personal directory screenshot, redact names; specifically, redact contractor names",
                Some("contractor"),
            ),
            (
                "Redact names from the personal directory screenshot; project names are already public",
                Some("personal"),
            ),
            (
                "Redact names from the personal directory screenshot; do not redact project names",
                Some("personal"),
            ),
            (
                "Redact names from a contractor's personal directory screenshot",
                Some("contractor"),
            ),
            (
                "Redact names from the contractor real directory screenshot",
                Some("contractor"),
            ),
        ] {
            let rule = format!("{rule} before sharing it");
            assert_eq!(group(&rule).as_deref(), expected, "{rule}");
        }
        // Another sentence about names does not change whose directory it is.
        for other in [
            "Project names are already public.",
            "Do not redact project names.",
        ] {
            let rule = format!(
                "Redact names from the personal directory screenshot before sharing it. {other}"
            );
            assert_eq!(group(&rule).as_deref(), Some("personal"), "{rule}");
        }
    }
}
