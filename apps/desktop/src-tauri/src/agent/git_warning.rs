//! Workspaces where an agent test created Git or hook files the sandbox could not stop
//! (Linux, Windows). The Git panel refuses commits and switches there until the developer
//! confirms, in a native dialog naming the flagged paths. Kept on disk until confirmed.
//!
//! Layout: `<app data>/agent-git-warnings/<sha256 of workspace identity>.json`, a JSON array
//! of workspace-relative paths.

use super::checkpoint::{atomic_write, read_limited};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const DIR: &str = "agent-git-warnings";
const MAX_RECORD: u64 = 1024 * 1024;
/// Named in the dialog when the record exists but cannot be read: fail closed.
pub(crate) const UNREADABLE: &str = "(the warning record could not be read)";

fn file(app_data: &Path, identity: &str) -> (PathBuf, String) {
    (
        app_data.join(DIR),
        format!("{:x}.json", Sha256::digest(identity.as_bytes())),
    )
}

/// Paths flagged for the workspace; empty when none. An unreadable record still flags.
pub(crate) fn flagged(app_data: &Path, identity: &str) -> Vec<String> {
    let (dir, name) = file(app_data, identity);
    match read_limited(&dir.join(name), MAX_RECORD) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        bytes => bytes
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .filter(|paths| !paths.is_empty())
            .unwrap_or_else(|| vec![UNREADABLE.into()]),
    }
}

/// Adds `paths` to the workspace's record, durably.
pub(crate) fn record(app_data: &Path, identity: &str, paths: &[String]) -> io::Result<()> {
    let (dir, name) = file(app_data, identity);
    fs::create_dir_all(&dir)?;
    let mut all: BTreeSet<String> = flagged(app_data, identity)
        .into_iter()
        .filter(|path| path != UNREADABLE)
        .collect();
    all.extend(paths.iter().cloned());
    atomic_write(&dir, &name, &serde_json::to_vec(&all)?)
}

/// Lets a hook-running Git operation proceed: at once when nothing is flagged, otherwise only
/// after `confirm` (the native dialog) approves the flagged paths, which clears the record.
pub(crate) fn gate(
    app_data: &Path,
    identity: &str,
    confirm: impl FnOnce(&[String]) -> bool,
) -> io::Result<bool> {
    let paths = flagged(app_data, identity);
    if paths.is_empty() {
        return Ok(true);
    }
    if !confirm(&paths) {
        return Ok(false);
    }
    let (dir, name) = file(app_data, identity);
    match fs::remove_file(dir.join(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_persists_until_the_developer_confirms() {
        let data = tempfile::tempdir().unwrap();
        assert!(gate(data.path(), "A", |_| panic!("nothing flagged")).unwrap());
        record(data.path(), "A", &[".git".into()]).unwrap();
        record(data.path(), "A", &["src/.husky".into(), ".git".into()]).unwrap();
        // Other workspaces are unaffected.
        assert!(flagged(data.path(), "B").is_empty());
        let mut named = Vec::new();
        assert!(!gate(data.path(), "A", |paths| {
            named = paths.to_vec();
            false
        })
        .unwrap());
        assert_eq!(named, [".git", "src/.husky"]);
        // Declining keeps the flag; confirming clears it.
        assert!(gate(data.path(), "A", |_| true).unwrap());
        assert!(flagged(data.path(), "A").is_empty());
        assert!(gate(data.path(), "A", |_| panic!("cleared")).unwrap());
    }

    #[test]
    fn an_unreadable_record_still_refuses() {
        let data = tempfile::tempdir().unwrap();
        record(data.path(), "A", &[".git".into()]).unwrap();
        let (dir, name) = file(data.path(), "A");
        fs::write(dir.join(name), "{not json").unwrap();
        assert_eq!(flagged(data.path(), "A"), [UNREADABLE]);
        assert!(!gate(data.path(), "A", |_| false).unwrap());
    }
}
