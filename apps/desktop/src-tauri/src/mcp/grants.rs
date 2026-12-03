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
    session: Uuid,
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
            session,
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

    /// Records the server's leader, so recovery can kill a server that outlived a Turing crash
    /// (bubblewrap and Windows jobs already end it with Turing; macOS and Landlock do not).
    pub(crate) fn record_process(&self, pid: u32) -> io::Result<()> {
        let Some(started) = process_start(pid) else {
            return Ok(());
        };
        atomic_write(
            &self.dir,
            &process_name(self.session),
            format!("{pid} {started}").as_bytes(),
        )
    }

    /// Call only after the session has stopped and its grants were revoked.
    pub(crate) fn finish(self) -> io::Result<()> {
        match fs::remove_file(self.dir.join(process_name(self.session))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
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

fn process_name(session: Uuid) -> String {
    format!("{session}.pid")
}

/// When `pid` started, so a recorded pid that the OS has since reused is never signalled.
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (starttime); the command name in field 2 may hold spaces, so count after ')'.
    let fields = &stat[stat.rfind(')')? + 1..];
    fields.split_whitespace().nth(19).map(str::to_owned)
}

#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Option<String> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            libc::pid_t::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(format!(
        "{}.{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_start(_pid: u32) -> Option<String> {
    None
}

/// Kills a recorded server's process group, but only while its leader is the same process.
fn kill_recorded(record: &Path) {
    let Ok(text) = read_limited(record, 64) else {
        return;
    };
    let text = String::from_utf8_lossy(&text);
    let Some((pid, started)) = text.split_once(' ') else {
        return;
    };
    let Ok(pid) = pid.parse::<u32>() else {
        return;
    };
    if pid > 1 && process_start(pid).as_deref() == Some(started) {
        #[cfg(unix)]
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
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
    // First end servers that outlived a crash, and clear files no live session can own: an
    // interrupted create's temp file, and retirements from earlier runs whose log is gone.
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if name.ends_with(".pid") {
            kill_recorded(&path);
            let _ = fs::remove_file(&path);
        } else if name.starts_with(".pending-") {
            let _ = fs::remove_file(&path);
        } else if let Some(session) = name.strip_suffix(".retired") {
            if fs::symlink_metadata(dir.join(format!("{session}.json"))).is_err() {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let mut recovered = 0;
    let mut failure = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // GrantLog only writes files; anything else here is not a log, and is left alone.
        if entry.file_type()?.is_dir() {
            continue;
        }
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
    fn recovery_clears_leftovers_and_tolerates_a_directory_log() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let gone = Uuid::new_v4();
        let pending = dir.join(".pending-abc");
        let stale = dir.join(format!("{gone}.retired"));
        let planted = dir.join(format!("{}.json", Uuid::new_v4()));
        fs::write(&pending, b"[]").unwrap();
        fs::write(&stale, b"").unwrap();
        fs::create_dir(&planted).unwrap();
        // Twice: a directory named like a log never fails recovery.
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 0);
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 0);
        assert!(!pending.exists());
        assert!(!stale.exists());
        assert!(planted.is_dir());
        GrantLog::create(dir, gone).unwrap().finish().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn recovery_kills_a_recorded_server_that_outlived_a_crash() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let dir = tempfile::tempdir().unwrap();
        let mut server = std::process::Command::new("sleep")
            .arg("600")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut other = std::process::Command::new("sleep")
            .arg("600")
            .process_group(0)
            .spawn()
            .unwrap();
        let log = GrantLog::create(dir.path(), Uuid::new_v4()).unwrap();
        log.record_process(server.id()).unwrap();
        // A record whose pid now names a different process (pid reuse) is never signalled.
        fs::write(
            dir.path().join(format!("{}.pid", Uuid::new_v4())),
            format!("{} 1.0", other.id()),
        )
        .unwrap();
        std::mem::forget(log);
        assert_eq!(recover_stale(dir.path()).unwrap(), 1);
        assert_eq!(server.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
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
