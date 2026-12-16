//! Memory data types and their validation. Pure; no I/O.

use super::MemoryError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_LESSON_TEXT_BYTES: usize = 1024;
pub const MAX_SECTION_BYTES: usize = 4096;
pub const MAX_SCOPE_ENTRIES: usize = 16;
pub const MAX_SCOPE_PATH_BYTES: usize = 256;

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
    Import { file: String },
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

pub fn validate_brief(brief: &Brief) -> Result<(), MemoryError> {
    brief
        .sections
        .values()
        .try_for_each(|text| checked(text, MAX_SECTION_BYTES, true))
}

pub fn validate_lesson(lesson: &Lesson) -> Result<(), MemoryError> {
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
