//! Durable recovery records for sandbox grants. Recover only at startup, before
//! any live session can own a log.

use crate::{
    agent::checkpoint::{atomic_write, read_limited},
    drafts::{private_dir, sync_dir},
    execution::sandbox::revoke_grants,
};
use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub(crate) struct GrantLog {
    dir: PathBuf,
    name: String,
    paths: Vec<String>,
}

impl GrantLog {
    pub(crate) fn create(dir: &Path, session: Uuid) -> io::Result<Self> {
        private_dir(dir)?;
        if let Some(parent) = dir.parent().filter(|path| !path.as_os_str().is_empty()) {
            sync_dir(parent)?;
        }

        if fs::symlink_metadata(dir.join(retired_name(session))).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let name = format!("{session}.json");
        let mut temp = tempfile::Builder::new()
            .prefix(".pending-")
            .tempfile_in(dir)?;
        temp.write_all(b"[]")?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(dir.join(&name))
            .map_err(|error| error.error)?;
        sync_dir(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            name,
            paths: Vec::new(),
        })
    }

    /// The caller may apply the grant only after this write succeeds.
    pub(crate) fn record(&mut self, path: &Path) -> io::Result<()> {
        let path = path
            .to_str()
            .filter(|text| valid_path(text))
            .ok_or(io::ErrorKind::InvalidInput)?;
        if self.paths.iter().any(|known| known == path) {
            return Ok(());
        }
        let mut updated = self.paths.clone();
        updated.push(path.to_owned());
        let bytes = serde_json::to_vec(&updated)?;
        if bytes.len() as u64 > MAX_LOG_BYTES {
            return Err(io::Error::other(
                "MCP sandbox grant log exceeds its size limit",
            ));
        }
        atomic_write(&self.dir, &self.name, &bytes)?;
        self.paths = updated;
        Ok(())
    }

    pub(crate) fn paths(&self) -> &[String] {
        &self.paths
    }

    /// Call only after the session has stopped and its grants were revoked.
    pub(crate) fn finish(self) -> io::Result<()> {
        remove(&self.dir, &self.dir.join(self.name))
    }
}

pub(crate) fn recover_stale(dir: &Path) -> io::Result<usize> {
    recover_with(dir, revoke_grants)
}

/// Marks a session whose grants could not be listed. Its id is never used again, so whatever
/// such grants left behind (an ACE naming the session's AppContainer) grants nothing.
fn retired_name(session: Uuid) -> String {
    format!("{session}.retired")
}

fn valid_path(path: &str) -> bool {
    let location = Path::new(path);
    location.is_absolute()
        && !path.contains('\0')
        && !location
            .components()
            .any(|part| matches!(part, Component::ParentDir))
}

fn remove(dir: &Path, log: &Path) -> io::Result<()> {
    fs::remove_file(log)?;
    sync_dir(dir)
}

fn recover_with(
    dir: &Path,
    mut revoke: impl FnMut(Uuid, &[String]) -> io::Result<()>,
) -> io::Result<usize> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    }
    let mut recovered = 0;
    let mut failure = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(session) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|name| {
                Uuid::parse_str(name)
                    .ok()
                    .filter(|id| id.to_string() == name)
            })
        else {
            continue;
        };
        let log = entry.path();
        let paths = read_limited(&log, MAX_LOG_BYTES)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .filter(|paths| paths.iter().all(|path| valid_path(path)));
        // A damaged record still names the profile to delete: revoke with no paths, after
        // retiring the id (as v0.3 does for a checkpoint without a readable grant log).
        let retired = match paths {
            Some(_) => Ok(()),
            None => atomic_write(dir, &retired_name(session), b""),
        };
        let paths = paths.unwrap_or_default();
        match retired
            .and_then(|()| revoke(session, &paths))
            .and_then(|()| remove(dir, &log))
        {
            Ok(()) => recovered += 1,
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(recovered), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_are_logged_before_apply_and_recovered_after_a_crash() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("grants");
        let session = Uuid::new_v4();
        let first = root.path().join("data");
        let second = root.path().join("temp");
        let mut log = GrantLog::create(&dir, session).unwrap();
        log.record(&first).unwrap();
        log.record(&second).unwrap();
        log.record(&first).unwrap();
        let expected = log.paths().to_vec();
        assert_eq!(expected.len(), 2);
        assert_eq!(
            GrantLog::create(&dir, session).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(log);

        let record = dir.join(format!("{session}.json"));
        assert_eq!(
            recover_with(&dir, |id, paths| {
                assert_eq!(id, session);
                assert_eq!(paths, expected);
                assert!(record.is_file());
                Ok(())
            })
            .unwrap(),
            1
        );
        assert!(!record.exists());
        assert_eq!(recover_stale(&dir).unwrap(), 0);
    }

    #[test]
    fn corrupt_records_still_revoke_the_profile_and_failed_revocation_can_retry() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let session = Uuid::new_v4();
        let record = dir.join(format!("{session}.json"));
        fs::write(&record, b"invalid JSON").unwrap();
        assert!(recover_with(dir, |id, paths| {
            assert_eq!(id, session);
            assert!(paths.is_empty());
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .is_err());
        assert!(record.exists());
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 1);
        assert!(!record.exists());
        // Grants that could not be listed may survive revocation, so the id is retired.
        assert_eq!(
            GrantLog::create(dir, session).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 0);
    }

    #[test]
    fn finished_sessions_leave_no_recovery_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = GrantLog::create(dir.path(), Uuid::new_v4()).unwrap();
        assert!(log.record(Path::new("relative")).is_err());
        assert!(log.record(&dir.path().join("../other")).is_err());
        log.finish().unwrap();
        assert_eq!(recover_stale(dir.path()).unwrap(), 0);
    }
}
