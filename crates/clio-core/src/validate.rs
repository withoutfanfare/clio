use crate::error::{ClioError, Result};
use crate::models::RememberInput;

/// Maximum content size (1 MiB).
const MAX_CONTENT_BYTES: usize = 1_048_576;

/// Maximum number of tags per memory.
const MAX_TAGS: usize = 50;

/// Maximum serialised metadata size (64 KiB).
const MAX_METADATA_BYTES: usize = 65_536;

/// Exact wording with complete words and quantities. A smaller limit must
/// not match part of a decimal, a thousands group or a longer number.
pub(crate) fn contains_phrase(text: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let digit = |c: char| c.is_ascii_digit();
    let spaces = [' ', '\u{a0}', '\u{202f}'];
    let group = |s: &str| s.bytes().take(4).take_while(u8::is_ascii_digit).count() == 3;
    text.match_indices(phrase).any(|(i, _)| {
        let before = &text[..i];
        let after = &text[i + phrase.len()..];
        !before.ends_with(char::is_alphanumeric)
            && !after.starts_with(char::is_alphanumeric)
            && !(phrase.ends_with(digit)
                && (after
                    .strip_prefix(['.', ','])
                    .is_some_and(|s| s.starts_with(digit))
                    || after.strip_prefix(spaces).is_some_and(group)))
            && !(phrase.starts_with(digit)
                && (before.ends_with(['-', '−', '+'])
                    || (group(&text[i..])
                        && before
                            .strip_suffix(spaces)
                            .is_some_and(|s| s.ends_with(digit)))
                    // ".5" is a decimal even without its leading zero.
                    || before.ends_with('.')
                    || before.strip_suffix(',').is_some_and(|s| s.ends_with(digit))))
    })
}

/// Validate a remember input before persisting.
pub fn remember_input(input: &RememberInput) -> Result<()> {
    if input.content.is_empty() {
        return Err(ClioError::Validation("content is required.".into()));
    }

    if input.content.len() > MAX_CONTENT_BYTES {
        return Err(ClioError::Validation(
            "content must not exceed 1 MiB.".into(),
        ));
    }

    if input.namespace.is_empty() {
        return Err(ClioError::Validation("namespace must not be empty.".into()));
    }

    if input.namespace.chars().count() > 120 {
        return Err(ClioError::Validation(
            "namespace must be at most 120 characters.".into(),
        ));
    }

    if input.kind.is_empty() {
        return Err(ClioError::Validation("kind must not be empty.".into()));
    }

    if input.kind.chars().count() > 50 {
        return Err(ClioError::Validation(
            "kind must be at most 50 characters.".into(),
        ));
    }

    if let Some(ref title) = input.title {
        if title.chars().count() > 240 {
            return Err(ClioError::Validation(
                "title must be at most 240 characters.".into(),
            ));
        }
    }

    if let Some(ref summary) = input.summary {
        if summary.chars().count() > 1000 {
            return Err(ClioError::Validation(
                "summary must be at most 1000 characters.".into(),
            ));
        }
    }

    if !(1..=5).contains(&input.importance) {
        return Err(ClioError::Validation(
            "importance must be between 1 and 5.".into(),
        ));
    }

    if let Some(confidence) = input.confidence {
        if !(0.0..=1.0).contains(&confidence) {
            return Err(ClioError::Validation(
                "confidence must be between 0.0 and 1.0.".into(),
            ));
        }
    }

    if !input.metadata.is_object() {
        return Err(ClioError::Validation(
            "metadata must be a JSON object.".into(),
        ));
    }

    // Reject oversized metadata.
    if let Ok(serialised) = serde_json::to_string(&input.metadata) {
        if serialised.len() > MAX_METADATA_BYTES {
            return Err(ClioError::Validation(
                "metadata must not exceed 64 KiB when serialised.".into(),
            ));
        }
    }

    if input.tags.len() > MAX_TAGS {
        return Err(ClioError::Validation(format!(
            "at most {MAX_TAGS} tags are allowed."
        )));
    }

    for tag in &input.tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 60 {
            return Err(ClioError::Validation(
                "each tag must be between 1 and 60 characters.".into(),
            ));
        }
    }

    for (field, value) in [
        ("valid_from", &input.valid_from),
        ("valid_until", &input.valid_until),
    ] {
        if let Some(value) = value {
            let date_format = time::format_description::parse("[year]-[month]-[day]").unwrap();
            let datetime_format =
                time::format_description::parse("[year]-[month]-[day]T[hour]:[minute]:[second]")
                    .unwrap();
            let fractional_format = time::format_description::parse(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond]",
            )
            .unwrap();
            let date = time::Date::parse(value, &date_format).is_ok();
            let datetime =
                time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                    .is_ok_and(|date| {
                        value.as_bytes().get(10) == Some(&b'T')
                            && value.get(17..19) != Some("60")
                            && date.offset().whole_seconds().abs() <= 14 * 3600
                    })
                    || time::PrimitiveDateTime::parse(value, &datetime_format).is_ok()
                    || time::PrimitiveDateTime::parse(value, &fractional_format).is_ok();
            if !date && !datetime {
                return Err(ClioError::Validation(format!(
                    "{field} must be an ISO-8601 date or date-time supported by SQLite, for example 2026-11-15 or 2026-11-15T12:00:00Z."
                )));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_quantity_does_not_match_the_fraction_of_a_decimal() {
        assert!(!super::contains_phrase("Timeout: .5 seconds", "5 seconds"));
        assert!(!super::contains_phrase("Timeout: 0.5 seconds", "5 seconds"));
        assert!(super::contains_phrase("Timeout: 5 seconds.", "5 seconds"));
    }
}
