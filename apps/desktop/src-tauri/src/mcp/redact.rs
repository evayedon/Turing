//! Redaction for MCP stderr and results, built on the language-server rules.

use crate::language::process::redact;

const REDACTED: &str = "[redacted]";

/// Redacts a secret-looking log line, then any known secret value in it.
pub(crate) fn redact_line(line: &str, secrets: &[&str]) -> String {
    redact_text(&redact(line), secrets)
}

/// Replaces exact known secret values; values under 4 bytes are too likely to collide.
pub(crate) fn redact_text(text: &str, secrets: &[&str]) -> String {
    let mut secrets: Vec<&str> = secrets.iter().copied().filter(|s| s.len() >= 4).collect();
    // Longest first, so a value containing another is replaced whole.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.into_iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, REDACTED)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
