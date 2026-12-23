//! Versioned per-project memory on disk with a change log, proposals and restore.
//!
//! Files live under `<app_local_data>/memory/<memory_id>/`: `brief.json`,
//! `lessons/<id>.json`, `proposals/<id>.json`, `log.jsonl` and `version`.

pub(crate) mod learning;
mod measurements;
pub(crate) mod sharing;
use super::model::{
    is_citation, validate_brief, validate_brief_shape, validate_lesson, validate_lesson_shape,
    Brief, BriefSection, Lesson, LessonSource,
};
use super::MemoryError;
use crate::agent::checkpoint::atomic_write;
use crate::drafts::{private_dir, sync_dir};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, io};
use uuid::Uuid;

const MAX_LESSONS: usize = 500;
const MAX_PROPOSALS: usize = 200;
const MAX_ORIGIN_BYTES: usize = 256;
const MAX_FLAGS: usize = 16;
const LOG_CAP_BYTES: u64 = 20 * 1024 * 1024;
const BRIEF: &str = "brief.json";
const LOG: &str = "log.jsonl";
const VERSION: &str = "version";

/// Guards every write: two worktrees can share one memory. `MemoryGuard` adds a file
/// lock so two app instances sharing app data are serialized too.
static MEMORY_CHANGES: Mutex<()> = Mutex::new(());
const LOCK: &str = ".lock";

type Result<T> = std::result::Result<T, MemoryError>;

#[cfg(test)]
thread_local! {
    static FAIL_AT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Test hook: fails once, with `Io`, at the named step.
#[cfg(test)]
fn failpoint(name: &'static str) -> Result<()> {
    if FAIL_AT.with(|f| f.get()) == Some(name) {
        FAIL_AT.with(|f| f.set(None));
        return Err(MemoryError::Io);
    }
    Ok(())
}

#[cfg(not(test))]
fn failpoint(_name: &'static str) -> Result<()> {
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Actor {
    Developer,
    Outcome,
    Proposal,
    Import,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Brief,
    Lesson(Uuid),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogEntry {
    pub version: u64,
    pub at: u64,
    pub actor: Actor,
    pub target: Target,
    pub before: Option<Value>,
    pub after: Option<Value>,
    /// The proposal this change approved; its file is removed with the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum ProposedChange {
    Brief { section: BriefSection, text: String },
    Lesson(Lesson),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
    pub id: Uuid,
    pub change: ProposedChange,
    pub origin: String,
    pub flags: Vec<String>,
    pub created: u64,
}

pub(crate) struct Snapshot {
    pub(crate) version: u64,
    pub(crate) brief: Brief,
    pub(crate) lessons: Vec<Lesson>,
    pub(crate) proposals: Vec<Proposal>,
    pub(crate) learning: bool,
    pub(crate) sharing: sharing::Sharing,
    /// Newest first.
    pub(crate) history: Vec<LogEntry>,
    /// New task outcomes cannot be recorded: every kept record is cited.
    pub(crate) task_history_full: bool,
}

/// Test setup standing in for `identity::create`, the only maker of a memory's root.
#[cfg(test)]
fn make_root(app_local_data: &Path, memory_id: Uuid) {
    let dir = app_local_data.join("memory").join(memory_id.to_string());
    fs::create_dir_all(dir).unwrap();
}

pub(crate) struct MemoryStore {
    app_local_data: PathBuf,
    id: Uuid,
    pub(crate) root: PathBuf,
    log_cap: u64,
    /// Set by `bound_to`: every change first checks this workspace is still bound here.
    bound_key: Option<String>,
}

impl MemoryStore {
    /// Opens an existing memory; see `make`.
    pub(crate) fn open(app_local_data: &Path, memory_id: Uuid) -> Result<Self> {
        Self::open_capped(app_local_data, memory_id, LOG_CAP_BYTES)
    }

    /// Makes the root a test needs, which `open` refuses to do.
    #[cfg(test)]
    pub(crate) fn open_new(app_local_data: &Path, memory_id: Uuid) -> Result<Self> {
        Self::open_with_log_cap(app_local_data, memory_id, LOG_CAP_BYTES)
    }

    #[cfg(test)]
    fn open_with_log_cap(app_local_data: &Path, memory_id: Uuid, cap: u64) -> Result<Self> {
        make_root(app_local_data, memory_id);
        Self::open_capped(app_local_data, memory_id, cap)
    }

    fn open_capped(app_local_data: &Path, memory_id: Uuid, log_cap: u64) -> Result<Self> {
        let store = Self::make(app_local_data, memory_id, log_cap)?;
        let _guard = store.lock()?;
        store.reconcile()?;
        Ok(store)
    }

    /// Only `identity::create` makes a memory's root folder; a missing root is
    /// `NotFound`, never rebuilt, so a stale handle cannot bring an erased memory
    /// back. The subfolders are made non-recursively for the same reason.
    fn make(app_local_data: &Path, memory_id: Uuid, log_cap: u64) -> Result<Self> {
        let root = app_local_data.join("memory").join(memory_id.to_string());
        let store = Self {
            app_local_data: app_local_data.to_owned(),
            id: memory_id,
            root,
            log_cap,
            bound_key: None,
        };
        store.require_root()?;
        for dir in ["lessons", "proposals", "turns"] {
            private_dir(&store.root.join(dir)).map_err(|_| MemoryError::Io)?;
        }
        Ok(store)
    }

    /// Every later change must find `key` still bound to this memory, checked under the
    /// same lock as the change itself; otherwise it is a `Conflict` and nothing is written.
    pub(crate) fn bound_to(mut self, key: &str) -> Self {
        self.bound_key = Some(key.to_owned());
        self
    }

    /// The shared lock, then the binding precondition, if any.
    fn lock(&self) -> Result<MemoryGuard> {
        let guard = guard(&self.app_local_data)?;
        if let Some(key) = &self.bound_key {
            super::identity::check_bound(&self.app_local_data, key, self.id)?;
        }
        Ok(guard)
    }

    fn require_root(&self) -> Result<()> {
        match fs::symlink_metadata(&self.root) {
            Ok(m) if m.is_dir() => Ok(()),
            Ok(_) => Err(MemoryError::InvalidInput),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(MemoryError::NotFound),
            Err(_) => Err(MemoryError::Io),
        }
    }

    /// The folder handle without recovery, for callers that already hold the lock and
    /// call `snapshot_locked`.
    pub(super) fn handle(app_local_data: &Path, memory_id: Uuid) -> Result<Self> {
        Self::make(app_local_data, memory_id, LOG_CAP_BYTES)
    }

    /// The log is written first, so a log entry ahead of `version` is a change that
    /// was interrupted: finish it. Call with the lock held, at the start of every
    /// mutation, so no handle ever appends a version twice. A torn log tail is dropped
    /// and an approved proposal whose file survived the crash is removed.
    fn reconcile(&self) -> Result<()> {
        self.require_root()?;
        let version = self.version()?;
        let (entries, valid) = self.read_log()?;
        let log = self.root.join(LOG);
        let torn = fs::metadata(&log).is_ok_and(|m| m.len() > valid as u64);
        if torn {
            let file = fs::OpenOptions::new().write(true).open(&log);
            file.and_then(|f| f.set_len(valid as u64).and_then(|()| f.sync_all()))
                .map_err(|_| MemoryError::Io)?;
        }
        let Some(last) = entries.last() else {
            return Ok(());
        };
        let pending = last.version > version;
        if pending {
            self.apply(&last.target, &last.after)?;
        }
        if let Some(id) = last.proposal {
            match self.remove_proposal(id) {
                Ok(()) | Err(MemoryError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        if pending {
            self.write_version(last.version)?;
        }
        // Recovery never trims: a restore in progress still needs its entries.
        Ok(())
    }

    /// Everything a view shows, read in one pass after recovery. Call with the lock held.
    pub(super) fn snapshot_locked(&self) -> Result<Snapshot> {
        self.reconcile()?;
        Ok(Snapshot {
            version: self.version()?,
            brief: self.brief()?,
            lessons: self.lessons()?,
            proposals: self.proposals()?,
            learning: self.learning()?,
            sharing: self.sharing()?,
            history: self.history()?,
            task_history_full: self.task_history_full_locked()?,
        })
    }

    /// Version, brief and lessons read together after recovery, under the lock.
    pub(crate) fn prompt_inputs(&self) -> Result<(u64, Brief, Vec<Lesson>)> {
        let _guard = self.lock()?;
        self.reconcile()?;
        Ok((self.version()?, self.brief()?, self.lessons()?))
    }

    /// Writes `turns/<id>.json` after recovery and keeps the newest `keep` files.
    pub(super) fn write_turn(&self, id: Uuid, body: &[u8], keep: usize) -> Result<()> {
        let _guard = self.lock()?;
        self.reconcile()?;
        let dir = self.root.join("turns");
        private_dir(&dir).map_err(|_| MemoryError::Io)?;
        if dir
            .join(format!("{id}.json"))
            .try_exists()
            .map_err(|_| MemoryError::Io)?
        {
            return Err(MemoryError::Conflict);
        }
        atomic_write(&dir, &format!("{id}.json"), body).map_err(|_| MemoryError::Io)?;
        let mut files: Vec<_> = fs::read_dir(&dir)
            .map_err(|_| MemoryError::Io)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        files.sort();
        let extra = files.len().saturating_sub(keep);
        for (_, path) in files.into_iter().take(extra) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    pub(crate) fn version(&self) -> Result<u64> {
        match fs::read_to_string(self.root.join(VERSION)) {
            Ok(text) => text.trim().parse().map_err(|_| MemoryError::InvalidInput),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(_) => Err(MemoryError::Io),
        }
    }

    pub(crate) fn brief(&self) -> Result<Brief> {
        let brief: Brief = read_json(&self.root.join(BRIEF))?.unwrap_or_default();
        validate_brief(&brief)?;
        Ok(brief)
    }

    pub(crate) fn lessons(&self) -> Result<Vec<Lesson>> {
        let mut lessons: Vec<Lesson> =
            read_dir_json(&self.root.join("lessons"), |l: &Lesson| l.id)?;
        lessons.iter().try_for_each(validate_lesson)?;
        lessons.sort_by_key(|l| (l.created, l.id));
        Ok(lessons)
    }

    pub(crate) fn save_brief(&self, expected: u64, brief: &Brief, actor: Actor) -> Result<u64> {
        let _guard = self.lock()?;
        self.save_brief_locked(expected, brief, actor)
    }

    fn save_brief_locked(&self, expected: u64, brief: &Brief, actor: Actor) -> Result<u64> {
        self.expect(expected)?;
        self.commit(actor, Target::Brief, Some(to_value(brief)?), None, true)
    }

    pub(crate) fn save_lesson(&self, expected: u64, lesson: &Lesson, actor: Actor) -> Result<u64> {
        let _guard = self.lock()?;
        self.save_lesson_locked(expected, lesson, actor)
    }

    fn save_lesson_locked(&self, expected: u64, lesson: &Lesson, actor: Actor) -> Result<u64> {
        self.check_lesson_cap(expected, lesson)?;
        self.check_citations(lesson)?;
        let target = Target::Lesson(lesson.id);
        self.commit(actor, target, Some(to_value(lesson)?), None, true)
    }

    fn check_lesson_cap(&self, expected: u64, lesson: &Lesson) -> Result<()> {
        self.expect(expected)?;
        let existing = self.lessons()?;
        if existing.len() >= MAX_LESSONS && !existing.iter().any(|l| l.id == lesson.id) {
            return Err(MemoryError::TooMany);
        }
        Ok(())
    }

    /// A UUID-shaped evidence entry is exempt from the credential scan only as a real
    /// citation: already on the stored lesson, or naming a task or turn record in this
    /// memory. Call with the lock held.
    fn check_citations(&self, lesson: &Lesson) -> Result<()> {
        let stored: Option<Lesson> = read_json(
            &self
                .root
                .join("lessons")
                .join(format!("{}.json", lesson.id)),
        )?;
        for e in lesson.evidence.iter().filter(|e| is_citation(e)) {
            // Record files are named in lower case; citations compare without case.
            let e = e.to_ascii_lowercase();
            let kept = stored
                .as_ref()
                .is_some_and(|l| l.evidence.iter().any(|x| x.eq_ignore_ascii_case(&e)));
            let recorded = || {
                ["tasks", "turns"].iter().any(|dir| {
                    fs::symlink_metadata(self.root.join(dir).join(format!("{e}.json")))
                        .is_ok_and(|m| m.is_file())
                })
            };
            if !kept && !recorded() {
                return Err(MemoryError::Credential);
            }
        }
        Ok(())
    }

    pub(crate) fn delete_lesson(&self, expected: u64, id: Uuid, actor: Actor) -> Result<u64> {
        let _guard = self.lock()?;
        self.expect(expected)?;
        if self.lesson_value(id)?.is_none() {
            return Err(MemoryError::NotFound);
        }
        self.commit(actor, Target::Lesson(id), None, None, true)
    }

    pub(crate) fn proposals(&self) -> Result<Vec<Proposal>> {
        let mut all: Vec<Proposal> =
            read_dir_json(&self.root.join("proposals"), |p: &Proposal| p.id)?;
        all.iter().try_for_each(check_proposal)?;
        all.sort_by_key(|p| (p.created, p.id));
        Ok(all)
    }

    pub(crate) fn add_proposal(&self, p: &Proposal) -> Result<()> {
        check_proposal(p)?;
        let _guard = self.lock()?;
        self.reconcile()?;
        // An approved proposal's ID is spent: reusing it would confuse recovery.
        if self.read_log()?.0.iter().any(|e| e.proposal == Some(p.id)) {
            return Err(MemoryError::InvalidInput);
        }
        let all = self.proposals()?;
        if all.len() >= MAX_PROPOSALS && !all.iter().any(|q| q.id == p.id) {
            return Err(MemoryError::TooMany);
        }
        write_json(&self.root.join("proposals"), &format!("{}.json", p.id), p)
    }

    /// All or nothing up to the cap: the batch is validated and counted under one lock
    /// before anything is written. A crash while writing can leave some behind, which is
    /// harmless because proposals are only pending suggestions.
    pub(crate) fn add_proposals(&self, batch: &[Proposal]) -> Result<()> {
        let _guard = self.lock()?;
        self.add_proposals_locked(batch)
    }
    fn add_proposals_locked(&self, batch: &[Proposal]) -> Result<()> {
        batch.iter().try_for_each(check_proposal)?;
        self.reconcile()?;
        let spent = self.read_log()?.0;
        if batch
            .iter()
            .any(|p| spent.iter().any(|e| e.proposal == Some(p.id)))
        {
            return Err(MemoryError::InvalidInput);
        }
        let existing = self.proposals()?;
        let new = batch
            .iter()
            .filter(|p| !existing.iter().any(|q| q.id == p.id))
            .count();
        if existing.len() + new > MAX_PROPOSALS {
            return Err(MemoryError::TooMany);
        }
        let dir = self.root.join("proposals");
        batch
            .iter()
            .try_for_each(|p| write_json(&dir, &format!("{}.json", p.id), p))
    }

    pub(crate) fn approve_proposal(
        &self,
        expected: u64,
        id: Uuid,
        edited: Option<ProposedChange>,
    ) -> Result<u64> {
        let _guard = self.lock()?;
        self.reconcile()?;
        // Already approved before an interruption: only the file removal is left.
        if self.read_log()?.0.iter().any(|e| e.proposal == Some(id)) {
            return match self.remove_proposal(id) {
                Ok(()) | Err(MemoryError::NotFound) => self.version(),
                Err(e) => Err(e),
            };
        }
        let proposal = self
            .proposals()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(MemoryError::NotFound)?;
        // Only the stored proposal decides provenance; an edit cannot claim it.
        let shared = matches!(&proposal.change, ProposedChange::Lesson(l) if l.source == LessonSource::Shared);
        let version = match edited.unwrap_or(proposal.change) {
            ProposedChange::Brief { section, text } => {
                let mut brief = self.brief()?;
                brief.sections.insert(section, text);
                self.expect(expected)?;
                self.commit(
                    Actor::Proposal,
                    Target::Brief,
                    Some(to_value(&brief)?),
                    Some(id),
                    true,
                )?
            }
            ProposedChange::Lesson(mut lesson) => {
                lesson.source = if shared {
                    LessonSource::Shared
                } else {
                    LessonSource::Proposal
                };
                self.check_lesson_cap(expected, &lesson)?;
                self.check_citations(&lesson)?;
                let target = Target::Lesson(lesson.id);
                self.commit(
                    Actor::Proposal,
                    target,
                    Some(to_value(&lesson)?),
                    Some(id),
                    true,
                )?
            }
        };
        failpoint("before_unlink")?;
        self.remove_proposal(id)?;
        Ok(version)
    }

    pub(crate) fn dismiss_proposal(&self, id: Uuid) -> Result<()> {
        let _guard = self.lock()?;
        self.reconcile()?;
        self.log_dismissal(id)?;
        self.remove_proposal(id)
    }

    fn remove_proposal(&self, id: Uuid) -> Result<()> {
        let dir = self.root.join("proposals");
        match fs::remove_file(dir.join(format!("{id}.json"))) {
            Ok(()) => sync(&dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                sync(&dir).and(Err(MemoryError::NotFound))
            }
            Err(_) => Err(MemoryError::Io),
        }
    }

    /// `history` under the lock, so a bound store re-checks its binding first.
    pub(crate) fn logged_history(&self) -> Result<Vec<LogEntry>> {
        let _guard = self.lock()?;
        self.reconcile()?;
        self.history()
    }

    /// Newest first.
    pub(crate) fn history(&self) -> Result<Vec<LogEntry>> {
        let mut entries = self.read_log()?.0;
        entries.reverse();
        Ok(entries)
    }

    /// Undoes every change after `to`, newest first, each as a new logged change.
    pub(crate) fn restore(&self, expected: u64, to: u64) -> Result<u64> {
        let _guard = self.lock()?;
        let current = self.expect(expected)?;
        if to > current {
            return Err(MemoryError::InvalidInput);
        }
        if to == current {
            return Ok(current);
        }
        let mut undo: Vec<LogEntry> = self
            .read_log()?
            .0
            .into_iter()
            .filter(|e| e.version > to)
            .collect();
        // The log is contiguous, so the oldest change to undo being present is enough.
        if undo.first().map(|e| e.version) != Some(to + 1) {
            return Err(MemoryError::NotFound);
        }
        undo.reverse();
        let mut version = current;
        // Trimming waits until the end: an interrupted restore can be retried.
        for (i, entry) in undo.into_iter().enumerate() {
            version = self.commit(Actor::Restore, entry.target, entry.before, None, false)?;
            if i == 0 {
                failpoint("after_first_inverse")?;
            }
        }
        self.trim_log()?;
        Ok(version)
    }

    fn expect(&self, expected: u64) -> Result<u64> {
        self.reconcile()?;
        let version = self.version()?;
        if version == expected {
            Ok(version)
        } else {
            Err(MemoryError::Conflict)
        }
    }

    /// Call with the lock held: log first, then the file, then `version`.
    fn commit(
        &self,
        actor: Actor,
        target: Target,
        after: Option<Value>,
        proposal: Option<Uuid>,
        trim: bool,
    ) -> Result<u64> {
        check_value(&target, &after)?;
        let version = self
            .version()?
            .checked_add(1)
            .ok_or(MemoryError::TooLarge)?;
        let before = match target {
            Target::Brief => Some(to_value(&self.brief()?)?),
            Target::Lesson(id) => self.lesson_value(id)?,
        };
        let entry = LogEntry {
            version,
            at: now(),
            actor,
            target,
            before,
            after,
            proposal,
        };
        self.append_log(&entry)?;
        failpoint("after_log")?;
        self.apply(&entry.target, &entry.after)?;
        self.write_version(version)?;
        if trim {
            // The change is committed; a failed trim only leaves the log longer.
            let _ = self.trim_log();
        }
        Ok(version)
    }

    fn apply(&self, target: &Target, after: &Option<Value>) -> Result<()> {
        check_value(target, after)?;
        let (dir, name) = match target {
            Target::Brief => (self.root.clone(), BRIEF.to_owned()),
            Target::Lesson(id) => (self.root.join("lessons"), format!("{id}.json")),
        };
        match after {
            Some(value) => write_json(&dir, &name, value),
            None => match fs::remove_file(dir.join(name)) {
                Ok(()) => sync(&dir),
                // A replay may follow an unlink whose sync never happened.
                Err(e) if e.kind() == io::ErrorKind::NotFound => sync(&dir),
                Err(_) => Err(MemoryError::Io),
            },
        }
    }

    fn lesson_value(&self, id: Uuid) -> Result<Option<Value>> {
        let lesson: Option<Lesson> =
            read_json(&self.root.join("lessons").join(format!("{id}.json")))?;
        lesson
            .map(|l| validate_lesson(&l).and_then(|()| to_value(&l)))
            .transpose()
    }

    fn write_version(&self, version: u64) -> Result<()> {
        atomic_write(&self.root, VERSION, version.to_string().as_bytes())
            .map_err(|_| MemoryError::Io)
    }

    /// Entries plus the byte length of the well-formed prefix: a final line without a
    /// newline is a torn append and is ignored.
    fn read_log(&self) -> Result<(Vec<LogEntry>, usize)> {
        let bytes = match fs::read(self.root.join(LOG)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((vec![], 0)),
            Err(_) => return Err(MemoryError::Io),
        };
        let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let entries = bytes[..end]
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).map_err(|_| MemoryError::InvalidInput))
            .collect::<Result<Vec<LogEntry>>>()?;
        Ok((entries, end))
    }

    fn append_log(&self, entry: &LogEntry) -> Result<()> {
        let (_, valid) = self.read_log()?;
        let mut line = serde_json::to_vec(entry).map_err(|_| MemoryError::Io)?;
        line.push(b'\n');
        let io = |_| MemoryError::Io;
        let created = !self.root.join(LOG).exists();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.root.join(LOG))
            .map_err(io)?;
        // Drop a torn tail from an interrupted append before adding the new line.
        // Not an append-mode handle: Windows refuses to resize those.
        file.set_len(valid as u64).map_err(io)?;
        file.seek(io::SeekFrom::Start(valid as u64)).map_err(io)?;
        file.write_all(&line).map_err(io)?;
        file.sync_all().map_err(io)?;
        if created {
            sync_dir(&self.root).map_err(io)?;
        }
        Ok(())
    }

    /// Drops the oldest entries until the log fits its cap; the newest always stays.
    fn trim_log(&self) -> Result<()> {
        let bytes = match fs::read(self.root.join(LOG)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(MemoryError::Io),
        };
        if bytes.len() as u64 <= self.log_cap {
            return Ok(());
        }
        let lines: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
        let mut total = bytes.len() as u64;
        let mut skip = 0;
        while total > self.log_cap && skip + 1 < lines.len() {
            total -= lines[skip].len() as u64;
            skip += 1;
        }
        atomic_write(&self.root, LOG, &lines[skip..].concat()).map_err(|_| MemoryError::Io)
    }
}

fn sync(dir: &Path) -> Result<()> {
    failpoint("sync")?;
    sync_dir(dir).map_err(|_| MemoryError::Io)
}

/// Both locks over all memory state, released together. Fields drop in order, so the
/// file lock is released before the process mutex.
pub(super) struct MemoryGuard {
    _file: fs::File,
    _process: std::sync::MutexGuard<'static, ()>,
}

/// Takes the process mutex, then an OS lock on `<app_local_data>/memory/.lock`, making
/// `memory/` if needed. Not reentrant: never call while holding a guard.
pub(super) fn guard(app_local_data: &Path) -> Result<MemoryGuard> {
    let process = MEMORY_CHANGES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = app_local_data.join("memory");
    private_dir(&dir).map_err(|_| MemoryError::Io)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))
        .map_err(|_| MemoryError::Io)?;
    file.lock().map_err(|_| MemoryError::Io)?;
    Ok(MemoryGuard {
        _file: file,
        _process: process,
    })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| MemoryError::Io)
}

/// Strictly parses and validates a stored value for its target.
fn check_value(target: &Target, value: &Option<Value>) -> Result<()> {
    let Some(value) = value else { return Ok(()) };
    match target {
        Target::Brief => validate_brief(&from_value(value)?),
        Target::Lesson(id) => {
            let lesson: Lesson = from_value(value)?;
            if lesson.id != *id {
                return Err(MemoryError::InvalidInput);
            }
            validate_lesson(&lesson)
        }
    }
}

fn from_value<T: DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|_| MemoryError::InvalidInput)
}

fn check_proposal(p: &Proposal) -> Result<()> {
    if p.origin.len() > MAX_ORIGIN_BYTES
        || p.flags.len() > MAX_FLAGS
        || p.flags.iter().any(|f| f.len() > MAX_ORIGIN_BYTES)
    {
        return Err(MemoryError::TooLarge);
    }
    match &p.change {
        // Approval validates fully; a pending proposal may hold a flagged credential.
        ProposedChange::Brief { section, text } => validate_brief_shape(&Brief {
            sections: [(*section, text.clone())].into(),
        }),
        ProposedChange::Lesson(l) => validate_lesson_shape(l),
    }
}

/// A missing file reads as `None`; a malformed one is refused.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| MemoryError::InvalidInput),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(MemoryError::Io),
    }
}

fn write_json<T: Serialize + ?Sized>(dir: &Path, name: &str, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| MemoryError::Io)?;
    atomic_write(dir, name, &bytes).map_err(|_| MemoryError::Io)
}

/// Reads every `<id>.json` in `dir`; leftover `.pending-*` temp files are skipped and
/// any other entry, or a file whose content id differs from its name, is refused.
fn read_dir_json<T: DeserializeOwned>(dir: &Path, id_of: impl Fn(&T) -> Uuid) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|_| MemoryError::Io)? {
        let entry = entry.map_err(|_| MemoryError::Io)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or(MemoryError::InvalidInput)?;
        if name.starts_with(".pending-") {
            continue;
        }
        let stem = name
            .strip_suffix(".json")
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(MemoryError::InvalidInput)?;
        let item: T = read_json(&entry.path())?.ok_or(MemoryError::Io)?;
        if id_of(&item) != stem {
            return Err(MemoryError::InvalidInput);
        }
        out.push(item);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::model::{LessonKind, LessonStatus, Scope};
    use MemoryError::*;

    fn lesson(text: &str) -> Lesson {
        Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind: LessonKind::Rule,
            text: text.into(),
            scope: Scope::default(),
            evidence: vec![],
            weight: 0,
            status: LessonStatus::Active,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    fn brief(text: &str) -> Brief {
        Brief {
            sections: [(BriefSection::Purpose, text.into())].into(),
        }
    }

    fn open_at(dir: &Path, id: Uuid) -> Result<MemoryStore> {
        make_root(dir, id);
        MemoryStore::open(dir, id)
    }

    #[test]
    fn a_stale_handle_cannot_recreate_an_erased_memory_and_unknown_ids_are_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let unknown = Uuid::new_v4();
        assert_eq!(
            MemoryStore::open(dir.path(), unknown).err(),
            Some(MemoryError::NotFound)
        );
        assert!(!dir.path().join("memory").exists());

        let id = super::super::identity::create(dir.path(), "A", None, None).unwrap();
        let stale = MemoryStore::open(dir.path(), id).unwrap();
        super::super::identity::unbind_memory(dir.path(), "A", id).unwrap();
        super::super::identity::erase(dir.path(), id).unwrap();
        let root = dir.path().join("memory").join(id.to_string());
        assert!(stale.save_brief(0, &brief("x"), Actor::Developer).is_err());
        assert!(stale
            .save_lesson(0, &lesson("x"), Actor::Developer)
            .is_err());
        assert!(stale
            .add_proposal(&proposal(ProposedChange::Brief {
                section: BriefSection::Purpose,
                text: "x".into()
            }))
            .is_err());
        assert!(!root.exists());
        assert!(MemoryStore::open(dir.path(), id).is_err());
        assert!(!root.exists());
    }

    fn open(dir: &Path) -> MemoryStore {
        open_at(dir, Uuid::new_v4()).unwrap()
    }

    fn proposal(change: ProposedChange) -> Proposal {
        Proposal {
            id: Uuid::new_v4(),
            change,
            origin: "task".into(),
            flags: vec![],
            created: 1,
        }
    }

    #[test]
    fn a_snapshot_matches_the_individual_getters() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_at(dir.path(), Uuid::new_v4()).unwrap();
        store
            .save_brief(0, &brief("Purpose"), Actor::Developer)
            .unwrap();
        let snap = {
            let _guard = guard(dir.path()).unwrap();
            store.snapshot_locked().unwrap()
        };
        assert_eq!(snap.version, store.version().unwrap());
        assert_eq!(snap.brief, store.brief().unwrap());
        assert_eq!(snap.lessons, store.lessons().unwrap());
        assert_eq!(snap.proposals, store.proposals().unwrap());
        assert_eq!(snap.history, store.history().unwrap());
        assert_eq!(snap.version, 1);
    }

    /// Another app instance holding `memory/.lock` (here a second, independent handle)
    /// blocks every change until it lets go.
    #[test]
    fn a_change_waits_for_the_cross_process_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let other = fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("memory").join(LOCK))
            .unwrap();
        other.lock().unwrap();
        let (sent, done) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            sent.send(store.save_brief(0, &brief("A"), Actor::Developer))
                .unwrap();
            store
        });
        let wait = std::time::Duration::from_millis(300);
        assert!(done.recv_timeout(wait).is_err());
        other.unlock().unwrap();
        let long = std::time::Duration::from_secs(30);
        assert_eq!(done.recv_timeout(long).unwrap(), Ok(1));
        assert_eq!(writer.join().unwrap().version(), Ok(1));
    }

    #[test]
    fn saves_lessons_and_brief_and_bumps_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        assert_eq!(store.version(), Ok(0));
        assert_eq!(store.save_brief(0, &brief("A"), Actor::Developer), Ok(1));
        let l = lesson("Use the typed service layer.");
        assert_eq!(store.save_lesson(1, &l, Actor::Developer), Ok(2));
        assert_eq!(store.lessons().unwrap(), vec![l]);
        assert_eq!(store.brief().unwrap(), brief("A"));
        let history = store.history().unwrap();
        assert_eq!(history[0].version, 2);
        assert_eq!(history.len(), 2);
    }

    #[test]
    fn a_stale_version_is_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        store.save_brief(0, &brief("A"), Actor::Developer).unwrap();
        let (first, second) = (lesson("first"), lesson("second"));
        assert_eq!(store.save_lesson(1, &first, Actor::Developer), Ok(2));
        assert_eq!(
            store.save_lesson(1, &second, Actor::Developer),
            Err(Conflict)
        );
        assert_eq!(store.lessons().unwrap(), vec![first]);
        assert_eq!(
            store.delete_lesson(2, Uuid::new_v4(), Actor::Developer),
            Err(NotFound)
        );
    }

    #[test]
    fn a_batch_past_the_proposal_cap_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let batch = |n: usize| -> Vec<Proposal> {
            (0..n)
                .map(|_| {
                    proposal(ProposedChange::Brief {
                        section: BriefSection::Purpose,
                        text: "x".into(),
                    })
                })
                .collect()
        };
        store.add_proposals(&batch(150)).unwrap();
        assert_eq!(store.add_proposals(&batch(51)), Err(TooMany));
        assert_eq!(store.proposals().unwrap().len(), 150);
        store.add_proposals(&batch(50)).unwrap();
        assert_eq!(store.proposals().unwrap().len(), 200);
    }

    #[test]
    fn the_lesson_cap_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let mut seeded = Vec::new();
        for _ in 0..499 {
            let l = lesson("x");
            write_json(&store.root.join("lessons"), &format!("{}.json", l.id), &l).unwrap();
            seeded.push(l);
        }
        store.write_version(499).unwrap();
        let last = lesson("last");
        assert_eq!(store.save_lesson(499, &last, Actor::Import), Ok(500));
        assert_eq!(
            store.save_lesson(500, &lesson("y"), Actor::Import),
            Err(TooMany)
        );
        // Updating an existing lesson is still allowed at the cap.
        assert_eq!(
            store.save_lesson(500, &seeded[0], Actor::Developer),
            Ok(501)
        );
        assert_eq!(store.lessons().unwrap().len(), 500);
    }

    #[test]
    fn restore_brings_back_an_earlier_version_as_a_new_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        store.save_brief(0, &brief("A"), Actor::Developer).unwrap();
        store.save_brief(1, &brief("B"), Actor::Developer).unwrap();
        store
            .save_lesson(2, &lesson("l"), Actor::Developer)
            .unwrap();
        assert_eq!(store.restore(2, 1), Err(Conflict));
        assert_eq!(store.restore(3, 9), Err(InvalidInput));
        let version = store.restore(3, 1).unwrap();
        assert!(version >= 5);
        assert_eq!(store.version(), Ok(version));
        assert_eq!(store.brief().unwrap(), brief("A"));
        assert!(store.lessons().unwrap().is_empty());
        let history = store.history().unwrap();
        assert_eq!(history.len(), 5);
        assert_eq!(
            history.iter().filter(|e| e.actor == Actor::Restore).count(),
            2
        );
    }

    #[test]
    fn approving_a_proposal_saves_it_and_dismissing_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let approved = proposal(ProposedChange::Lesson(lesson("keep")));
        let dismissed = proposal(ProposedChange::Lesson(lesson("drop")));
        let section = proposal(ProposedChange::Brief {
            section: BriefSection::Purpose,
            text: "P".into(),
        });
        for p in [&approved, &dismissed, &section] {
            store.add_proposal(p).unwrap();
        }
        assert_eq!(store.proposals().unwrap().len(), 3);
        assert_eq!(store.approve_proposal(0, approved.id, None), Ok(1));
        store.dismiss_proposal(dismissed.id).unwrap();
        assert_eq!(store.dismiss_proposal(dismissed.id), Err(NotFound));
        assert_eq!(store.approve_proposal(1, section.id, None), Ok(2));
        let lessons = store.lessons().unwrap();
        assert_eq!(lessons.len(), 1);
        assert_eq!(lessons[0].text, "keep");
        assert_eq!(lessons[0].source, LessonSource::Proposal);
        assert_eq!(store.brief().unwrap(), brief("P"));
        assert!(store.proposals().unwrap().is_empty());
        for _ in 0..200 {
            store
                .add_proposal(&proposal(ProposedChange::Lesson(lesson("p"))))
                .unwrap();
        }
        assert_eq!(
            store.add_proposal(&proposal(ProposedChange::Lesson(lesson("p")))),
            Err(TooMany)
        );
    }

    #[test]
    fn an_edited_lesson_cannot_claim_or_drop_shared_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let claimed = [
            LessonSource::Shared,
            LessonSource::Import {
                file: "x.md".into(),
            },
        ];
        for (v, source) in claimed.into_iter().enumerate() {
            let p = proposal(ProposedChange::Lesson(lesson("plain")));
            store.add_proposal(&p).unwrap();
            let mut edited = lesson("edited");
            edited.source = source;
            store
                .approve_proposal(v as u64, p.id, Some(ProposedChange::Lesson(edited.clone())))
                .unwrap();
            let saved = store.lessons().unwrap();
            let saved = saved.iter().find(|l| l.id == edited.id).unwrap();
            assert_eq!(saved.source, LessonSource::Proposal);
        }
        let mut shared = lesson("from a teammate");
        shared.source = LessonSource::Shared;
        let p = proposal(ProposedChange::Lesson(shared));
        store.add_proposal(&p).unwrap();
        let edited = lesson("edited shared");
        store
            .approve_proposal(2, p.id, Some(ProposedChange::Lesson(edited.clone())))
            .unwrap();
        let saved = store.lessons().unwrap();
        let saved = saved.iter().find(|l| l.id == edited.id).unwrap();
        assert_eq!(saved.source, LessonSource::Shared);
    }

    #[test]
    fn the_log_is_trimmed_past_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open_with_log_cap(dir.path(), Uuid::new_v4(), 4096).unwrap();
        let l = lesson(&"a".repeat(500));
        for v in 0..30 {
            store.save_lesson(v, &l, Actor::Developer).unwrap();
        }
        let history = store.history().unwrap();
        assert!(!history.is_empty() && history.len() < 30);
        assert_eq!(history[0].version, 30);
        let len = fs::metadata(store.root.join(LOG)).unwrap().len();
        assert!(len <= 4096);
        assert_eq!(store.restore(30, 1), Err(NotFound));
        assert_eq!(store.version(), Ok(30));
    }

    #[test]
    fn files_are_written_atomically_and_unknown_fields_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let l = lesson("x");
        store.save_lesson(0, &l, Actor::Developer).unwrap();
        store.save_brief(1, &brief("A"), Actor::Developer).unwrap();
        let pending = |root: &Path| {
            fs::read_dir(root)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".pending-"))
        };
        for sub in ["", "lessons", "proposals"] {
            assert!(!pending(&store.root.join(sub)));
        }
        let file = store.root.join("lessons").join(format!("{}.json", l.id));
        let mut value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        value["extra"] = 1.into();
        fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.lessons(), Err(InvalidInput));
        // A file whose id differs from its name is refused, too.
        value.as_object_mut().unwrap().remove("extra");
        value["id"] = Uuid::new_v4().to_string().into();
        fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.lessons(), Err(InvalidInput));
        fs::write(store.root.join(VERSION), "nope").unwrap();
        assert_eq!(store.version(), Err(InvalidInput));
    }

    #[test]
    fn an_interrupted_write_is_finished_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let store = open_at(dir.path(), id).unwrap();
        store.save_brief(0, &brief("A"), Actor::Developer).unwrap();
        let l = lesson("x");
        store.save_lesson(1, &l, Actor::Developer).unwrap();
        fs::remove_file(store.root.join("lessons").join(format!("{}.json", l.id))).unwrap();
        fs::write(store.root.join(VERSION), "1").unwrap();
        // A torn trailing log line is ignored and cleaned up by the next append.
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(store.root.join(LOG))
            .unwrap();
        log.write_all(b"{\"version\":3,").unwrap();
        drop(log);
        let reopened = open_at(dir.path(), id).unwrap();
        assert_eq!(reopened.version(), Ok(2));
        assert_eq!(reopened.lessons().unwrap(), vec![l.clone()]);
        assert_eq!(reopened.history().unwrap().len(), 2);
        assert_eq!(reopened.delete_lesson(2, l.id, Actor::Developer), Ok(3));
        assert_eq!(reopened.history().unwrap().len(), 3);
    }

    #[test]
    fn open_ignores_other_entries_in_the_memory_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("memory")).unwrap();
        fs::write(dir.path().join("memory/bindings.json"), "{}").unwrap();
        let store = open(dir.path());
        assert!(store.lessons().unwrap().is_empty());
        assert!(dir.path().join("memory/bindings.json").is_file());
    }

    fn fail_at(name: &'static str) {
        FAIL_AT.with(|f| f.set(Some(name)));
    }

    #[test]
    fn a_failed_apply_is_finished_before_the_next_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let first = lesson("first");
        fail_at("after_log");
        assert_eq!(store.save_lesson(0, &first, Actor::Developer), Err(Io));
        assert_eq!(store.version(), Ok(0));
        assert_eq!(store.save_brief(1, &brief("A"), Actor::Developer), Ok(2));
        assert_eq!(store.lessons().unwrap(), vec![first]);
        let versions: Vec<u64> = store.history().unwrap().iter().map(|e| e.version).collect();
        assert_eq!(versions, vec![2, 1]);
    }

    #[test]
    fn an_interrupted_restore_can_be_retried_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let store = MemoryStore::open_with_log_cap(dir.path(), id, 4096).unwrap();
        let ls: Vec<Lesson> = (0..5).map(|_| lesson(&"a".repeat(300))).collect();
        for (v, l) in ls.iter().enumerate() {
            store.save_lesson(v as u64, l, Actor::Developer).unwrap();
        }
        let oldest = store.history().unwrap().last().unwrap().version;
        let to = oldest - 1;
        fail_at("after_first_inverse");
        assert_eq!(store.restore(5, to), Err(Io));
        let reopened = MemoryStore::open_with_log_cap(dir.path(), id, 4096).unwrap();
        let current = reopened.version().unwrap();
        assert!(reopened.restore(current, to).is_ok());
        let expected: Vec<Uuid> = ls[..to as usize].iter().map(|l| l.id).collect();
        let mut got: Vec<Uuid> = reopened.lessons().unwrap().iter().map(|l| l.id).collect();
        let mut want = expected;
        got.sort();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn restore_needs_the_entry_after_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open_with_log_cap(dir.path(), Uuid::new_v4(), 4096).unwrap();
        for v in 0..12 {
            store
                .save_lesson(v, &lesson(&"a".repeat(500)), Actor::Developer)
                .unwrap();
        }
        let oldest = store.history().unwrap().last().unwrap().version;
        assert!(oldest > 2);
        assert_eq!(store.restore(12, oldest - 2), Err(NotFound));
        assert_eq!(store.restore(12, 12), Ok(12));
        assert!(store.restore(12, oldest - 1).is_ok());
    }

    #[test]
    fn an_approved_proposal_is_removed_after_a_crash_before_the_unlink() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let store = open_at(dir.path(), id).unwrap();
        let p = proposal(ProposedChange::Lesson(lesson("keep")));
        store.add_proposal(&p).unwrap();
        fail_at("before_unlink");
        assert_eq!(store.approve_proposal(0, p.id, None), Err(Io));
        assert_eq!(store.proposals().unwrap().len(), 1);
        // Approving again is a no-op that removes the file.
        assert_eq!(store.approve_proposal(1, p.id, None), Ok(1));
        assert!(store.proposals().unwrap().is_empty());
        // Reopening after the same crash removes it, too.
        let q = proposal(ProposedChange::Lesson(lesson("again")));
        store.add_proposal(&q).unwrap();
        fail_at("before_unlink");
        assert_eq!(store.approve_proposal(1, q.id, None), Err(Io));
        let reopened = open_at(dir.path(), id).unwrap();
        assert!(reopened.proposals().unwrap().is_empty());
        assert_eq!(reopened.lessons().unwrap().len(), 2);
    }

    #[test]
    fn recovery_leaves_an_over_cap_log_until_the_next_normal_save() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let store = MemoryStore::open_with_log_cap(dir.path(), id, 1 << 20).unwrap();
        for v in 0..20 {
            store
                .save_lesson(v, &lesson(&"a".repeat(500)), Actor::Developer)
                .unwrap();
        }
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(store.root.join(LOG))
            .unwrap();
        log.write_all(b"{\"torn\"").unwrap();
        drop(log);
        let reopened = MemoryStore::open_with_log_cap(dir.path(), id, 4096).unwrap();
        let size = || fs::metadata(reopened.root.join(LOG)).unwrap().len();
        assert!(size() > 4096);
        assert_eq!(reopened.history().unwrap().len(), 20);
        reopened
            .save_lesson(20, &lesson("next"), Actor::Developer)
            .unwrap();
        assert!(size() <= 4096);
        assert_eq!(reopened.history().unwrap()[0].version, 21);
    }

    fn near_cap(dir: &Path, id: Uuid) -> (MemoryStore, Vec<Lesson>, u64) {
        let store = MemoryStore::open_with_log_cap(dir, id, 4096).unwrap();
        let ls: Vec<Lesson> = (0..5).map(|_| lesson(&"a".repeat(300))).collect();
        for (v, l) in ls.iter().enumerate() {
            store.save_lesson(v as u64, l, Actor::Developer).unwrap();
        }
        let to = store.history().unwrap().last().unwrap().version - 1;
        (store, ls, to)
    }

    fn assert_restored(store: &MemoryStore, ls: &[Lesson], to: u64) {
        let mut got: Vec<Uuid> = store.lessons().unwrap().iter().map(|l| l.id).collect();
        let mut want: Vec<Uuid> = ls[..to as usize].iter().map(|l| l.id).collect();
        got.sort();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn a_restore_interrupted_after_an_inverse_append_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let (store, ls, to) = near_cap(dir.path(), id);
        fail_at("after_log");
        assert_eq!(store.restore(5, to), Err(Io));
        let reopened = MemoryStore::open_with_log_cap(dir.path(), id, 4096).unwrap();
        assert_eq!(reopened.version(), Ok(6));
        let current = reopened.version().unwrap();
        assert!(reopened.restore(current, to).is_ok());
        assert_restored(&reopened, &ls, to);
    }

    #[test]
    fn a_restore_with_a_torn_inverse_append_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let (store, ls, to) = near_cap(dir.path(), id);
        fail_at("after_first_inverse");
        assert_eq!(store.restore(5, to), Err(Io));
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(store.root.join(LOG))
            .unwrap();
        log.write_all(b"{\"version\":7,\"at\"").unwrap();
        drop(log);
        let reopened = MemoryStore::open_with_log_cap(dir.path(), id, 4096).unwrap();
        let current = reopened.version().unwrap();
        assert!(reopened.restore(current, to).is_ok());
        assert_restored(&reopened, &ls, to);
    }

    #[test]
    fn replay_syncs_the_directory_before_publishing_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let l = lesson("x");
        store.save_lesson(0, &l, Actor::Developer).unwrap();
        fail_at("sync");
        assert_eq!(store.delete_lesson(1, l.id, Actor::Developer), Err(Io));
        assert!(store.lessons().unwrap().is_empty());
        assert_eq!(store.version(), Ok(1));
        // The file is already gone, but replay must still sync before the version moves.
        fail_at("sync");
        assert_eq!(store.save_brief(2, &brief("A"), Actor::Developer), Err(Io));
        assert_eq!(store.version(), Ok(1));
        assert_eq!(store.save_brief(2, &brief("A"), Actor::Developer), Ok(3));
    }

    #[test]
    fn an_approved_proposal_id_cannot_be_reused() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let p = proposal(ProposedChange::Lesson(lesson("keep")));
        store.add_proposal(&p).unwrap();
        store.approve_proposal(0, p.id, None).unwrap();
        let reuse = Proposal {
            change: ProposedChange::Lesson(lesson("again")),
            ..p.clone()
        };
        assert_eq!(store.add_proposal(&reuse), Err(InvalidInput));
        store.save_brief(1, &brief("A"), Actor::Developer).unwrap();
        assert_eq!(store.add_proposal(&reuse), Err(InvalidInput));
    }

    #[test]
    fn a_version_at_the_maximum_is_refused_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        fs::write(store.root.join(VERSION), u64::MAX.to_string()).unwrap();
        assert_eq!(
            store.save_brief(u64::MAX, &brief("A"), Actor::Developer),
            Err(TooLarge)
        );
    }

    #[test]
    fn proposals_with_unknown_nested_fields_fail_to_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let p = proposal(ProposedChange::Brief {
            section: BriefSection::Purpose,
            text: "P".into(),
        });
        store.add_proposal(&p).unwrap();
        let file = store.root.join("proposals").join(format!("{}.json", p.id));
        let mut value: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        value["change"]["brief"]["extra"] = 1.into();
        fs::write(&file, value.to_string()).unwrap();
        assert_eq!(store.proposals(), Err(InvalidInput));
    }
}
