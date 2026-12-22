//! Measurement reports, kept locally under the project memory. They are never uploaded.
#![allow(dead_code)] // the report commands (Task 6) are the first readers
use super::*;
use crate::memory::measure::report::{Report, ReportHeader};

const KEEP: usize = 20;
const REPORT_LIMIT: usize = 256 * 1024;

/// A file holds the header first so a listing never needs the per-task detail.
#[derive(Serialize)]
struct Stored<'a> {
    header: ReportHeader,
    report: &'a Report,
}

#[derive(Deserialize)]
struct StoredHeader {
    header: ReportHeader,
}

#[derive(Deserialize)]
struct StoredReport {
    report: Report,
}

fn is_report(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "json")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| Uuid::parse_str(s).is_ok())
}

impl MemoryStore {
    pub(crate) fn save_report(&self, report: &Report) -> Result<()> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let dir = self.root.join("measurements");
        private_dir(&dir).map_err(|_| MemoryError::Io)?;
        let encode = |r: &Report| {
            serde_json::to_vec(&Stored {
                header: r.header(),
                report: r,
            })
            .map_err(|_| MemoryError::InvalidInput)
        };
        let mut bytes = encode(report)?;
        if bytes.len() > REPORT_LIMIT {
            let mut slim = report.clone();
            slim.drop_runs();
            bytes = encode(&slim)?;
            if bytes.len() > REPORT_LIMIT {
                return Err(MemoryError::TooLarge);
            }
        }
        let name = format!("{}.json", report.id);
        atomic_write(&dir, &name, &bytes).map_err(|_| MemoryError::Io)?;
        // The report just written always stays; the newest others fill the rest.
        let others = self
            .report_files(&dir)?
            .into_iter()
            .filter(|(_, p)| p.file_name().is_none_or(|n| n != name.as_str()));
        for (_, path) in others.skip(KEEP - 1) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    /// Newest first. A file that does not parse is skipped.
    fn report_files(&self, dir: &Path) -> Result<Vec<(ReportHeader, PathBuf)>> {
        if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).map_err(|_| MemoryError::Io)? {
            let item = entry.map_err(|_| MemoryError::Io)?;
            let path = item.path();
            let small = item
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= REPORT_LIMIT as u64);
            if !small || !is_report(&path) {
                continue;
            }
            if let Ok(Some(StoredHeader { header })) = read_json(&path) {
                out.push((header, path));
            }
        }
        out.sort_by_key(|f| std::cmp::Reverse((f.0.at, f.0.id)));
        Ok(out)
    }

    pub(crate) fn reports(&self) -> Result<Vec<ReportHeader>> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let files = self.report_files(&self.root.join("measurements"))?;
        Ok(files.into_iter().map(|(h, _)| h).collect())
    }

    pub(crate) fn report(&self, id: Uuid) -> Result<Report> {
        let _lock = self.lock()?;
        self.reconcile()?;
        let path = self.root.join("measurements").join(format!("{id}.json"));
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= REPORT_LIMIT as u64)
        {
            return Err(MemoryError::NotFound);
        }
        let stored: StoredReport = read_json(&path)?.ok_or(MemoryError::NotFound)?;
        (stored.report.id == id)
            .then_some(stored.report)
            .ok_or(MemoryError::InvalidInput)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::measure::report::{RunView, Summary, TaskResult};
    use crate::{agent::Verification, memory::measure::run::Match};

    fn report(at: u64, tasks: Vec<TaskResult>) -> Report {
        Report {
            id: Uuid::new_v4(),
            at,
            model: "m".into(),
            cloud: false,
            memory_version: 1,
            network: "environment-level only".into(),
            sandboxed: "all".into(),
            stopped: false,
            runs_dropped: false,
            summary: Summary::of(&tasks),
            tasks,
        }
    }

    fn store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = MemoryStore::open_new(dir.path(), Uuid::new_v4()).unwrap();
        (dir, s)
    }

    #[test]
    fn reports_keep_newest_twenty() {
        let (_d, s) = store();
        let all: Vec<_> = (1..=22).map(|at| report(at, vec![])).collect();
        for r in &all {
            s.save_report(r).unwrap();
        }
        let headers = s.reports().unwrap();
        assert_eq!(headers.len(), 20);
        assert_eq!(headers[0].at, 22);
        assert_eq!(headers[19].at, 3);
        assert_eq!(s.report(all[21].id).unwrap(), all[21]);
        assert_eq!(s.report(all[0].id), Err(MemoryError::NotFound));
    }

    #[test]
    fn an_oversized_report_drops_run_detail_and_keeps_the_summary() {
        let (_d, s) = store();
        let run = RunView {
            matched: Match::No,
            verification: Verification::Passed,
            tokens: 1,
            input_tokens: 1,
            output_tokens: 0,
            sandboxed: None,
        };
        let task = TaskResult {
            id: Uuid::new_v4(),
            request: "r".into(),
            inconclusive: None,
            on: vec![run.clone(); 3],
            off: vec![run; 3],
            on_rate: Some(0.0),
            off_rate: Some(0.0),
            corrections_avoided: 0,
        };
        let r = report(1, vec![task; 700]);
        s.save_report(&r).unwrap();
        let back = s.report(r.id).unwrap();
        assert!(back.tasks.iter().all(|t| t.on.is_empty()));
        assert!(back.runs_dropped);
        assert_eq!(back.summary, r.summary);
    }

    #[test]
    fn the_report_just_saved_survives_pruning_when_times_tie() {
        let (_d, s) = store();
        let all: Vec<_> = (0..21).map(|_| report(5, vec![])).collect();
        for r in &all {
            s.save_report(r).unwrap();
            assert!(s.report(r.id).is_ok());
        }
        assert_eq!(s.reports().unwrap().len(), 20);
        assert!(s.report(all[20].id).is_ok());
    }

    #[test]
    fn a_stopped_report_round_trips() {
        let (_d, s) = store();
        let mut r = report(1, vec![]);
        r.stopped = true;
        s.save_report(&r).unwrap();
        assert_eq!(s.report(r.id).unwrap(), r);
        assert!(s.reports().unwrap()[0].stopped);
    }

    #[test]
    fn unreadable_files_are_skipped() {
        let (_d, s) = store();
        let r = report(1, vec![]);
        s.save_report(&r).unwrap();
        let dir = s.root.join("measurements");
        fs::write(dir.join(format!("{}.json", Uuid::new_v4())), b"nope").unwrap();
        assert_eq!(s.reports().unwrap().len(), 1);
    }
}
