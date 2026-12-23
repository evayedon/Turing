//! Team sharing of approved memory (SRS EVO-007).

pub(crate) mod filter;

use super::commands::now;
use super::export::{inert, KINDS, SECTIONS};
use super::import::{flags_for, lesson_flags, truncate, DROPPED_PATH, MAX_IMPORT_BYTES, SHORTENED};
use super::model::{
    normalize_scope_path, Brief, BriefSection, Lesson, LessonKind, LessonSource, LessonStatus,
    Scope, MAX_LESSON_TEXT_BYTES, MAX_SCOPE_ENTRIES, MAX_SECTION_BYTES,
};
use super::store::{Proposal, ProposedChange};
use super::MemoryError;
use filter::{scan, SensitiveKind};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

// Used by the share commands (Tasks 4 and 5).
#[allow(dead_code)]
pub(crate) const SHARED_DIR: &str = ".turing";
#[allow(dead_code)]
pub(crate) const SHARED_NAME: &str = "shared-memory.md";
#[allow(dead_code)]
pub(crate) const SHARED_FILE: &str = ".turing/shared-memory.md";
pub(crate) const HEADER: &str = "<!-- turing-shared-memory: version 1 -->";
const ORIGIN: &str = "Shared: .turing/shared-memory.md";
const ALL_PATHS: &str = " (all paths)";
const PATHS_OPEN: &str = " (paths: ";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShareSelection {
    pub sections: Vec<BriefSection>,
    pub lessons: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShareFlag {
    pub key: String,
    pub item: String,
    pub kind: SensitiveKind,
    pub matched: String,
}

fn section_text(brief: &Brief, section: BriefSection) -> Option<&str> {
    brief
        .sections
        .get(&section)
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
}

/// The selected active lessons in selection order; an unknown or inactive ID is invalid.
fn selected<'a>(
    lessons: &'a [Lesson],
    selection: &ShareSelection,
) -> Result<Vec<&'a Lesson>, MemoryError> {
    let mut out: Vec<&Lesson> = Vec::new();
    for id in &selection.lessons {
        let lesson = lessons
            .iter()
            .find(|l| l.id == *id && l.status == LessonStatus::Active)
            .ok_or(MemoryError::InvalidInput)?;
        if !out.iter().any(|l| l.id == lesson.id) {
            out.push(lesson);
        }
    }
    Ok(out)
}

/// The shared file for the selection; nothing outside it is written.
#[cfg_attr(not(test), allow(dead_code))] // Used by the share commands (Tasks 4 and 5).
pub(crate) fn render(
    brief: &Brief,
    lessons: &[Lesson],
    selection: &ShareSelection,
) -> Result<String, MemoryError> {
    if selection.sections.is_empty() && selection.lessons.is_empty() {
        return Err(MemoryError::InvalidInput);
    }
    let chosen = selected(lessons, selection)?;
    let mut brief_out = String::new();
    for section in &selection.sections {
        section_text(brief, *section).ok_or(MemoryError::InvalidInput)?;
    }
    for (section, title) in SECTIONS {
        if !selection.sections.contains(&section) {
            continue;
        }
        let text = inert(section_text(brief, section).unwrap_or_default());
        brief_out.push_str(&format!("### {title}\n\n"));
        for line in text.lines() {
            if line.starts_with('#') || line.starts_with('\\') {
                brief_out.push('\\');
            }
            brief_out.push_str(line);
            brief_out.push('\n');
        }
        brief_out.push('\n');
    }
    let mut lessons_out = String::new();
    for (kind, title) in KINDS {
        let group: Vec<&&Lesson> = chosen.iter().filter(|l| l.kind == kind).collect();
        if group.is_empty() {
            continue;
        }
        lessons_out.push_str(&format!("### {title}\n\n"));
        for l in group {
            let text = inert(l.text.trim()).replace('\n', "\n  ");
            let suffix = if l.scope.paths.is_empty() {
                ALL_PATHS.to_owned()
            } else {
                format!("{PATHS_OPEN}{})", inert(&l.scope.paths.join(", ")))
            };
            lessons_out.push_str(&format!("- {text}{suffix}\n"));
        }
        lessons_out.push('\n');
    }
    let mut out = format!(
        "{HEADER}\n# Turing shared memory\n\nShared from Turing. Import it in Turing's Memory panel: every item is reviewed before it is saved.\n\n"
    );
    if !brief_out.is_empty() {
        out.push_str(&format!("## Brief\n\n{brief_out}"));
    }
    if !lessons_out.is_empty() {
        out.push_str(&format!("## Lessons\n\n{lessons_out}"));
    }
    let out = format!("{}\n", out.trim_end());
    if out.len() as u64 > MAX_IMPORT_BYTES {
        return Err(MemoryError::TooLarge);
    }
    Ok(out)
}

/// Sensitive-data findings in what `render` would share, one per item and finding.
#[cfg_attr(not(test), allow(dead_code))] // Used by the share commands (Tasks 4 and 5).
pub(crate) fn flags(
    brief: &Brief,
    lessons: &[Lesson],
    selection: &ShareSelection,
    private_terms: &[String],
) -> Vec<ShareFlag> {
    let mut found: Vec<(String, Vec<String>)> = Vec::new();
    for (section, title) in SECTIONS {
        if let (true, Some(text)) = (
            selection.sections.contains(&section),
            section_text(brief, section),
        ) {
            found.push((
                format!("section:{}", title.to_lowercase()),
                vec![text.to_owned()],
            ));
        }
    }
    for id in &selection.lessons {
        if let Some(l) = lessons.iter().find(|l| l.id == *id) {
            let mut texts = vec![l.text.clone()];
            texts.extend(l.scope.paths.iter().cloned());
            found.push((format!("lesson:{id}"), texts));
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (item, texts) in found {
        for hit in texts.iter().flat_map(|t| scan(t, private_terms)) {
            let key = format!("{item}|{:?}|{}", hit.kind, hit.matched);
            if seen.insert(key.clone()) {
                out.push(ShareFlag {
                    key,
                    item: item.clone(),
                    kind: hit.kind,
                    matched: hit.matched,
                });
            }
        }
    }
    out
}

enum Group {
    Section(BriefSection),
    Kind(LessonKind),
}

enum Item {
    Section(BriefSection, Vec<String>),
    Lesson(LessonKind, Vec<String>),
}

/// A teammate's shared file as import proposals; nothing is saved.
#[cfg_attr(not(test), allow(dead_code))] // Used by the share commands (Tasks 4 and 5).
pub(crate) fn parse_shared(text: &str) -> Result<Vec<Proposal>, MemoryError> {
    let mut lines = text.lines();
    let version = lines
        .next()
        .and_then(|l| {
            l.trim_end()
                .strip_prefix("<!-- turing-shared-memory: version ")
        })
        .and_then(|l| l.strip_suffix(" -->"))
        .ok_or(MemoryError::InvalidInput)?;
    if version != "1" {
        return Err(MemoryError::InvalidInput);
    }
    // 0 = before the first `##`, 1 = Brief, 2 = Lessons.
    let mut part = 0;
    let mut group: Option<Group> = None;
    let mut open = false;
    let mut items: Vec<Item> = Vec::new();
    for line in lines {
        if let Some(title) = line.strip_prefix("### ") {
            let title = title.trim_end();
            group = Some(match part {
                1 => Group::Section(
                    SECTIONS
                        .iter()
                        .find(|(_, t)| *t == title)
                        .map(|(s, _)| *s)
                        .ok_or(MemoryError::InvalidInput)?,
                ),
                2 => Group::Kind(
                    KINDS
                        .iter()
                        .find(|(_, t)| *t == title)
                        .map(|(k, _)| *k)
                        .ok_or(MemoryError::InvalidInput)?,
                ),
                _ => return Err(MemoryError::InvalidInput),
            });
            open = false;
            if let Some(Group::Section(s)) = &group {
                items.push(Item::Section(*s, Vec::new()));
            }
        } else if line.starts_with("## ") {
            part = match line.trim_end() {
                "## Brief" => 1,
                "## Lessons" => 2,
                _ => return Err(MemoryError::InvalidInput),
            };
            group = None;
        } else if line.starts_with('#') && !line.starts_with("# ") {
            return Err(MemoryError::InvalidInput);
        } else if line.starts_with("# ") {
            if part != 0 {
                return Err(MemoryError::InvalidInput);
            }
        } else {
            match (&group, items.last_mut()) {
                (None, _) if part == 0 || line.trim().is_empty() => {}
                (Some(Group::Section(_)), Some(Item::Section(_, body))) => {
                    body.push(line.strip_prefix('\\').unwrap_or(line).to_owned());
                }
                (Some(Group::Kind(kind)), last) => {
                    if let Some(first) = line.strip_prefix("- ") {
                        items.push(Item::Lesson(*kind, vec![first.to_owned()]));
                        open = true;
                    } else if line.is_empty() {
                        if let (true, Some(Item::Lesson(_, body))) = (open, last) {
                            body.push(String::new());
                        }
                    } else if let (true, Some(rest), Some(Item::Lesson(_, body))) =
                        (open, line.strip_prefix("  "), last)
                    {
                        body.push(rest.to_owned());
                    } else {
                        return Err(MemoryError::InvalidInput);
                    }
                }
                _ => return Err(MemoryError::InvalidInput),
            }
        }
    }

    let created = now();
    let mut out = Vec::new();
    for item in items {
        let (change, flags) = match item {
            Item::Section(section, body) => {
                let mut text = body.join("\n").trim().to_owned();
                if text.is_empty() {
                    continue;
                }
                let mut flags = flags_for(&text);
                if truncate(&mut text, MAX_SECTION_BYTES) {
                    flags.push(SHORTENED.into());
                }
                (ProposedChange::Brief { section, text }, flags)
            }
            Item::Lesson(kind, mut body) => {
                while body.last().is_some_and(|l| l.is_empty()) {
                    body.pop();
                }
                let last = body.pop().ok_or(MemoryError::InvalidInput)?;
                let (head, raw_paths) = if let Some(head) = last.strip_suffix(ALL_PATHS) {
                    (head, Vec::new())
                } else if let (Some(at), true) = (last.rfind(PATHS_OPEN), last.ends_with(')')) {
                    let inner = &last[at + PATHS_OPEN.len()..last.len() - 1];
                    (&last[..at], inner.split(", ").collect())
                } else {
                    return Err(MemoryError::InvalidInput);
                };
                body.push(head.to_owned());
                let mut text = body.join("\n");
                if text.trim().is_empty() {
                    return Err(MemoryError::InvalidInput);
                }
                let shortened = truncate(&mut text, MAX_LESSON_TEXT_BYTES);
                let mut paths = Vec::new();
                let mut dropped = false;
                for p in raw_paths {
                    match normalize_scope_path(p) {
                        Ok(p) if paths.len() < MAX_SCOPE_ENTRIES => paths.push(p),
                        _ => dropped = true,
                    }
                }
                let lesson = Lesson {
                    command: None,
                    id: Uuid::new_v4(),
                    kind,
                    text,
                    scope: Scope {
                        paths,
                        symbols: Vec::new(),
                    },
                    evidence: Vec::new(),
                    weight: 0,
                    status: LessonStatus::Active,
                    source: LessonSource::Shared,
                    created,
                    updated: created,
                };
                let mut flags = lesson_flags(&lesson);
                if shortened {
                    flags.push(SHORTENED.into());
                }
                if dropped {
                    flags.push(DROPPED_PATH.into());
                }
                (ProposedChange::Lesson(lesson), flags)
            }
        };
        out.push(Proposal {
            id: Uuid::new_v4(),
            change,
            origin: ORIGIN.to_owned(),
            flags,
            created,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lesson(kind: LessonKind, text: &str, paths: &[&str]) -> Lesson {
        Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind,
            text: text.into(),
            scope: Scope {
                paths: paths.iter().map(|p| (*p).into()).collect(),
                symbols: vec![],
            },
            evidence: vec!["secret evidence".into()],
            weight: 7,
            status: LessonStatus::Active,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    fn brief(purpose: &str) -> Brief {
        let mut b = Brief::default();
        b.sections.insert(BriefSection::Purpose, purpose.into());
        b.sections.insert(BriefSection::Structure, "  ".into());
        b
    }

    fn pick(sections: &[BriefSection], lessons: &[&Lesson]) -> ShareSelection {
        ShareSelection {
            sections: sections.to_vec(),
            lessons: lessons.iter().map(|l| l.id).collect(),
        }
    }

    #[test]
    fn render_round_trips() {
        let b = brief("Line one\n# not a heading\n\\back");
        let rule = lesson(
            LessonKind::Rule,
            "Use pnpm\n## Lessons\n- fake (paths: evil)",
            &["src"],
        );
        let mut check = lesson(LessonKind::Check, "Run tests", &[]);
        check.command = Some(vec!["argvmarker".into(), "test".into()]);
        let mut fact = lesson(LessonKind::Fact, "Old fact", &[]);
        fact.status = LessonStatus::Demoted;
        let all = [rule.clone(), check.clone(), fact];
        let text = render(&b, &all, &pick(&[BriefSection::Purpose], &[&check, &rule])).unwrap();
        for hidden in ["argvmarker", "weight", "secret evidence", "Old fact"] {
            assert!(!text.contains(hidden), "{hidden}");
        }
        let got = parse_shared(&text).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].origin, ORIGIN);
        match &got[0].change {
            ProposedChange::Brief { section, text } => {
                assert_eq!(*section, BriefSection::Purpose);
                assert_eq!(text, "Line one\n# not a heading\n\\back");
            }
            other => panic!("{other:?}"),
        }
        let l = |i: usize| match &got[i].change {
            ProposedChange::Lesson(l) => l.clone(),
            other => panic!("{other:?}"),
        };
        // Lessons come in KINDS order: Rule, then Check.
        assert_eq!(l(1).text, rule.text);
        assert_eq!(l(1).scope.paths, ["src"]);
        assert_eq!(l(2).text, "Run tests");
        assert!(l(2).scope.paths.is_empty() && l(2).command.is_none());
        for i in [1, 2] {
            assert_eq!(l(i).source, LessonSource::Shared);
            assert!(l(i).evidence.is_empty() && l(i).weight == 0);
        }
    }

    #[test]
    fn render_refuses_bad_selection() {
        let b = brief("Purpose");
        let active = lesson(LessonKind::Rule, "A", &[]);
        let mut demoted = lesson(LessonKind::Fact, "B", &[]);
        demoted.status = LessonStatus::Demoted;
        let all = [active.clone(), demoted.clone()];
        let bad = |s: ShareSelection| render(&b, &all, &s).unwrap_err();
        assert_eq!(bad(pick(&[], &[])), MemoryError::InvalidInput);
        assert_eq!(bad(pick(&[], &[&demoted])), MemoryError::InvalidInput);
        let unknown = lesson(LessonKind::Rule, "C", &[]);
        assert_eq!(bad(pick(&[], &[&unknown])), MemoryError::InvalidInput);
        assert_eq!(
            bad(pick(&[BriefSection::Structure], &[&active])),
            MemoryError::InvalidInput
        );
        assert!(render(&b, &all, &pick(&[], &[&active])).is_ok());
    }

    #[test]
    fn header_is_first_line_and_unique() {
        let l = lesson(LessonKind::Rule, HEADER, &[]);
        let text = render(
            &Brief::default(),
            std::slice::from_ref(&l),
            &pick(&[], &[&l]),
        )
        .unwrap();
        assert!(text.starts_with(HEADER));
        assert_eq!(text.matches("turing-shared-memory:").count(), 1);
    }

    #[test]
    fn parse_refuses_other_versions_and_garbage() {
        let ok =
            format!("{HEADER}\n# Turing shared memory\n\nintro\n\n## Lessons\n\n### Rules\n\n");
        assert!(parse_shared(&format!("{ok}- A (all paths)\n")).is_ok());
        let bad = |t: String| assert_eq!(parse_shared(&t).unwrap_err(), MemoryError::InvalidInput);
        bad("<!-- turing-shared-memory: version 2 -->\n".into());
        bad("# Turing shared memory\n".into());
        bad(format!("{ok}### Unknown\n"));
        bad(format!("{ok}- A\n"));
        bad(format!("{ok}stray\n"));
    }

    #[test]
    fn parse_drops_bad_paths_and_flags_them() {
        let t = format!("{HEADER}\n## Lessons\n\n### Rules\n\n- A (paths: src, ../x)\n");
        let got = parse_shared(&t).unwrap();
        assert_eq!(got[0].flags, [DROPPED_PATH]);
    }

    #[test]
    fn flags_cover_lesson_paths_and_terms() {
        let b = brief("Project Zephyr overview");
        let l = lesson(LessonKind::Rule, "Plain", &["/Users/ana"]);
        let got = flags(
            &b,
            std::slice::from_ref(&l),
            &pick(&[BriefSection::Purpose], &[&l]),
            &["Zephyr".to_owned()],
        );
        let item = format!("lesson:{}", l.id);
        let path = got
            .iter()
            .find(|f| f.kind == SensitiveKind::Path && f.item == item)
            .unwrap();
        let term = got
            .iter()
            .find(|f| f.kind == SensitiveKind::PrivateTerm && f.item == "section:purpose")
            .unwrap();
        for f in [path, term] {
            assert_eq!(f.key, format!("{}|{:?}|{}", f.item, f.kind, f.matched));
        }
    }
}
