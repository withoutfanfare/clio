//! A manual observation is previewed before the ordinary memory write.
use super::{ClioError, Result, now_utc, project, sensitive};
use crate::{capture::Observation, models::RememberInput, validate};
use sha2::{Digest, Sha256};

pub(crate) const DESKTOP_SOURCE: &str = "desktop-check";

/// Prepare an append-only reading. A new check never rewrites the old source,
/// and resending the same preview cannot create a second copy.
pub fn prepare_reading(
    namespace: &str,
    key: &str,
    value: &str,
    source: &str,
    observed_at: Option<&str>,
) -> Result<RememberInput> {
    if project(namespace)? != namespace
        || namespace
            .strip_prefix("project:")
            .is_none_or(|name| name.trim() != name)
        || namespace.chars().any(char::is_control)
        || sensitive(namespace)
    {
        return Err(ClioError::Validation("Choose a project workspace.".into()));
    }
    let key = key.trim();
    let value = value.trim();
    let source = source.trim();
    if source.is_empty() || source.chars().count() > 100 || source.chars().any(char::is_control) {
        return Err(ClioError::Validation(
            "Give a short source for the check.".into(),
        ));
    }
    let title = key.replace(['-', '_'], " ").replace('.', " · ");
    let content = format!("{title} — {value}\nChecked in {source}");
    let at = observed_at.map(str::to_owned).unwrap_or_else(now_utc);
    let reading = Observation::checked(key, value, "observation", Some(&at), &content)
        .filter(|_| !sensitive(&title) && !sensitive(source) && !sensitive(value))
        .ok_or_else(|| {
            ClioError::Validation(
                "Check the fact key, value and date. Omit private details and links.".into(),
            )
        })?;
    // Different values reported at the same time must remain visible as a
    // disagreement. The note about where we checked is not a new reading.
    let identity = serde_json::to_vec(&(namespace, key, value, &reading.observed_at))?;
    let input = RememberInput {
        namespace: namespace.into(),
        kind: "fact".into(),
        title: Some(title),
        content,
        source: Some(DESKTOP_SOURCE.into()),
        source_ref: Some(format!("reading:{:x}", Sha256::digest(identity))),
        metadata: serde_json::to_value(reading)?,
        importance: 3,
        tags: vec![],
        summary: None,
        confidence: None,
        valid_from: None,
        valid_until: None,
        upsert: false,
    };
    validate::remember_input(&input)?;
    Ok(input)
}
