//! What a later replay needs to recreate the tree an Agent task started from: the commit,
//! the tracked changes on top of it, and the starting content of untracked files the task
//! touched. Anything that cannot be kept faithfully and safely is named, never guessed.
use super::ReviewView;
use crate::agent::checkpoint::ChangeKind;
use crate::git::{git_command, replay_head};
use crate::memory::model::has_credential;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io::Read, path::Path, process::Stdio};

// shortcut: 32 KiB start inside the task record; move to a sidecar file if too many real tasks are TooLarge.
const MAX_START_BYTES: usize = 32 * 1024;
const MAX_UNTRACKED: usize = 4_000;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Start {
    Replayable {
        head: String,
        patch: String,
        untracked: Vec<UntrackedFile>,
    },
    NotReplayable {
        reason: NotReplayable,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub(crate) struct UntrackedFile {
    pub path: String,
    pub content: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NotReplayable {
    NoGit,
    TooLarge,
    Sensitive,
    Unreadable,
    /// The workspace is a folder inside the repository; a clone recreates only the whole
    /// repository.
    Subfolder,
}

/// The starting point, read once before the agent changes anything.
#[derive(Debug, Clone)]
pub(super) struct Capture {
    pub(super) head: String,
    patch: String,
    untracked: BTreeSet<String>,
    /// Set when the starting point could not be read or is too wide to keep.
    problem: Option<NotReplayable>,
}

/// Output of a git command read up to a cap, so a huge diff is never buffered whole.
enum Capped {
    Text(String),
    Over,
    Failed,
}

fn capped_git(root: &Path, args: &[&str], cap: usize) -> Capped {
    let mut full = vec!["-c", "core.hooksPath="];
    full.extend_from_slice(args);
    let Ok(mut child) = git_command(root, &full)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Capped::Failed;
    };
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .map(|out| out.take(cap as u64 + 1).read_to_end(&mut bytes));
    let over = bytes.len() > cap;
    if over {
        let _ = child.kill();
    }
    let status = child.wait();
    match (read, over, status) {
        (_, true, _) => Capped::Over,
        (Some(Ok(_)), _, Ok(status)) if status.success() => {
            String::from_utf8(bytes).map_or(Capped::Failed, Capped::Text)
        }
        _ => Capped::Failed,
    }
}

pub(super) fn capture(root: &Path) -> Option<Capture> {
    let head = replay_head(root)?;
    let mut capture = Capture {
        head,
        patch: String::new(),
        untracked: BTreeSet::new(),
        problem: None,
    };
    match capped_git(root, &["rev-parse", "--show-prefix"], 4096) {
        Capped::Text(prefix) if prefix.trim().is_empty() => {}
        Capped::Text(_) => {
            capture.problem = Some(NotReplayable::Subfolder);
            return Some(capture);
        }
        _ => {
            capture.problem = Some(NotReplayable::Unreadable);
            return Some(capture);
        }
    }
    let patch = capped_git(
        root,
        &["diff", "--binary", "--no-ext-diff", "--no-textconv", "HEAD"],
        MAX_START_BYTES,
    );
    // Four thousand paths of at most 1 KiB each bound the listing.
    let others = capped_git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        MAX_UNTRACKED * 1024,
    );
    match (patch, others) {
        (Capped::Text(patch), Capped::Text(others)) => {
            capture.patch = patch;
            capture.untracked = others
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect();
            if capture.untracked.len() > MAX_UNTRACKED {
                capture.problem = Some(NotReplayable::TooLarge);
            }
        }
        (Capped::Failed, _) | (_, Capped::Failed) => {
            capture.problem = Some(NotReplayable::Unreadable)
        }
        _ => capture.problem = Some(NotReplayable::TooLarge),
    }
    Some(capture)
}

pub(super) fn replay_start(capture: Option<&Capture>, review: Option<&ReviewView>) -> Start {
    let not = |reason| Start::NotReplayable { reason };
    let Some(capture) = capture else {
        return not(NotReplayable::NoGit);
    };
    if let Some(reason) = capture.problem {
        return not(reason);
    }
    // A file the agent created needs no capture; only an untracked file it changed does.
    let mut untracked = Vec::new();
    for f in review
        .into_iter()
        .flat_map(|view| &view.files)
        .filter(|f| capture.untracked.contains(&f.relative_path) && f.change != ChangeKind::Created)
    {
        // No `before` means the starting content was not text or was withheld: the copy
        // would lack a file the agent changed.
        let Some(content) = f.before.clone() else {
            return not(NotReplayable::Unreadable);
        };
        untracked.push(UntrackedFile {
            path: f.relative_path.clone(),
            content,
        });
    }
    let bytes = capture.patch.len() + untracked.iter().map(|f| f.content.len()).sum::<usize>();
    if bytes > MAX_START_BYTES {
        return not(NotReplayable::TooLarge);
    }
    if has_credential(&capture.patch) || untracked.iter().any(|f| has_credential(&f.content)) {
        return not(NotReplayable::Sensitive);
    }
    Start::Replayable {
        head: capture.head.clone(),
        patch: capture.patch.clone(),
        untracked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{ChangedFile, ReviewReason, Verification};
    use crate::git::run_git;
    use std::fs;
    use tempfile::TempDir;

    fn git(root: &Path, args: &[&str]) -> String {
        let out = run_git(root, args).expect("git runs");
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn repo() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("a.txt"), "one\n").unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "x",
            ],
        );
        dir
    }

    fn view(files: &[(&str, ChangeKind, Option<&str>)]) -> ReviewView {
        ReviewView {
            incomplete_diff: false,
            reason: ReviewReason::Finished,
            files: files
                .iter()
                .map(|(path, change, before)| ChangedFile {
                    relative_path: (*path).into(),
                    change: *change,
                    before: before.map(Into::into),
                    after: Some("after".into()),
                })
                .collect(),
            untracked_changes: vec![],
            git_warnings: vec![],
            verification: Verification::NotRun,
            sandboxed: None,
            summary: None,
            memory: None,
        }
    }

    fn start_of(dir: &TempDir, review: Option<&ReviewView>) -> Start {
        replay_start(capture(dir.path()).as_ref(), review)
    }

    fn not_replayable(start: Start) -> NotReplayable {
        match start {
            Start::NotReplayable { reason } => reason,
            other => panic!("expected NotReplayable, got {other:?}"),
        }
    }

    #[test]
    fn clean_repo_is_replayable_with_empty_patch() {
        let dir = repo();
        let head = git(dir.path(), &["rev-parse", "HEAD"]);
        assert_eq!(
            start_of(&dir, None),
            Start::Replayable {
                head,
                patch: String::new(),
                untracked: vec![]
            }
        );
    }

    #[test]
    fn dirty_tracked_change_is_in_the_patch() {
        let dir = repo();
        fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let Start::Replayable { patch, .. } = start_of(&dir, None) else {
            panic!("replayable");
        };
        assert!(patch.contains("+two"));
    }

    #[test]
    fn touched_untracked_file_keeps_its_starting_content() {
        let dir = repo();
        fs::write(dir.path().join("notes.txt"), "a").unwrap();
        let review = view(&[("notes.txt", ChangeKind::Modified, Some("a"))]);
        let Start::Replayable { untracked, .. } = start_of(&dir, Some(&review)) else {
            panic!("replayable");
        };
        assert_eq!(
            untracked,
            vec![UntrackedFile {
                path: "notes.txt".into(),
                content: "a".into()
            }]
        );
    }

    #[test]
    fn agent_created_file_is_not_captured() {
        let dir = repo();
        let review = view(&[("new.txt", ChangeKind::Created, None)]);
        let Start::Replayable { untracked, .. } = start_of(&dir, Some(&review)) else {
            panic!("replayable");
        };
        assert!(untracked.is_empty());
    }

    #[test]
    fn outside_git_is_not_replayable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(capture(dir.path()).is_none());
        assert_eq!(
            not_replayable(replay_start(None, None)),
            NotReplayable::NoGit
        );
    }

    #[test]
    fn a_repository_subfolder_is_not_replayable() {
        let dir = repo();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let capture = capture(&dir.path().join("sub"));
        assert_eq!(
            not_replayable(replay_start(capture.as_ref(), None)),
            NotReplayable::Subfolder
        );
    }

    #[test]
    fn large_patch_is_not_replayable() {
        let dir = repo();
        fs::write(dir.path().join("a.txt"), "x".repeat(40 * 1024)).unwrap();
        assert_eq!(
            not_replayable(start_of(&dir, None)),
            NotReplayable::TooLarge
        );
    }

    #[test]
    fn credential_in_patch_is_not_replayable() {
        let dir = repo();
        fs::write(
            dir.path().join("a.txt"),
            "one\nAPI_KEY=sk-live-0123456789abcdef0123\n",
        )
        .unwrap();
        assert_eq!(
            not_replayable(start_of(&dir, None)),
            NotReplayable::Sensitive
        );
    }

    #[test]
    fn touched_untracked_file_without_a_starting_text_is_not_replayable() {
        let dir = repo();
        fs::write(dir.path().join("notes.txt"), "a").unwrap();
        let review = view(&[("notes.txt", ChangeKind::Modified, None)]);
        assert_eq!(
            not_replayable(start_of(&dir, Some(&review))),
            NotReplayable::Unreadable
        );
    }

    #[test]
    fn credential_in_a_touched_untracked_file_is_not_replayable() {
        let dir = repo();
        let secret = "API_KEY=sk-live-0123456789abcdef0123";
        fs::write(dir.path().join("env.txt"), secret).unwrap();
        let review = view(&[("env.txt", ChangeKind::Modified, Some(secret))]);
        assert_eq!(
            not_replayable(start_of(&dir, Some(&review))),
            NotReplayable::Sensitive
        );
    }

    #[test]
    fn too_many_untracked_files_is_not_replayable() {
        let dir = repo();
        for i in 0..=MAX_UNTRACKED {
            fs::write(dir.path().join(format!("f{i}")), "").unwrap();
        }
        assert_eq!(
            not_replayable(start_of(&dir, None)),
            NotReplayable::TooLarge
        );
    }

    #[test]
    fn start_round_trips_through_json() {
        let start = Start::NotReplayable {
            reason: NotReplayable::TooLarge,
        };
        let json = serde_json::to_value(&start).unwrap();
        assert_eq!(json["status"], "notReplayable");
        assert_eq!(json["reason"], "tooLarge");
        assert_eq!(serde_json::from_value::<Start>(json).unwrap(), start);
    }
}
