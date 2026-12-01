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
    sync::{Mutex, MutexGuard},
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

/// Serialises every read-modify-write of the records, so a confirmation never clears a path
/// recorded while its dialog was open.
static RECORDS: Mutex<()> = Mutex::new(());

fn locked() -> io::Result<MutexGuard<'static, ()>> {
    RECORDS
        .lock()
        .map_err(|_| io::Error::other("git warning lock poisoned"))
}

fn save(app_data: &Path, identity: &str, paths: &BTreeSet<String>) -> io::Result<()> {
    let (dir, name) = file(app_data, identity);
    if paths.is_empty() {
        return match fs::remove_file(dir.join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    fs::create_dir_all(&dir)?;
    atomic_write(&dir, &name, &serde_json::to_vec(paths)?)
}

/// Adds `paths` to the workspace's record, durably.
pub(crate) fn record(app_data: &Path, identity: &str, paths: &[String]) -> io::Result<()> {
    let _lock = locked()?;
    let mut all: BTreeSet<String> = flagged(app_data, identity)
        .into_iter()
        .filter(|path| path != UNREADABLE)
        .collect();
    all.extend(paths.iter().cloned());
    save(app_data, identity, &all)
}

/// Lets a hook-running Git operation proceed: at once when nothing is flagged, otherwise only
/// after `confirm` (the native dialog) approves the flagged paths. Only the paths shown are
/// cleared; any recorded while the dialog was open are shown in another dialog first.
pub(crate) fn gate(
    app_data: &Path,
    identity: &str,
    mut confirm: impl FnMut(&[String]) -> bool,
) -> io::Result<bool> {
    loop {
        let shown = {
            let _lock = locked()?;
            flagged(app_data, identity)
        };
        if shown.is_empty() {
            return Ok(true);
        }
        // The lock is not held while the developer reads the dialog.
        if !confirm(&shown) {
            return Ok(false);
        }
        let _lock = locked()?;
        let remaining: BTreeSet<String> = flagged(app_data, identity)
            .into_iter()
            .filter(|path| !shown.contains(path))
            .collect();
        save(app_data, identity, &remaining)?;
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
    fn a_path_recorded_while_the_dialog_is_open_is_shown_before_git_runs() {
        let data = tempfile::tempdir().unwrap();
        record(data.path(), "A", &[".git".into()]).unwrap();
        let mut dialogs = Vec::new();
        assert!(!gate(data.path(), "A", |paths| {
            dialogs.push(paths.to_vec());
            if dialogs.len() == 1 {
                // An agent test finishes while the developer reads the first dialog.
                record(data.path(), "A", &[".husky".into()]).unwrap();
                true
            } else {
                false
            }
        })
        .unwrap());
        assert_eq!(
            dialogs,
            [vec![".git".to_owned()], vec![".husky".to_owned()]]
        );
        // Only the confirmed path was cleared.
        assert_eq!(flagged(data.path(), "A"), [".husky"]);
        assert!(gate(data.path(), "A", |paths| paths == [".husky"]).unwrap());
        assert!(flagged(data.path(), "A").is_empty());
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
