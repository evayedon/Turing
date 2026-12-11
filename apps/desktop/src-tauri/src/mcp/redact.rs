//! Redaction for MCP stderr and results, built on the language-server rules.

#[cfg(test)]
use crate::language::process::redact;

const REDACTED: &str = "[redacted]";

/// The shortest secret Turing accepts or loads: shorter values are too likely to collide with
/// ordinary text to redact, so they must never reach a server.
pub(crate) const MIN_SECRET_LEN: usize = 4;

/// Redacts a secret-looking log line, then any known secret value in it.
#[cfg(test)]
pub(crate) fn redact_line(line: &str, secrets: &[&str]) -> String {
    redact_text(&redact(line), secrets)
}

/// Replaces exact known secret values (all at least `MIN_SECRET_LEN` bytes long).
pub(crate) fn redact_text(text: &str, secrets: &[&str]) -> String {
    let mut secrets: Vec<&str> = secrets
        .iter()
        .copied()
        .filter(|s| s.len() >= MIN_SECRET_LEN)
        .collect();
    // Longest first, so a value containing another is replaced whole.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.into_iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, REDACTED)
    })
}

/// Detects known values in decoded metadata, including property names.
pub(crate) fn contains_secret(value: &serde_json::Value, secrets: &[String]) -> bool {
    use serde_json::Value;

    let matches = |text: &str| {
        secrets
            .iter()
            .any(|secret| secret.len() >= MIN_SECRET_LEN && text.contains(secret))
    };
    match value {
        Value::String(text) => matches(text),
        Value::Array(items) => items.iter().any(|item| contains_secret(item, secrets)),
        Value::Object(entries) => entries
            .iter()
            .any(|(key, item)| matches(key) || contains_secret(item, secrets)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secrets_in_metadata_keys_and_nested_values() {
        let secrets = vec!["secret-value".to_owned()];
        assert!(contains_secret(
            &serde_json::json!({"schema":{"secret-value": true}}),
            &secrets
        ));
        assert!(contains_secret(
            &serde_json::json!({"schema":[{"text":"prefix secret-value"}]}),
            &secrets
        ));
        assert!(!contains_secret(
            &serde_json::json!({"schema":"ordinary"}),
            &secrets
        ));
    }

    #[test]
    fn redacts_known_values_and_secret_looking_lines() {
        assert_eq!(
            redact_text("tok=abcd1234!", &["abcd1234"]),
            "tok=[redacted]!"
        );
        assert_eq!(redact_line("Authorization: Bearer x", &[]), "[redacted]");
        assert_eq!(redact_text("abc", &["abc"]), "abc"); // values under 4 bytes are not matched
        assert_eq!(
            redact_line("got abcd1234\u{7}", &["abcd1234"]),
            "got [redacted]"
        );
    }
}
