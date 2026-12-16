use super::{
    directory_at, file, valid_component, Registry, Result, WorkspaceError, MAX_TEXT_BYTES,
};
use cap_std::fs::Dir;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub(super) const MAX_QUERY_BYTES: usize = 256;
pub(super) const MAX_ENTRIES: usize = 50_000;
pub(super) const MAX_SCAN_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const MAX_DEPTH: usize = 32;
const MAX_MATCHES: usize = 500;
pub(super) const MAX_DURATION: Duration = Duration::from_secs(10);
const IGNORED: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    "coverage",
    ".cache",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchOptions {
    query: String,
    case_sensitive: bool,
    whole_word: bool,
    filename_filter: Option<String>,
}

impl SearchOptions {
    pub(crate) fn literal(query: String) -> Self {
        Self {
            query,
            case_sensitive: false,
            whole_word: false,
            filename_filter: None,
        }
    }
}

struct Query {
    pattern: Regex,
    whole_word: bool,
    filename_filter: Option<String>,
}

impl Query {
    fn new(options: SearchOptions) -> Result<Self> {
        if options.query.trim().is_empty()
            || options.query.len() > MAX_QUERY_BYTES
            || options.query.contains(['\r', '\n', '\0'])
        {
            return Err(WorkspaceError::InvalidSearch);
        }
        let filename_filter = options.filename_filter.as_deref().map(str::trim);
        if filename_filter.is_some_and(|name| {
            !name.is_empty()
                && (!valid_component(name)
                    || name.len() > MAX_QUERY_BYTES
                    || name.chars().any(char::is_control))
        }) {
            return Err(WorkspaceError::InvalidSearch);
        }
        let pattern = RegexBuilder::new(&regex::escape(&options.query))
            .case_insensitive(!options.case_sensitive)
            .build()
            .map_err(|_| WorkspaceError::InvalidSearch)?;
        Ok(Self {
            pattern,
            whole_word: options.whole_word,
            filename_filter: filename_filter
                .filter(|name| !name.is_empty())
                .map(str::to_lowercase),
        })
    }
}

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub(crate) files: Vec<SearchFile>,
    truncated: bool,
    skipped_files: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchFile {
    pub(crate) relative_path: String,
    pub(crate) matches: Vec<SearchMatch>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchMatch {
    pub(crate) line: usize,
    column: usize,
    before: String,
    text: String,
    after: String,
}

pub(super) struct SearchJob {
    id: String,
    cancelled: Arc<AtomicBool>,
    query: Option<Query>,
}

pub struct SearchTask {
    root: Dir,
    query: Query,
    cancelled: Arc<AtomicBool>,
}

impl Registry {
    pub fn begin_search(
        &mut self,
        owner: &str,
        workspace_id: &str,
        options: SearchOptions,
    ) -> Result<String> {
        self.authorize(owner, workspace_id)?;
        if self.search.as_ref().is_some_and(|job| job.query.is_none()) {
            return Err(WorkspaceError::SearchBusy);
        }
        let query = Query::new(options)?;
        let id = uuid::Uuid::new_v4().to_string();
        self.search = Some(SearchJob {
            id: id.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            query: Some(query),
        });
        Ok(id)
    }

    pub fn claim_search(
        &mut self,
        owner: &str,
        workspace_id: &str,
        id: &str,
    ) -> Result<SearchTask> {
        let root = self.authorize(owner, workspace_id)?.try_clone()?;
        let job = self
            .search
            .as_mut()
            .filter(|job| job.id == id)
            .ok_or(WorkspaceError::SearchCancelled)?;
        let query = job.query.take().ok_or(WorkspaceError::SearchBusy)?;
        Ok(SearchTask {
            root,
            query,
            cancelled: Arc::clone(&job.cancelled),
        })
    }

    pub fn cancel_search(&mut self, owner: &str, workspace_id: &str, id: &str) -> Result<()> {
        self.authorize(owner, workspace_id)?;
        if self.search.as_ref().is_some_and(|job| job.id == id) {
            self.revoke_search();
        }
        Ok(())
    }

    pub(super) fn revoke_search(&mut self) {
        if let Some(job) = &self.search {
            if job.query.is_some() {
                self.search = None;
            } else {
                job.cancelled.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn finish_search(&mut self, owner: &str, workspace_id: &str, id: &str) -> Result<()> {
        let job = self
            .search
            .take_if(|job| job.id == id)
            .ok_or(WorkspaceError::SearchCancelled)?;
        if job.cancelled.load(Ordering::Relaxed) {
            return Err(WorkspaceError::SearchCancelled);
        }
        self.authorize(owner, workspace_id)?;
        Ok(())
    }
}

impl SearchTask {
    pub fn run(self) -> Result<SearchResponse> {
        let mut scan = Scan {
            task: &self,
            response: SearchResponse::default(),
            deadline: Instant::now() + MAX_DURATION,
            bytes: 0,
            entries: 0,
            matches: 0,
        };
        scan.visit(&mut Vec::new())?;
        scan.finished()?;
        scan.response
            .files
            .sort_unstable_by(|left, right| left.relative_path.cmp(&right.relative_path));
        Ok(scan.response)
    }
}

struct Scan<'a> {
    task: &'a SearchTask,
    response: SearchResponse,
    deadline: Instant,
    bytes: u64,
    entries: usize,
    matches: usize,
}

impl Scan<'_> {
    fn finished(&mut self) -> Result<bool> {
        if self.task.cancelled.load(Ordering::Relaxed) {
            return Err(WorkspaceError::SearchCancelled);
        }
        if self.matches >= MAX_MATCHES || Instant::now() >= self.deadline {
            self.response.truncated = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn traversal_finished(&mut self) -> Result<bool> {
        if self.finished()? {
            return Ok(true);
        }
        if self.entries >= MAX_ENTRIES || self.bytes > MAX_SCAN_BYTES - MAX_TEXT_BYTES - 1 {
            self.response.truncated = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn visit(&mut self, parents: &mut Vec<String>) -> Result<()> {
        Walk::visit(self, &self.task.root, parents)
    }

    fn scan_file(&mut self, directory: &Dir, parents: &[String], name: &str) -> Result<()> {
        if self
            .task
            .query
            .filename_filter
            .as_ref()
            .is_some_and(|filter| !name.to_lowercase().contains(filter))
        {
            return Ok(());
        }
        let snapshot = match read_reachable(
            &self.task.root,
            directory,
            parents,
            name,
            MAX_TEXT_BYTES,
            &mut self.bytes,
        ) {
            Ok(snapshot) => snapshot,
            Err(_) => {
                self.response.skipped_files += 1;
                return Ok(());
            }
        };
        let content = snapshot
            .content
            .strip_prefix('\u{feff}')
            .unwrap_or(&snapshot.content);
        let lines = content
            .split('\n')
            .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'));
        let mut matches = Vec::new();
        for (index, line) in lines.enumerate() {
            if self.finished()? {
                break;
            }
            let mut offset = 0;
            let mut previous = 0;
            let mut column = 1;
            while let Some(found) = self.task.query.pattern.find_at(line, offset) {
                if self.finished()? {
                    break;
                }
                let start = found.start();
                let end = found.end();
                if self.task.query.whole_word && !word_boundaries(line, start, end) {
                    offset = start + line[start..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                column += line[previous..start].encode_utf16().count();
                previous = start;
                offset = end;
                matches.push(SearchMatch {
                    line: index + 1,
                    column,
                    before: context(&line[..start], true),
                    text: found.as_str().to_owned(),
                    after: context(&line[end..], false),
                });
                self.matches += 1;
            }
        }
        if !matches.is_empty() {
            let mut path = parents.join("/");
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
            self.response.files.push(SearchFile {
                relative_path: path,
                matches,
            });
        }
        Ok(())
    }
}

impl Walk for Scan<'_> {
    fn stop(&mut self) -> Result<bool> {
        self.traversal_finished()
    }

    fn count_entry(&mut self) {
        self.entries += 1;
    }

    fn skipped(&mut self) {
        self.response.skipped_files += 1;
    }

    fn truncate(&mut self) {
        self.response.truncated = true;
    }

    fn file(&mut self, _: &Dir, directory: &Dir, parents: &[String], name: &str) -> Result<()> {
        self.scan_file(directory, parents, name)
    }
}

pub(super) fn visible_component(name: &str) -> bool {
    valid_component(name) && !name.starts_with(".turing-save-")
}

pub(crate) fn ignored_directory(name: &str) -> bool {
    IGNORED
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

pub(super) trait Walk {
    fn descend(&self, _name: &str) -> bool {
        true
    }
    fn stop(&mut self) -> Result<bool>;
    fn count_entry(&mut self);
    fn skipped(&mut self);
    fn truncate(&mut self);
    /// A name that is not UTF-8, which no workspace path can name.
    fn unnamed(&mut self) {}
    fn file(&mut self, root: &Dir, directory: &Dir, parents: &[String], name: &str) -> Result<()>;

    fn visit(&mut self, root: &Dir, parents: &mut Vec<String>) -> Result<()> {
        if self.stop()? {
            return Ok(());
        }
        let components = parents.iter().map(String::as_str).collect::<Vec<_>>();
        let entries = directory_at(root, &components).and_then(|dir| {
            let entries = dir.entries()?;
            Ok((dir, entries))
        });
        let (directory, entries) = match entries {
            Ok(opened) => opened,
            Err(error) if parents.is_empty() => return Err(error),
            Err(_) => {
                self.skipped();
                return Ok(());
            }
        };
        for entry in entries {
            if self.stop()? {
                break;
            }
            self.count_entry();
            let Ok(entry) = entry else {
                self.skipped();
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                self.unnamed();
                continue;
            };
            if !visible_component(&name) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if ignored_directory(&name) || !self.descend(&name) {
                        continue;
                    }
                    if parents.len() >= MAX_DEPTH {
                        self.truncate();
                        continue;
                    }
                    parents.push(name);
                    self.visit(root, parents)?;
                    parents.pop();
                }
                Ok(kind) if kind.is_file() => self.file(root, &directory, parents, &name)?,
                Ok(_) => {}
                Err(_) => self.skipped(),
            }
        }
        Ok(())
    }
}

pub(super) fn read_reachable(
    root: &Dir,
    directory: &Dir,
    parents: &[String],
    name: &str,
    max_bytes: u64,
    bytes: &mut u64,
) -> Result<file::Snapshot> {
    let components = parents.iter().map(String::as_str).collect::<Vec<_>>();
    let reachable = || -> Result<bool> {
        Ok(file::same_file(
            &directory.dir_metadata()?,
            &directory_at(root, &components)?.dir_metadata()?,
        ))
    };
    // Re-resolve the parent on both sides of the read to reject relocated directories.
    if !reachable()? || super::is_workspace_link(&directory.symlink_metadata(name)?) {
        return Err(WorkspaceError::OutsideWorkspace);
    }
    let snapshot = file::read_snapshot_metered(directory, name, false, max_bytes, bytes)?;
    if !reachable()? {
        return Err(WorkspaceError::OutsideWorkspace);
    }
    Ok(snapshot)
}

fn word_boundaries(line: &str, start: usize, end: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    !line[..start].chars().next_back().is_some_and(word)
        && !line[end..].chars().next().is_some_and(word)
}

fn context(text: &str, before: bool) -> String {
    const CONTEXT_CHARS: usize = 48;
    if before {
        text.char_indices().rev().nth(CONTEXT_CHARS).map_or_else(
            || text.to_owned(),
            |(index, ch)| format!("…{}", &text[index + ch.len_utf8()..]),
        )
    } else {
        text.char_indices().nth(CONTEXT_CHARS).map_or_else(
            || text.to_owned(),
            |(index, _)| format!("{}…", &text[..index]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn options(query: &str) -> SearchOptions {
        SearchOptions {
            query: query.into(),
            case_sensitive: false,
            whole_word: false,
            filename_filter: None,
        }
    }

    fn approved() -> (TempDir, Registry, String) {
        let folder = tempfile::tempdir().unwrap();
        let mut registry = Registry::default();
        let id = registry.register("main", folder.path()).unwrap().id;
        (folder, registry, id)
    }

    fn search(registry: &mut Registry, id: &str, query: SearchOptions) -> SearchResponse {
        let job = registry.begin_search("main", id, query).unwrap();
        let task = registry.claim_search("main", id, &job).unwrap();
        let results = task.run().unwrap();
        registry.finish_search("main", id, &job).unwrap();
        results
    }

    #[test]
    fn agent_scans_report_whether_they_covered_the_workspace() {
        let scan = |folder: &TempDir| {
            let dir = Dir::open_ambient_dir(folder.path(), cap_std::ambient_authority()).unwrap();
            agent_fingerprints(&dir).unwrap()
        };
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("a.txt"), "a").unwrap();
        // Expected skips leave the scan complete.
        for ignored in [".git", "node_modules", "target"] {
            fs::create_dir(folder.path().join(ignored)).unwrap();
            fs::write(folder.path().join(ignored).join("x"), "x").unwrap();
        }
        let full = scan(&folder);
        assert!(full.complete);
        assert_eq!(full.files.keys().collect::<Vec<_>>(), ["a.txt"]);

        fs::write(folder.path().join("b.txt"), "b").unwrap();
        ENTRY_LIMIT.with(|limit| limit.set(1));
        let capped = scan(&folder);
        ENTRY_LIMIT.with(|limit| limit.set(MAX_ENTRIES));
        assert!(!capped.complete);

        let deep = (0..=MAX_DEPTH).fold(folder.path().to_path_buf(), |p, i| p.join(i.to_string()));
        fs::create_dir_all(&deep).unwrap();
        assert!(!scan(&folder).complete);
        fs::remove_dir_all(folder.path().join("0")).unwrap();
        assert!(scan(&folder).complete);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = folder.path().join("locked");
            fs::create_dir(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let partial = scan(&folder);
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(!partial.complete);
        }
    }

    #[test]
    fn requires_current_workspace_and_caller_for_begin_run_and_cancel() {
        let (folder, mut registry, id) = approved();
        assert_eq!(
            registry.begin_search("other", &id, options("needle")),
            Err(WorkspaceError::PermissionDenied)
        );
        assert_eq!(
            registry.begin_search("main", "wrong", options("needle")),
            Err(WorkspaceError::PermissionDenied)
        );
        let job = registry
            .begin_search("main", &id, options("needle"))
            .unwrap();
        assert!(matches!(
            registry.claim_search("other", &id, &job),
            Err(WorkspaceError::PermissionDenied)
        ));
        assert_eq!(
            registry.cancel_search("main", "wrong", &job),
            Err(WorkspaceError::PermissionDenied)
        );
        let task = registry.claim_search("main", &id, &job).unwrap();
        registry.register("main", folder.path()).unwrap();
        assert!(matches!(task.run(), Err(WorkspaceError::SearchCancelled)));
        assert_eq!(
            registry.finish_search("main", &id, &job),
            Err(WorkspaceError::SearchCancelled)
        );
        assert_eq!(
            registry.begin_search("main", &id, options("needle")),
            Err(WorkspaceError::PermissionDenied)
        );
    }

    #[test]
    fn rejects_path_syntax_in_filename_filter() {
        let (_, mut registry, id) = approved();
        for name in [
            "..",
            "../file",
            "/tmp/file",
            "C:\\test",
            "foo:stream",
            "./file",
        ] {
            let mut query = options("needle");
            query.filename_filter = Some(name.into());
            assert_eq!(
                registry.begin_search("main", &id, query),
                Err(WorkspaceError::InvalidSearch)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_file_or_directory_symlinks() {
        let (folder, mut registry, id) = approved();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "needle").unwrap();
        std::os::unix::fs::symlink(outside.path(), folder.path().join("other")).unwrap();
        std::os::unix::fs::symlink(secret, folder.path().join("linked.txt")).unwrap();
        assert!(search(&mut registry, &id, options("needle"))
            .files
            .is_empty());
    }

    #[test]
    fn cancellation_revokes_pending_and_running_jobs() {
        let (_, mut registry, id) = approved();
        let pending = registry
            .begin_search("main", &id, options("needle"))
            .unwrap();
        registry.cancel_search("main", &id, &pending).unwrap();
        assert!(matches!(
            registry.claim_search("main", &id, &pending),
            Err(WorkspaceError::SearchCancelled)
        ));

        let running = registry
            .begin_search("main", &id, options("needle"))
            .unwrap();
        let task = registry.claim_search("main", &id, &running).unwrap();
        assert!(matches!(
            registry.claim_search("main", &id, &running),
            Err(WorkspaceError::SearchBusy)
        ));
        registry.cancel_search("main", &id, &running).unwrap();
        assert_eq!(
            registry.begin_search("main", &id, options("needle")),
            Err(WorkspaceError::SearchBusy)
        );
        assert!(matches!(task.run(), Err(WorkspaceError::SearchCancelled)));
        assert_eq!(
            registry.finish_search("main", &id, &running),
            Err(WorkspaceError::SearchCancelled)
        );
        assert!(search(&mut registry, &id, options("needle"))
            .files
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn suppresses_a_result_if_a_parent_handle_has_been_replaced() {
        let (folder, mut registry, id) = approved();
        fs::create_dir(folder.path().join("nested")).unwrap();
        fs::write(folder.path().join("nested/a.txt"), "needle").unwrap();
        let job = registry
            .begin_search("main", &id, options("needle"))
            .unwrap();
        let task = registry.claim_search("main", &id, &job).unwrap();
        let original = directory_at(&task.root, &["nested"]).unwrap();
        fs::rename(folder.path().join("nested"), folder.path().join("old")).unwrap();
        fs::create_dir(folder.path().join("nested")).unwrap();
        let mut scan = Scan {
            task: &task,
            response: SearchResponse::default(),
            entries: 0,
            bytes: 0,
            matches: 0,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        scan.scan_file(&original, &["nested".into()], "a.txt")
            .unwrap();
        assert!(scan.response.files.is_empty());
        assert_eq!(scan.response.skipped_files, 1);
    }

    #[test]
    fn matches_literals_with_unicode_columns_and_applies_options_and_exclusions() {
        let (folder, mut registry, id) = approved();
        for dir in ["src", "node_modules", ".git", "dist"] {
            fs::create_dir(folder.path().join(dir)).unwrap();
            fs::write(
                folder.path().join(dir).join("main.TS"),
                "\u{feff}🙂 Café CAFÉ café2 _café\r\nnext\rcafé cafe .*[",
            )
            .unwrap();
        }
        fs::write(folder.path().join("notes.md"), "café").unwrap();
        fs::write(folder.path().join("binary.ts"), b"caf\0").unwrap();
        let too_large = fs::File::create(folder.path().join("huge.ts")).unwrap();
        too_large.set_len(MAX_TEXT_BYTES + 1).unwrap();
        let query = SearchOptions {
            whole_word: true,
            filename_filter: Some(".ts".into()),
            ..options("café")
        };
        let results = search(&mut registry, &id, query);
        assert_eq!(results.files.len(), 1);
        assert_eq!(results.skipped_files, 2);
        let file = &results.files[0];
        assert_eq!(file.relative_path, "src/main.TS");
        assert_eq!(
            file.matches
                .iter()
                .map(|hit| (hit.line, hit.column, hit.text.as_str()))
                .collect::<Vec<_>>(),
            [(1, 4, "Café"), (1, 9, "CAFÉ"), (3, 1, "café")]
        );
        let case = search(
            &mut registry,
            &id,
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..options("CAFÉ")
            },
        );
        assert_eq!(case.files[0].matches.len(), 1);
        assert_eq!(
            search(&mut registry, &id, options(".*[")).files[0]
                .matches
                .len(),
            1
        );
    }

    #[test]
    fn bounds_results_snippets_and_scan_budget() {
        let (folder, mut registry, id) = approved();
        let line = format!("{}needle{}\n", "x".repeat(100), "x".repeat(100));
        fs::write(folder.path().join("many.txt"), line.repeat(MAX_MATCHES + 1)).unwrap();
        let results = search(&mut registry, &id, options("needle"));
        assert!(results.truncated);
        assert_eq!(results.files[0].matches.len(), MAX_MATCHES);
        assert_eq!(results.files[0].matches[0].before.chars().count(), 49);
        assert_eq!(results.files[0].matches[0].after.chars().count(), 49);

        let job = registry
            .begin_search("main", &id, options("needle"))
            .unwrap();
        let task = registry.claim_search("main", &id, &job).unwrap();
        let mut scan = Scan {
            task: &task,
            response: SearchResponse::default(),
            entries: MAX_ENTRIES,
            bytes: 0,
            matches: 0,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        scan.visit(&mut Vec::new()).unwrap();
        assert!(scan.response.truncated);
        assert!(scan.response.files.is_empty());
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::contract_fixtures as fixture;

    #[test]
    fn search_response_matches_contract() {
        fixture::assert_payload(
            "SearchResponse",
            0,
            &SearchResponse {
                files: vec![SearchFile {
                    relative_path: "src/ünï.rs".into(),
                    matches: vec![SearchMatch {
                        line: 3,
                        column: 5,
                        before: "let ".into(),
                        text: "café".into(),
                        after: " = 1;".into(),
                    }],
                }],
                truncated: false,
                skipped_files: 2,
            },
        );
        fixture::assert_payload(
            "SearchResponse",
            1,
            &SearchResponse {
                files: Vec::new(),
                truncated: true,
                skipped_files: 0,
            },
        );
        fixture::assert_case_count("SearchResponse", 2);
    }
}

impl Registry {
    pub(crate) fn agent_search(
        &self,
        owner: &str,
        id: &str,
        options: SearchOptions,
    ) -> Result<SearchTask> {
        self.language_root(owner, id)?;
        Ok(SearchTask {
            root: self.authorize(owner, id)?.try_clone()?,
            query: Query::new(options)?,
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }
}

pub(crate) type FileFingerprints =
    std::collections::BTreeMap<String, (u64, cap_std::time::SystemTime)>;

/// A bounded fingerprint scan, and whether it saw every file it was meant to.
pub(crate) struct AgentScan {
    pub files: FileFingerprints,
    pub complete: bool,
}

#[cfg(test)]
thread_local! {
    /// Lets a test lower the entry cap for scans on its own thread.
    pub(crate) static ENTRY_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_ENTRIES) };
}

#[cfg(test)]
fn entry_limit() -> usize {
    ENTRY_LIMIT.with(std::cell::Cell::get)
}

#[cfg(not(test))]
fn entry_limit() -> usize {
    MAX_ENTRIES
}

/// `(len, mtime)` of every visible workspace file outside ignored directories.
/// Expected skips leave the scan complete: hidden names, ignored directories such as
/// `.git`, `node_modules` and `target`, workspace links, and entries that are neither
/// files nor directories (symlinks are never followed). Reaching the entry or depth cap,
/// an unreadable directory or entry, a non-UTF-8 name or a metadata failure does not.
pub(crate) fn agent_fingerprints(root: &Dir) -> Result<AgentScan> {
    struct Fingerprint {
        entries: usize,
        limit: usize,
        files: FileFingerprints,
        complete: bool,
    }

    impl Walk for Fingerprint {
        fn stop(&mut self) -> Result<bool> {
            // Only asked when another entry or directory remains to be scanned.
            let stop = self.entries >= self.limit;
            self.complete &= !stop;
            Ok(stop)
        }

        fn count_entry(&mut self) {
            self.entries += 1;
        }

        fn skipped(&mut self) {
            self.complete = false;
        }

        fn truncate(&mut self) {
            self.complete = false;
        }

        fn unnamed(&mut self) {
            self.complete = false;
        }

        fn file(&mut self, _: &Dir, dir: &Dir, parents: &[String], name: &str) -> Result<()> {
            let Ok(metadata) = dir.symlink_metadata(name) else {
                self.complete = false;
                return Ok(());
            };
            if metadata.is_file() && !super::is_workspace_link(&metadata) {
                let path = parents
                    .iter()
                    .map(String::as_str)
                    .chain([name])
                    .collect::<Vec<_>>()
                    .join("/");
                match metadata.modified() {
                    Ok(modified) => {
                        self.files.insert(path, (metadata.len(), modified));
                    }
                    Err(_) => self.complete = false,
                }
            }
            Ok(())
        }
    }

    let mut scan = Fingerprint {
        entries: 0,
        limit: entry_limit(),
        files: FileFingerprints::new(),
        complete: true,
    };
    scan.visit(root, &mut Vec::new())?;
    Ok(AgentScan {
        files: scan.files,
        complete: scan.complete,
    })
}
