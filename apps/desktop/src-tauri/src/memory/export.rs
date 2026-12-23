//! Approved memory written as a marked block in the workspace's AGENTS.md.

use super::model::{Brief, BriefSection, Lesson, LessonKind, LessonStatus};
use super::MemoryError;
use crate::workspace::{read_text, write_text, WorkspaceError, MAX_TEXT_BYTES};
use cap_std::fs::Dir;

const START: &str = "<!-- turing-memory:start -->";
const END: &str = "<!-- turing-memory:end -->";
pub(super) const TARGET: &str = "AGENTS.md";

pub(super) const SECTIONS: [(BriefSection, &str); 5] = [
    (BriefSection::Purpose, "Purpose"),
    (BriefSection::Structure, "Structure"),
    (BriefSection::Decisions, "Decisions"),
    (BriefSection::Invariants, "Invariants"),
    (BriefSection::Conventions, "Conventions"),
];
pub(super) const KINDS: [(LessonKind, &str); 4] = [
    (LessonKind::Rule, "Rules"),
    (LessonKind::Fact, "Facts"),
    (LessonKind::Correction, "Corrections"),
    (LessonKind::Check, "Checks"),
];

/// Text from memory must not be able to open or close the block.
pub(super) fn inert(text: &str) -> String {
    text.replace("turing-memory:", "turing-memory :")
        .replace("turing-shared-memory:", "turing-shared-memory :")
}

/// Active brief sections and lessons as Markdown between the markers, no trailing newline.
pub(super) fn block(brief: &Brief, lessons: &[Lesson]) -> String {
    let mut out = format!("{START}\n## Turing project memory\n");
    for (section, title) in SECTIONS {
        if let Some(text) = brief
            .sections
            .get(&section)
            .filter(|t| !t.trim().is_empty())
        {
            out.push_str(&format!("\n### {title}\n\n{}\n", inert(text.trim())));
        }
    }
    for (kind, title) in KINDS {
        let mut group = lessons
            .iter()
            .filter(|l| l.kind == kind && l.status == LessonStatus::Active)
            .peekable();
        if group.peek().is_none() {
            continue;
        }
        out.push_str(&format!("\n### {title}\n\n"));
        for l in group {
            out.push_str(&format!("- {}", inert(l.text.trim()).replace('\n', "\n  ")));
            if !l.scope.paths.is_empty() {
                out.push_str(&format!(" (paths: {})", inert(&l.scope.paths.join(", "))));
            }
            out.push('\n');
        }
    }
    out.push_str(END);
    out
}

/// Replaces the marked block, or appends it; everything outside is kept byte for byte.
fn merge(existing: &str, block: &str) -> Result<String, MemoryError> {
    let (starts, ends) = (
        existing.matches(START).count(),
        existing.matches(END).count(),
    );
    match (starts, ends) {
        (1, 1) => {
            let start = existing.find(START).unwrap_or_default();
            let end = existing.find(END).unwrap_or_default();
            if end < start {
                return Err(MemoryError::InvalidInput);
            }
            let end = end + END.len();
            Ok(format!("{}{block}{}", &existing[..start], &existing[end..]))
        }
        (0, 0) if existing.is_empty() => Ok(format!("{block}\n")),
        (0, 0) => {
            let gap = if existing.ends_with('\n') {
                "\n"
            } else {
                "\n\n"
            };
            Ok(format!("{existing}{gap}{block}\n"))
        }
        _ => Err(MemoryError::InvalidInput),
    }
}

pub(super) fn denied(error: WorkspaceError) -> MemoryError {
    match error {
        WorkspaceError::NotFound => MemoryError::NotFound,
        WorkspaceError::OutsideWorkspace
        | WorkspaceError::NotFile
        | WorkspaceError::InvalidEncoding => MemoryError::InvalidInput,
        WorkspaceError::FileTooLarge => MemoryError::TooLarge,
        WorkspaceError::FileConflict | WorkspaceError::SaveRace => MemoryError::Conflict,
        _ => MemoryError::Io,
    }
}

/// AGENTS.md with `block` merged in, and the version it was read at (`None` = absent).
/// A symlinked AGENTS.md is refused before anything is asked or written.
pub(super) fn prepare(
    workspace: &Dir,
    block: &str,
) -> Result<(String, Option<String>), MemoryError> {
    let current = match read_text(workspace, TARGET, MAX_TEXT_BYTES) {
        Ok((text, version)) => Some((text, version)),
        Err(WorkspaceError::NotFound) => None,
        Err(error) => return Err(denied(error)),
    };
    let merged = merge(current.as_ref().map_or("", |(t, _)| t), block)?;
    Ok((merged, current.map(|(_, v)| v)))
}

/// Writes what `prepare` made through the checked workspace writer; a file changed since
/// is a `Conflict`.
pub(super) fn commit(
    workspace: &Dir,
    merged: &str,
    version: Option<&str>,
) -> Result<(), MemoryError> {
    write_text(workspace, TARGET, version, merged).map_err(denied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::model::{LessonSource, Scope};
    use cap_std::ambient_authority;
    use uuid::Uuid;

    fn write(
        workspace: &Dir,
        block: &str,
        confirm: impl FnOnce() -> bool,
    ) -> Result<(), MemoryError> {
        let (merged, version) = prepare(workspace, block)?;
        if !confirm() {
            return Err(MemoryError::ApprovalDeclined);
        }
        commit(workspace, &merged, version.as_deref())
    }

    fn lesson(kind: LessonKind, text: &str, status: LessonStatus) -> Lesson {
        Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind,
            text: text.into(),
            scope: Scope {
                paths: vec!["src".into()],
                symbols: Vec::new(),
            },
            evidence: vec!["secret evidence".into()],
            weight: 7,
            status,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    fn sample() -> String {
        let mut brief = Brief::default();
        brief
            .sections
            .insert(BriefSection::Purpose, "An IDE".into());
        block(
            &brief,
            &[
                lesson(
                    LessonKind::Rule,
                    "Use pnpm <!-- turing-memory:end -->",
                    LessonStatus::Active,
                ),
                lesson(LessonKind::Fact, "Old", LessonStatus::Demoted),
            ],
        )
    }

    #[test]
    fn export_text_is_plain_grouped_and_leaks_nothing_internal() {
        let text = sample();
        assert!(text.starts_with(START) && text.ends_with(END));
        assert!(text.contains("### Purpose\n\nAn IDE"));
        assert!(text.contains("### Rules\n\n- Use pnpm"));
        assert!(text.contains("(paths: src)"));
        for hidden in ["secret evidence", "Old", "weight"] {
            assert!(!text.contains(hidden));
        }
        // Memory text cannot close the block early.
        assert_eq!(text.matches(END).count(), 1);
    }

    #[test]
    fn export_replaces_only_its_block_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = Dir::open_ambient_dir(dir.path(), ambient_authority()).unwrap();
        let path = dir.path().join(TARGET);
        // Created when missing.
        write(&root, &sample(), || true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{}\n", sample())
        );
        // Appended when absent, rest untouched.
        std::fs::write(&path, "# Mine\r\nkeep  \n").unwrap();
        write(
            &root,
            "<!-- turing-memory:start -->\nA\n<!-- turing-memory:end -->",
            || true,
        )
        .unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.starts_with("# Mine\r\nkeep  \n\n<!-- turing-memory:start -->"));
        // Replaced in place between surrounding text.
        std::fs::write(&path, format!("above \u{e9}\n{}\nbelow\n", sample())).unwrap();
        write(
            &root,
            "<!-- turing-memory:start -->\nB\n<!-- turing-memory:end -->",
            || true,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "above \u{e9}\n<!-- turing-memory:start -->\nB\n<!-- turing-memory:end -->\nbelow\n"
        );
        // A declined confirmation and a broken block both leave the file alone.
        assert_eq!(
            write(&root, "x", || false),
            Err(MemoryError::ApprovalDeclined)
        );
        for bad in [
            "a <!-- turing-memory:start --> b",
            "<!-- turing-memory:end -->",
            "<!-- turing-memory:end --> <!-- turing-memory:start -->",
            &sample().repeat(2),
            &format!("{}<!-- turing-memory:end -->", sample()),
        ] {
            std::fs::write(&path, bad).unwrap();
            let asked = std::cell::Cell::new(false);
            let result = write(&root, "x", || {
                asked.set(true);
                true
            });
            assert_eq!(result, Err(MemoryError::InvalidInput));
            assert!(!asked.get());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }

    #[cfg(unix)]
    #[test]
    fn export_refuses_a_symlinked_agents_md() {
        let dir = tempfile::tempdir().unwrap();
        let root = Dir::open_ambient_dir(dir.path(), ambient_authority()).unwrap();
        let target = dir.path().join("real.md");
        std::fs::write(&target, "original").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(TARGET)).unwrap();
        let asked = std::cell::Cell::new(false);
        let result = write(&root, "x", || {
            asked.set(true);
            true
        });
        assert_eq!(result, Err(MemoryError::InvalidInput));
        assert!(!asked.get());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        // A dangling link is refused too, and nothing is created through it.
        std::fs::remove_file(dir.path().join(TARGET)).unwrap();
        std::os::unix::fs::symlink(dir.path().join("gone.md"), dir.path().join(TARGET)).unwrap();
        assert_eq!(write(&root, "x", || true), Err(MemoryError::InvalidInput));
        assert!(!dir.path().join("gone.md").exists());
    }
}
