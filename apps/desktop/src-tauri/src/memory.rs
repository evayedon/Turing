//! Per-project memory: a brief and scoped lessons, owned by the host.

pub mod commands;
mod draft;
mod export;
pub mod identity;
mod import;
mod learn;
#[allow(dead_code)] // wired to commands in Task 6
mod measure;
pub mod model;
mod section;
pub mod store;
pub mod turns;

use identity::Resolution;
use section::{build, paths_in, SectionInput, MAX_FILE_TEXT_BYTES};
use serde::Serialize;
use std::path::Path;
use store::MemoryStore;
use uuid::Uuid;

pub(crate) use section::{MemorySection, MEMORY_HEADER};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemoryError {
    WorkspaceDenied,
    NotFound,
    InvalidInput,
    TooLarge,
    TooMany,
    Conflict,
    ApprovalDeclined,
    NotBound,
    Io,
    /// The text may hold a key, token or password; it is never saved as memory.
    Credential,
}

/// What a turn or task used, as reported to the developer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryUse {
    pub brief_version: u64,
    pub lesson_ids: Vec<Uuid>,
}

impl MemorySection {
    pub(crate) fn used(&self) -> MemoryUse {
        MemoryUse {
            brief_version: self.brief_version,
            lesson_ids: self.lesson_ids.clone(),
        }
    }
}

/// The memory bound to this workspace key. `Offer` and `Unbound` serve nothing, and
/// any error is swallowed: a broken memory must never block Agent or Ask.
pub(crate) fn for_workspace(app_local_data: &Path, key: &str) -> Option<MemoryStore> {
    match identity::resolve(app_local_data, key, None) {
        // Bound: a write through this store re-checks the binding under its lock.
        Ok(Resolution::Bound(id)) => MemoryStore::open(app_local_data, id)
            .ok()
            .map(|s| s.bound_to(key)),
        _ => None,
    }
}

/// Reads the store and builds the section for `request`. `files` are workspace-relative
/// paths already in the context; `read` is the caller's authorized workspace read, and
/// anything over `MAX_FILE_TEXT_BYTES` is ignored. Symbols come from the request text
/// and file contents only.
pub(crate) fn section_for(
    store: &MemoryStore,
    request: &str,
    files: &[String],
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<MemorySection> {
    let (version, brief, lessons) = store.prompt_inputs().ok()?;
    let mut section = section_from(version, &brief, &lessons, request, files, read);
    section.binding = Some(store.root.clone());
    Some(section)
}

fn section_from(
    version: u64,
    brief: &model::Brief,
    lessons: &[model::Lesson],
    request: &str,
    files: &[String],
    read: &dyn Fn(&str) -> Option<String>,
) -> MemorySection {
    let mut paths = paths_in(request);
    for f in files {
        if !paths.contains(f) {
            paths.push(f.clone());
        }
    }
    let file_text = |p: &str| read(p).filter(|t| t.len() <= MAX_FILE_TEXT_BYTES);
    build(
        &SectionInput {
            brief,
            lessons,
            request,
            paths: &paths,
            symbols: &[],
            file_text: &file_text,
        },
        version,
    )
}

/// Drops every lesson that cites `task` as evidence, so a replay of that task cannot
/// be helped by what it taught.
pub(crate) fn held_out(mut lessons: Vec<model::Lesson>, task: Uuid) -> Vec<model::Lesson> {
    let id = task.to_string();
    lessons.retain(|l| !l.evidence.iter().any(|e| e.eq_ignore_ascii_case(&id)));
    lessons
}

/// One memory snapshot for replays: the project memory minus the lessons learned from
/// `held_out`. It never writes, and it holds no store.
pub(crate) struct ReplayMemory {
    #[allow(dead_code)]
    // shortcut: only the measurement runner reads it, and it is not wired to a command until Task 6
    pub held_out: Uuid,
    pub version: u64,
    pub brief: model::Brief,
    pub lessons: Vec<model::Lesson>,
}

#[allow(dead_code)] // `new` is only called by the measurement runner, not wired to a command until Task 6
impl ReplayMemory {
    pub(crate) fn new(
        version: u64,
        brief: model::Brief,
        lessons: Vec<model::Lesson>,
        held_out_task: Uuid,
    ) -> Self {
        Self {
            held_out: held_out_task,
            version,
            brief,
            lessons: held_out(lessons, held_out_task),
        }
    }

    pub(crate) fn section(
        &self,
        request: &str,
        read: &dyn Fn(&str) -> Option<String>,
    ) -> MemorySection {
        section_from(self.version, &self.brief, &self.lessons, request, &[], read)
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LessonCheck {
    pub lesson_id: Uuid,
    pub text: String,
    pub command: Vec<String>,
}

/// Match against the proposed plan before approval, independently of the prompt budget.
pub(crate) fn checks_for(
    store: &MemoryStore,
    request: &str,
    files: &[String],
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<LessonCheck>> {
    let (_, _, mut lessons) = store.prompt_inputs().ok()?;
    lessons.retain(|l| l.command.is_some());
    let mut paths = paths_in(request);
    paths.extend(files.iter().cloned());
    let input = SectionInput {
        brief: &model::Brief::default(),
        lessons: &lessons,
        request,
        paths: &paths,
        symbols: &[],
        file_text: read,
    };
    Some(
        section::ranked(&input)
            .into_iter()
            .filter_map(|(_, lesson)| {
                Some(LessonCheck {
                    lesson_id: lesson.id,
                    text: lesson.text.clone(),
                    command: lesson.command.clone()?,
                })
            })
            .collect(),
    )
}

/// Scoped lessons for `files` that were not sent yet, as one follow-up section;
/// `None` when nothing new matches. `spent` is the memory text already sent, so
/// the first section and the follow-up together stay within one budget.
pub(crate) fn followup_for(
    store: &MemoryStore,
    request: &str,
    files: &[String],
    sent: &[Uuid],
    spent: usize,
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<MemorySection> {
    let (version, _, lessons) = store.prompt_inputs().ok()?;
    followup_from(version, &lessons, request, files, sent, spent, read)
}

pub(crate) fn followup_from(
    version: u64,
    lessons: &[model::Lesson],
    request: &str,
    files: &[String],
    sent: &[Uuid],
    spent: usize,
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<MemorySection> {
    let budget = section::MAX_SECTION_BYTES.checked_sub(spent)?;
    let lessons: Vec<model::Lesson> = lessons
        .iter()
        .filter(|l| {
            !sent.contains(&l.id) && !(l.scope.paths.is_empty() && l.scope.symbols.is_empty())
        })
        .cloned()
        .collect();
    let file_text = |p: &str| read(p).filter(|t| t.len() <= MAX_FILE_TEXT_BYTES);
    let mut paths = paths_in(request);
    paths.extend(files.iter().cloned());
    let section = section::build_within(
        &SectionInput {
            brief: &model::Brief::default(),
            lessons: &lessons,
            request,
            paths: &paths,
            symbols: &[],
            file_text: &file_text,
        },
        version,
        budget,
    );
    (!section.lesson_ids.is_empty() && section.text.len() <= budget).then_some(section)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_fixtures::assert_error_codes;

    #[test]
    fn memory_errors_match_the_shared_contract() {
        use MemoryError::*;
        assert_error_codes(
            "memory",
            &[
                WorkspaceDenied,
                NotFound,
                InvalidInput,
                TooLarge,
                TooMany,
                Conflict,
                ApprovalDeclined,
                NotBound,
                Io,
                Credential,
            ],
        );
    }

    fn lesson(text: &str, evidence: &[Uuid], paths: &[&str]) -> model::Lesson {
        model::Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind: model::LessonKind::Rule,
            text: text.into(),
            scope: model::Scope {
                paths: paths.iter().map(|p| p.to_string()).collect(),
                symbols: vec![],
            },
            evidence: evidence.iter().map(|e| e.to_string()).collect(),
            weight: 0,
            status: model::LessonStatus::Active,
            source: model::LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    #[test]
    fn held_out_drops_lessons_citing_the_task() {
        let (t, other) = (Uuid::new_v4(), Uuid::new_v4());
        let kept = held_out(
            vec![
                lesson("a", &[t], &[]),
                lesson("b", &[other], &[]),
                lesson("c", &[], &[]),
            ],
            t,
        );
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|l| !l.evidence.contains(&t.to_string())));
    }

    #[test]
    fn held_out_matches_an_upper_case_citation() {
        let t = Uuid::new_v4();
        let upper = t.to_string().to_ascii_uppercase();
        let mut l = lesson("a", &[], &[]);
        l.evidence.push(upper);
        assert!(held_out(vec![l], t).is_empty());
    }

    #[test]
    fn replay_section_excludes_held_out_lessons() {
        let (t, other) = (Uuid::new_v4(), Uuid::new_v4());
        let (l, keep) = (
            lesson("Learned from T.", &[t], &["src/a.rs"]),
            lesson("Learned elsewhere.", &[other], &["src/a.rs"]),
        );
        let replay =
            ReplayMemory::new(1, model::Brief::default(), vec![l.clone(), keep.clone()], t);
        let section = replay.section("Fix src/a.rs", &|_| None);
        assert!(!section.lesson_ids.contains(&l.id) && !section.text.contains(&l.text));
        assert!(section.lesson_ids.contains(&keep.id));
        assert!(section.binding.is_none());
    }
}
