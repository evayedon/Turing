//! Comparison targets are independent of the bounded hunks shown in task history.
//! A target alone says nothing about whether the starting tree can be recreated.
use super::{ChangedFile, ReviewView};
use crate::agent::checkpoint::ChangeKind;
use crate::memory::store::learning::excerpt;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize, Debug, PartialEq)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Target {
    NotKept,
    NoChanges,
    IncompleteDiff,
    IncompleteRequest,
    NoVerification,
    IncompleteCommand,
    Recorded {
        diff_sha256: String,
        file_count: usize,
    },
}

pub(super) fn target(
    outcome: &str,
    review: Option<&ReviewView>,
    request: &str,
    commands: &[Vec<String>],
) -> Target {
    // Only a cancelled or failed task is recorded without a review.
    let (true, Some(view)) = (matches!(outcome, "kept" | "keptAfterEdits"), review) else {
        return Target::NotKept;
    };
    if view.incomplete_diff || !view.untracked_changes.is_empty() || !view.git_warnings.is_empty() {
        return Target::IncompleteDiff;
    }
    if view.files.is_empty() {
        return Target::NoChanges;
    }
    if excerpt(request, 2048) != request {
        return Target::IncompleteRequest;
    }
    if commands.is_empty() {
        return Target::NoVerification;
    }
    if commands
        .iter()
        .any(|args| args.is_empty() || args.iter().any(|arg| excerpt(arg, 512) != *arg))
    {
        return Target::IncompleteCommand;
    }
    match fingerprint(&view.files) {
        Some(diff_sha256) => Target::Recorded {
            diff_sha256,
            file_count: view.files.len(),
        },
        None => Target::IncompleteDiff,
    }
}

// Length framing distinguishes adjacent fields, and presence bits distinguish
// absent files from empty files. Keep the original bytes, including line endings.
fn fingerprint(files: &[ChangedFile]) -> Option<String> {
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_unstable_by_key(|file| &file.relative_path);
    let mut hash = Sha256::new();
    hash.update(b"turing-review-v1\0");
    let mut previous = None;
    for file in ordered {
        let path = file.relative_path.as_str();
        if previous == Some(path) || path.is_empty() || excerpt(path, 512) != path {
            return None;
        }
        previous = Some(path);
        let expected = match file.change {
            ChangeKind::Modified => (true, true),
            ChangeKind::Created => (false, true),
            ChangeKind::Deleted => (true, false),
        };
        if (file.before.is_some(), file.after.is_some()) != expected {
            return None;
        }
        for field in [Some(path), file.before.as_deref(), file.after.as_deref()] {
            hash.update([u8::from(field.is_some())]);
            if let Some(text) = field {
                hash.update((text.len() as u64).to_be_bytes());
                hash.update(text.as_bytes());
            }
        }
    }
    Some(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(path: &str, after: &str) -> ChangedFile {
        ChangedFile {
            relative_path: path.into(),
            change: ChangeKind::Modified,
            before: Some("original".into()),
            after: Some(after.into()),
        }
    }

    #[test]
    fn full_diff_is_order_independent_and_sensitive_to_unshown_bytes() {
        let a = file("a", &"x".repeat(60_000));
        let b = file("b", "next");
        let digest = fingerprint(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(Some(&digest), fingerprint(&[b.clone(), a.clone()]).as_ref());
        let mut changed = a.clone();
        changed.after.as_mut().unwrap().push('!');
        assert_ne!(Some(digest), fingerprint(&[changed, b]));
        assert!(fingerprint(&[a.clone(), a]).is_none());
    }

    #[test]
    fn missing_content_is_accepted_only_for_creation_or_deletion() {
        let mut f = file("a", "");
        f.before = None;
        assert!(fingerprint(std::slice::from_ref(&f)).is_none());
        f.change = ChangeKind::Created;
        let created = fingerprint(std::slice::from_ref(&f)).unwrap();
        f.change = ChangeKind::Deleted;
        std::mem::swap(&mut f.before, &mut f.after);
        assert_ne!(created, fingerprint(&[f]).unwrap());
    }

    #[test]
    fn rejects_unusable_comparison_inputs() {
        let mut view = ReviewView {
            incomplete_diff: false,
            files: vec![file("a", "kept")],
            untracked_changes: vec![],
            git_warnings: vec![],
            reason: super::super::ReviewReason::Finished,
            verification: super::super::Verification::Passed,
            sandboxed: Some(true),
            summary: None,
            memory: None,
        };
        let commands = vec![vec!["cargo".into(), "test".into()]];
        let compare = |v: &ReviewView| target("keptAfterEdits", Some(v), "fix", &commands);
        assert!(matches!(compare(&view), Target::Recorded { .. }));
        assert_eq!(
            target("rolledBack", Some(&view), "fix", &commands),
            Target::NotKept
        );
        assert_eq!(
            target("kept", Some(&view), "fix", &[]),
            Target::NoVerification
        );
        assert_eq!(
            target("kept", Some(&view), &"a".repeat(2049), &commands),
            Target::IncompleteRequest
        );
        assert_eq!(
            target("kept", Some(&view), "fix", &[vec!["a".repeat(513)]]),
            Target::IncompleteCommand
        );
        assert_eq!(target("cancelled", None, "fix", &commands), Target::NotKept);
        assert_eq!(
            target("kept", Some(&view), "fix", &[vec![]]),
            Target::IncompleteCommand
        );
        assert_eq!(
            target("kept", Some(&view), "token=abcdef0123456789", &commands),
            Target::IncompleteRequest
        );
        view.incomplete_diff = true;
        assert_eq!(compare(&view), Target::IncompleteDiff);
        view.incomplete_diff = false;
        view.git_warnings.push("a".into());
        assert_eq!(compare(&view), Target::IncompleteDiff);
        view.git_warnings.clear();
        // Redacted content is absent from a modified file.
        view.files[0].after = None;
        assert_eq!(compare(&view), Target::IncompleteDiff);
        view.files.clear();
        assert_eq!(compare(&view), Target::NoChanges);
        view.untracked_changes.push("outside.txt".into());
        assert_eq!(compare(&view), Target::IncompleteDiff);
    }

    #[test]
    fn targets_serialize_as_the_shared_contract() {
        use crate::contract_fixtures::{assert_enum_values, at};
        let all = [
            Target::NotKept,
            Target::NoChanges,
            Target::IncompleteDiff,
            Target::IncompleteRequest,
            Target::NoVerification,
            Target::IncompleteCommand,
            Target::Recorded {
                diff_sha256: "0".repeat(64),
                file_count: 2,
            },
        ];
        let values: Vec<_> = all
            .iter()
            .map(|t| serde_json::to_value(t).unwrap())
            .collect();
        let statuses: Vec<_> = values.iter().map(|v| v["status"].clone()).collect();
        assert_enum_values("ComparisonStatus", &statuses);
        assert_eq!(&values[6], at("/memory/comparison"));
        assert_eq!(values[0], serde_json::json!({"status":"notKept"}));
    }
}
