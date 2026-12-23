//! Memory data types and their validation. Pure; no I/O.

use super::MemoryError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_LESSON_TEXT_BYTES: usize = 1024;
pub const MAX_SECTION_BYTES: usize = 4096;
pub const MAX_SCOPE_ENTRIES: usize = 16;
pub const MAX_SCOPE_PATH_BYTES: usize = 256;
pub const MAX_EVIDENCE: usize = 16;
pub const MAX_EVIDENCE_BYTES: usize = 1024;
pub const MAX_LESSON_JSON_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BriefSection {
    Purpose,
    Structure,
    Decisions,
    Invariants,
    Conventions,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Brief {
    pub sections: BTreeMap<BriefSection, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LessonKind {
    Rule,
    Fact,
    Correction,
    Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LessonStatus {
    Active,
    Demoted,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum LessonSource {
    Hand,
    Proposal,
    /// Accepted from a teammate's shared memory file.
    Shared,
    Import {
        file: String,
    },
}

/// Paths are workspace-relative globs or folders using `/`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scope {
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Lesson {
    pub id: Uuid,
    pub kind: LessonKind,
    /// A suggestion only. Every task validates and approves its own argv list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    pub text: String,
    pub scope: Scope,
    pub evidence: Vec<String>,
    pub weight: i32,
    pub status: LessonStatus,
    pub source: LessonSource,
    pub created: u64,
    pub updated: u64,
}

/// Valid UTF-8 is guaranteed by `str`; refuse NUL and control characters
/// other than newline and tab.
fn clean_text(s: &str) -> bool {
    s.chars().all(|c| !c.is_control() || c == '\n' || c == '\t')
}

fn checked(s: &str, max: usize, allow_empty: bool) -> Result<(), MemoryError> {
    if s.len() > max {
        return Err(MemoryError::TooLarge);
    }
    if (!allow_empty && s.trim().is_empty()) || !clean_text(s) {
        return Err(MemoryError::InvalidInput);
    }
    Ok(())
}

/// True when any whitespace-separated token looks like a key, token or password.
/// True for a long token-like value, or a `name=value` / `name: value` assignment whose
/// name names a secret and whose value is not a placeholder. Prose words such as
/// "design" or "authorization" pass.
pub(crate) fn has_credential(text: &str) -> bool {
    !credential_tokens(text).is_empty()
}

/// The text that makes `has_credential` true: each secret-like token, or the
/// `name=value` / `name: value` assignment (two tokens joined by a space).
pub(crate) fn credential_tokens(text: &str) -> Vec<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            if secret_value(token) {
                Some((*token).to_string())
            } else {
                assignment(token, tokens.get(i + 1).copied())
            }
        })
        .collect()
}

/// Memory's stricter form of the MCP secret-value rule: the token must also hold an
/// unbroken run of 16 or more ASCII letters and digits, so dated or kebab-case names
/// such as `2026-12-11-v0.5-part1-memory-foundation` are not secrets.
fn secret_value(token: &str) -> bool {
    crate::mcp::import::looks_like_secret_value(token)
        && token
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|run| run.len() >= 16)
}

const SECRET_NAMES: [&str; 7] = [
    "token", "secret", "password", "passwd", "apikey", "auth", "bearer",
];

/// `name=value` or `name:value` in one token, or `name:` followed by the value.
/// Returns the matched text.
fn assignment(token: &str, next: Option<&str>) -> Option<String> {
    let at = token.find(['=', ':'])?;
    let (name, value) = (&token[..at], &token[at + 1..]);
    let split = value.is_empty();
    let value = if split { next.unwrap_or("") } else { value };
    // `api_key` and `API-Key` both become `apikey`.
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let hit =
        !name.is_empty() && SECRET_NAMES.iter().any(|w| name.contains(w)) && real_value(value);
    hit.then(|| {
        if split {
            format!("{token} {value}")
        } else {
            token.to_string()
        }
    })
}

fn real_value(value: &str) -> bool {
    let value = value.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';'));
    let lower = value.to_ascii_lowercase();
    !value.is_empty()
        && !value.starts_with('<')
        && !value.chars().all(|c| c == '*')
        && !lower.starts_with("your")
}

fn no_credential(text: &str) -> Result<(), MemoryError> {
    if has_credential(text) {
        return Err(MemoryError::Credential);
    }
    Ok(())
}

/// What approved memory may hold: a valid shape and no credential.
pub fn validate_brief(brief: &Brief) -> Result<(), MemoryError> {
    validate_brief_shape(brief)?;
    brief.sections.values().try_for_each(|t| no_credential(t))
}

/// Shape and size only: proposals may still carry a flagged credential for review.
pub fn validate_brief_shape(brief: &Brief) -> Result<(), MemoryError> {
    brief
        .sections
        .values()
        .try_for_each(|text| checked(text, MAX_SECTION_BYTES, true))
}

pub fn validate_lesson(lesson: &Lesson) -> Result<(), MemoryError> {
    validate_lesson_shape(lesson)?;
    if lesson_has_credential(lesson) {
        return Err(MemoryError::Credential);
    }
    Ok(())
}

/// A canonical hyphenated UUID (8-4-4-4-12), the form task and turn record IDs take.
/// The store accepts one as evidence only when it cites a record or was already there.
pub(crate) fn is_citation(evidence: &str) -> bool {
    evidence.len() == 36 && Uuid::try_parse(evidence).is_ok()
}

/// The one scan for approval and proposal warnings alike: text, evidence other than
/// citations, the check command with its argv kept in order (so `token:` and its value
/// stay adjacent), and every scope path, path component and symbol.
pub(crate) fn lesson_has_credential(lesson: &Lesson) -> bool {
    let Scope { paths, symbols } = &lesson.scope;
    has_credential(&lesson.text)
        || lesson
            .evidence
            .iter()
            .any(|e| !is_citation(e) && has_credential(e))
        || lesson
            .command
            .as_ref()
            .is_some_and(|argv| has_credential(&argv.join(" ")))
        || symbols.iter().any(|s| has_credential(s))
        || paths
            .iter()
            .any(|p| has_credential(p) || p.split('/').any(has_credential))
}

pub fn validate_lesson_shape(lesson: &Lesson) -> Result<(), MemoryError> {
    if let Some(argv) = &lesson.command {
        if lesson.kind != LessonKind::Check
            || !crate::agent::tools::valid_argv(argv)
            || argv
                .iter()
                .any(|arg| arg.is_empty() || arg.chars().any(char::is_control))
            || argv.iter().map(String::len).sum::<usize>() > 1024
            || argv
                .iter()
                .any(|arg| crate::workspace::ask::excluded_content(arg))
            || crate::agent::policy::ordinary_verification(argv).is_err()
        {
            return Err(MemoryError::InvalidInput);
        }
    }
    checked(&lesson.text, MAX_LESSON_TEXT_BYTES, false)?;
    if lesson.evidence.len() > MAX_EVIDENCE {
        return Err(MemoryError::TooMany);
    }
    for evidence in &lesson.evidence {
        if evidence.len() > MAX_EVIDENCE_BYTES {
            return Err(MemoryError::TooLarge);
        }
        if evidence.chars().any(char::is_control) {
            return Err(MemoryError::InvalidInput);
        }
    }
    let Scope { paths, symbols } = &lesson.scope;
    if paths.len() + symbols.len() > MAX_SCOPE_ENTRIES {
        return Err(MemoryError::TooMany);
    }
    for path in paths {
        if normalize_scope_path(path)? != *path {
            return Err(MemoryError::InvalidInput);
        }
    }
    for symbol in symbols {
        single_line(symbol)?;
    }
    if let LessonSource::Import { file } = &lesson.source {
        single_line(file)?;
    }
    let bytes = serde_json::to_vec(lesson).map_err(|_| MemoryError::InvalidInput)?;
    if bytes.len() > MAX_LESSON_JSON_BYTES {
        return Err(MemoryError::TooLarge);
    }
    Ok(())
}

/// Non-empty, within the path cap, and free of every control character.
fn single_line(s: &str) -> Result<(), MemoryError> {
    checked(s, MAX_SCOPE_PATH_BYTES, false)?;
    if s.chars().any(char::is_control) {
        return Err(MemoryError::InvalidInput);
    }
    Ok(())
}

/// Normalizes a workspace-relative scope path to `/` separators.
pub fn normalize_scope_path(path: &str) -> Result<String, MemoryError> {
    if path.len() > MAX_SCOPE_PATH_BYTES {
        return Err(MemoryError::TooLarge);
    }
    single_line(path)?;
    let path = path.replace('\\', "/");
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(MemoryError::InvalidInput),
            p => parts.push(p),
        }
    }
    // Absolute (`/x`) or drive-prefixed (`C:`) paths are judged after
    // cleanup, so `./C:/x` and `.//etc` cannot slip through.
    let first_is_drive = parts.first().is_some_and(|p| {
        p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic()
    });
    if path.trim_start_matches("./").starts_with('/') || first_is_drive {
        return Err(MemoryError::InvalidInput);
    }
    if parts.is_empty() {
        return Err(MemoryError::InvalidInput);
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use MemoryError::*;

    fn lesson() -> Lesson {
        Lesson {
            command: None,
            id: Uuid::nil(),
            kind: LessonKind::Rule,
            text: "Use the typed service layer.".into(),
            scope: Scope {
                paths: vec!["src/agent".into()],
                symbols: vec![],
            },
            evidence: vec![],
            weight: 0,
            status: LessonStatus::Active,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    #[test]
    fn scope_paths_are_normalized_and_confined() {
        assert_eq!(normalize_scope_path("src/agent/"), Ok("src/agent".into()));
        assert_eq!(normalize_scope_path("./src//x.rs"), Ok("src/x.rs".into()));
        assert_eq!(normalize_scope_path("src\\x.rs"), Ok("src/x.rs".into()));
        for bad in ["../x", "/etc", "C:/x", "src/../../x", "", "a\0b"] {
            assert_eq!(normalize_scope_path(bad), Err(InvalidInput), "{bad:?}");
        }
        assert_eq!(normalize_scope_path(&"a".repeat(257)), Err(TooLarge));
        for bad in [
            "./C:/x",
            ".//etc",
            "./../x",
            "src/a\rb",
            "src/\u{1b}x",
            "a\nb",
            "a\tb",
        ] {
            assert_eq!(normalize_scope_path(bad), Err(InvalidInput), "{bad:?}");
        }
        for ok in [
            "src/agent/",
            "./src//x.rs",
            "src\\x.rs",
            "a/./b",
            "x/y:z",
            "a",
        ] {
            let n = normalize_scope_path(ok).unwrap();
            assert_eq!(normalize_scope_path(&n), Ok(n.clone()), "{ok:?}");
        }
    }

    #[test]
    fn lessons_and_briefs_enforce_caps() {
        assert_eq!(validate_lesson(&lesson()), Ok(()));
        let mut l = lesson();
        l.text = "a".repeat(1025);
        assert_eq!(validate_lesson(&l), Err(TooLarge));
        l.text = String::new();
        assert_eq!(validate_lesson(&l), Err(InvalidInput));
        l.text = "bell\u{7}".into();
        assert_eq!(validate_lesson(&l), Err(InvalidInput));
        let mut l = lesson();
        l.scope.paths = vec!["a".into(); 17];
        assert_eq!(validate_lesson(&l), Err(TooMany));
        l.scope.paths = vec!["../x".into()];
        assert_eq!(validate_lesson(&l), Err(InvalidInput));

        let mut brief = Brief::default();
        brief
            .sections
            .insert(BriefSection::Purpose, "ok\n\tfine".into());
        assert_eq!(validate_brief(&brief), Ok(()));
        brief
            .sections
            .insert(BriefSection::Structure, "a".repeat(4097));
        assert_eq!(validate_brief(&brief), Err(TooLarge));
    }

    #[test]
    fn scope_cap_is_combined_and_text_is_single_line() {
        let mut l = lesson();
        l.scope.paths = vec!["a".into(); 8];
        l.scope.symbols = vec!["s".into(); 8];
        assert_eq!(validate_lesson(&l), Ok(()));
        l.scope.paths = vec!["a".into(); 9];
        assert_eq!(validate_lesson(&l), Err(TooMany));
        for bad in ["src/a\rb", "src/\u{1b}x"] {
            let mut l = lesson();
            l.scope.paths = vec![bad.into()];
            assert_eq!(validate_lesson(&l), Err(InvalidInput), "{bad:?}");
            let mut l = lesson();
            l.scope.symbols = vec![bad.into()];
            assert_eq!(validate_lesson(&l), Err(InvalidInput), "{bad:?}");
        }
    }

    #[test]
    fn scope_and_commands_are_scanned_like_text() {
        let base = Lesson {
            id: Uuid::nil(),
            kind: LessonKind::Rule,
            command: None,
            text: "Keep it short".into(),
            scope: Scope::default(),
            evidence: vec![],
            weight: 0,
            status: LessonStatus::Active,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        };
        let token = "FAKE-TOKEN-0123456789abcdef";
        let mut l = base.clone();
        l.scope.paths = vec![format!("src/{token}/x")];
        assert_eq!(validate_lesson_shape(&l), Ok(()));
        assert_eq!(validate_lesson(&l), Err(MemoryError::Credential));
        let mut l = base.clone();
        l.scope.symbols = vec![token.into()];
        assert_eq!(validate_lesson(&l), Err(MemoryError::Credential));
        let mut l = base.clone();
        l.evidence = vec!["0123456789abcdef0123456789abcdef".into()];
        assert_eq!(validate_lesson(&l), Err(MemoryError::Credential));
        l.evidence = vec![Uuid::new_v4().simple().to_string()];
        assert_eq!(validate_lesson(&l), Err(MemoryError::Credential));
        l.evidence = vec![Uuid::new_v4().to_string()];
        assert_eq!(validate_lesson(&l), Ok(()));
        let mut l = base;
        l.command = Some(vec![
            "cargo".into(),
            "test".into(),
            "token:".into(),
            "shortvalue".into(),
        ]);
        assert!(lesson_has_credential(&l));
    }

    #[test]
    fn only_secret_values_and_assignments_count_as_credentials() {
        for prose in [
            "Follow the design system.",
            "Keyboard shortcuts live in the registry.",
            "Rust owns workspace authorization.",
            "Keys live in the OS credential store",
            "token: <your token>",
            "password=*** in examples",
            "api_key: your-key-here",
            "See https://example.com/docs for the session flow.",
        ] {
            assert!(!has_credential(prose), "{prose:?}");
        }
        for secret in [
            "Use FAKE-TOKEN-0123456789abcdef here",
            "api_key: abc123",
            "password=hunter2",
            "API-KEY=abc",
            "Authorization: Bearer abc",
        ] {
            assert!(has_credential(secret), "{secret:?}");
        }
        for text in [
            "Use FAKE-TOKEN-0123456789abcdef here",
            "api_key: abc123 and password=hunter2",
            "Authorization: Bearer abc",
            "token: <your token>",
            "plain prose",
        ] {
            assert_eq!(
                has_credential(text),
                !credential_tokens(text).is_empty(),
                "{text:?}"
            );
        }
        assert_eq!(
            credential_tokens("set token: abc123 now"),
            ["token: abc123"]
        );
        let mut l = lesson();
        for prose in [
            "Follow the design system.",
            "Keyboard shortcuts live in the registry.",
            "Rust owns workspace authorization.",
            "Keys live in the OS credential store",
        ] {
            l.text = prose.into();
            assert_eq!(validate_lesson(&l), Ok(()), "{prose:?}");
        }
    }

    #[test]
    fn dated_names_pass_but_real_secret_values_do_not() {
        let dated = "2026-12-11-v0.5-part1-memory-foundation";
        let mut l = lesson();
        for path in [dated, "src/2026-12-11-release-notes/x.md"] {
            assert!(!has_credential(path), "{path:?}");
            l.text = format!("Notes live in {path}");
            assert_eq!(validate_lesson(&l), Ok(()), "{path:?}");
            l.scope.paths = vec![path.into()];
            assert_eq!(validate_lesson(&l), Ok(()), "{path:?}");
        }
        let github = format!("ghp_{}", "aB3".repeat(12));
        for secret in [
            "FAKE-TOKEN-0123456789abcdef",
            "api_key: abc123",
            "password=hunter2",
            github.as_str(),
        ] {
            assert!(has_credential(secret), "{secret:?}");
            l.text = format!("Use {secret}");
            l.scope.paths.clear();
            assert_eq!(validate_lesson(&l), Err(Credential), "{secret:?}");
        }
        // MCP import keeps its own, wider rule.
        assert!(crate::mcp::import::looks_like_secret_value(dated));
    }

    #[test]
    fn credentials_are_refused_but_proposals_may_carry_them() {
        let mut l = lesson();
        l.text = "Use FAKE-TOKEN-0123456789abcdef for the API.".into();
        assert_eq!(validate_lesson(&l), Err(Credential));
        assert_eq!(validate_lesson_shape(&l), Ok(()));
        let mut l = lesson();
        l.evidence = vec!["sk-live-0123456789abcdefABCD".into()];
        assert_eq!(validate_lesson(&l), Err(Credential));
        let mut brief = Brief::default();
        brief
            .sections
            .insert(BriefSection::Purpose, "password=hunter2".into());
        assert_eq!(validate_brief(&brief), Err(Credential));
        assert_eq!(validate_brief_shape(&brief), Ok(()));
    }

    #[test]
    fn evidence_is_bounded() {
        let mut l = lesson();
        l.evidence = vec!["seen in review".into(); 16];
        assert_eq!(validate_lesson(&l), Ok(()));
        l.evidence.push("one more".into());
        assert_eq!(validate_lesson(&l), Err(TooMany));
        l.evidence = vec!["a".repeat(1025)];
        assert_eq!(validate_lesson(&l), Err(TooLarge));
        l.evidence = vec!["line\nbreak".into()];
        assert_eq!(validate_lesson(&l), Err(InvalidInput));
        // Sixteen full entries of escaped characters pass the entry caps but not the record cap.
        l.evidence = vec!["\"".repeat(1024); 16];
        assert_eq!(validate_lesson(&l), Err(TooLarge));
    }

    #[test]
    fn unknown_fields_are_refused() {
        let mut v = serde_json::to_value(lesson()).unwrap();
        assert!(serde_json::from_value::<Lesson>(v.clone()).is_ok());
        v["extra"] = 1.into();
        assert!(serde_json::from_value::<Lesson>(v).is_err());
        let import = serde_json::to_value(LessonSource::Import { file: "a".into() }).unwrap();
        assert_eq!(import, serde_json::json!({ "import": { "file": "a" } }));
        let extra = serde_json::json!({ "import": { "file": "a", "x": 1 } });
        assert!(serde_json::from_value::<LessonSource>(extra).is_err());
    }
}
