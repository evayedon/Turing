//! Durable recovery records for sandbox grants. Recover only at startup, before
//! any live session of this process can own a log. Each log names the Turing process that
//! owns it, and recovery leaves alone the logs of an owner that is still running (another
//! Turing instance sharing the same app data).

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
/// An interrupted write's temp file this old belongs to no live write.
const STALE_PENDING: std::time::Duration = std::time::Duration::from_secs(600);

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
        // The owner first, so a log never exists without one (on a supported OS).
        if let Some(started) = process_start(std::process::id()) {
            let owner = format!("{} {started}", std::process::id());
            atomic_write(dir, &owner_name(session), owner.as_bytes())?;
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
        remove(&self.dir, &self.dir.join(self.name))?;
        remove_owner(&self.dir, self.session)
    }
}

fn remove_owner(dir: &Path, session: Uuid) -> io::Result<()> {
    match fs::remove_file(dir.join(owner_name(session))) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Makes the session's owner look dead (a pid that now names another process).
#[cfg(test)]
pub(crate) fn simulate_crash(dir: &Path, session: Uuid) {
    fs::write(
        dir.join(owner_name(session)),
        format!("{} 0", std::process::id()),
    )
    .unwrap();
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

fn owner_name(session: Uuid) -> String {
    format!("{session}.owner")
}

/// The pid in a `pid start` record, while that pid is still the same process.
fn running(record: &Path) -> Option<u32> {
    let text = read_limited(record, 64).ok()?;
    let text = String::from_utf8_lossy(&text);
    let (pid, started) = text.split_once(' ')?;
    let pid = pid.parse::<u32>().ok().filter(|pid| *pid > 1)?;
    (process_start(pid).as_deref() == Some(started)).then_some(pid)
}

/// Whether the session's owning Turing process is still running.
fn owner_alive(dir: &Path, session: &str) -> bool {
    running(&dir.join(format!("{session}.owner"))).is_some()
}

/// When `pid` started, so a recorded pid that the OS has since reused is never signalled.
/// Linux counts the start time from boot, so it is qualified by the boot id: after a reboot,
/// a reused pid with the same start tick is not mistaken for the recorded process.
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<String> {
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (starttime); the command name in field 2 may hold spaces, so count after ')'.
    let fields = &stat[stat.rfind(')')? + 1..];
    let started = fields.split_whitespace().nth(19)?;
    Some(format!("{}/{started}", boot.trim()))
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

#[cfg(windows)]
fn process_start(pid: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, STILL_ACTIVE},
        System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let mut code = 0;
    let running = unsafe {
        GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0
            && GetExitCodeProcess(process, &mut code) != 0
    } && code == STILL_ACTIVE as u32;
    unsafe { CloseHandle(process) };
    running.then(|| format!("{}.{}", created.dwHighDateTime, created.dwLowDateTime))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn process_start(_pid: u32) -> Option<String> {
    None
}

/// Kills a recorded server's process group, but only while its leader is the same process.
// shortcut: a group whose leader already exited is not killed (its pgid cannot be proven to be
// the server's), and a pid could exit and be reused between the check and the kill; checking
// each member's start time would close both.
fn kill_recorded(record: &Path) {
    #[cfg(unix)]
    if let Some(pid) = running(record).and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
            libc::kill(pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = record;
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
    // First end servers that outlived their (dead) owner, and clear files no live session can
    // own: old temp files of interrupted writes, retirements from earlier runs whose log is
    // gone, and owner records left without a log.
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        let log_gone =
            |session: &str| fs::symlink_metadata(dir.join(format!("{session}.json"))).is_err();
        if let Some(session) = name.strip_suffix(".pid") {
            if !owner_alive(dir, session) {
                kill_recorded(&path);
                let _ = fs::remove_file(&path);
            }
        } else if name.starts_with(".pending-") {
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STALE_PENDING);
            if old {
                let _ = fs::remove_file(&path);
            }
        } else if let Some(session) = name.strip_suffix(".retired") {
            if log_gone(session) {
                let _ = fs::remove_file(&path);
            }
        } else if let Some(session) = name.strip_suffix(".owner") {
            if log_gone(session) && !owner_alive(dir, session) {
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
        if owner_alive(dir, &session.to_string()) {
            continue;
        }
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
            .and_then(|()| remove_owner(dir, session))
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
    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_start_record_from_another_boot_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let current = super::process_start(pid).unwrap();
        let (boot, started) = current.split_once('/').unwrap();
        assert!(!boot.is_empty() && !started.is_empty() && !boot.contains(' '));
        let record = dir.path().join("record");
        std::fs::write(&record, format!("{pid} {current}")).unwrap();
        assert_eq!(super::running(&record), Some(pid));
        // Same pid and start tick, recorded on an earlier boot.
        let other = format!("{pid} 00000000-0000-0000-0000-000000000000/{started}");
        std::fs::write(&record, other).unwrap();
        assert_eq!(super::running(&record), None);
    }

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
        // The owner (this process) is alive: another instance's recovery leaves the log alone.
        assert_eq!(recover_with(&dir, |_, _| unreachable!()).unwrap(), 0);
        simulate_crash(&dir, session);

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
        let fresh = dir.join(".pending-def");
        let stale = dir.join(format!("{gone}.retired"));
        let planted = dir.join(format!("{}.json", Uuid::new_v4()));
        fs::write(&pending, b"[]").unwrap();
        fs::File::options()
            .write(true)
            .open(&pending)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - 2 * STALE_PENDING)
            .unwrap();
        // A fresh temp file may be another instance's write in progress.
        fs::write(&fresh, b"[]").unwrap();
        fs::write(&stale, b"").unwrap();
        fs::create_dir(&planted).unwrap();
        // Twice: a directory named like a log never fails recovery.
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 0);
        assert_eq!(recover_with(dir, |_, _| Ok(())).unwrap(), 0);
        assert!(!pending.exists());
        assert!(fresh.exists());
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
        let session = Uuid::new_v4();
        let log = GrantLog::create(dir.path(), session).unwrap();
        log.record_process(server.id()).unwrap();
        // A record whose pid now names a different process (pid reuse) is never signalled.
        fs::write(
            dir.path().join(format!("{}.pid", Uuid::new_v4())),
            format!("{} 1.0", other.id()),
        )
        .unwrap();
        std::mem::forget(log);
        // A live owner (another Turing instance) keeps its server and its log.
        assert_eq!(recover_stale(dir.path()).unwrap(), 0);
        assert!(server.try_wait().unwrap().is_none());
        assert!(dir.path().join(format!("{session}.pid")).exists());
        simulate_crash(dir.path(), session);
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
