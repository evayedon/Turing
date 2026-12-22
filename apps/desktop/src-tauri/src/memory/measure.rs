//! Replays past Agent tasks to measure what memory changes.
mod copy;
pub(crate) mod report;
pub(crate) mod run;

use super::{store::learning::Evidence, store::MemoryStore, MemoryError, ReplayMemory};
use crate::agent::{model::Endpoint, task::start::Start, CloudScope};
pub(crate) use copy::clear_leftovers;
use copy::{sweep, CopyError};
pub(crate) use report::REPEATS;
use report::{sandbox_summary, Done, Report, Summary, TaskResult};
use run::{replay_once, RunResult, RunSpec};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, MemoryError>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Candidate {
    pub id: Uuid,
    pub at: u64,
    pub request: String,
    pub replayable: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub done: usize,
    pub total: usize,
    pub task: Uuid,
    pub memory: bool,
}

/// What a measurement streams to the Reports panel.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum MeasureEvent {
    Progress(Progress),
    Done(report::ReportHeader),
    Error { code: MemoryError },
}

/// Why a kept task cannot be replayed, or the start to replay from.
fn start_of(e: &Evidence) -> std::result::Result<Start, String> {
    match e.verification["comparison"]["status"].as_str() {
        Some("recorded") => {}
        _ => return Err("no comparison baseline".into()),
    }
    match serde_json::from_value::<Start>(e.verification["start"].clone()) {
        Ok(start @ Start::Replayable { .. }) => Ok(start),
        Ok(Start::NotReplayable { reason }) => Err(format!(
            "not replayable: {}",
            match reason {
                crate::agent::task::start::NotReplayable::NoGit => "no git repository",
                crate::agent::task::start::NotReplayable::TooLarge => "too large",
                crate::agent::task::start::NotReplayable::Sensitive => "sensitive content",
                crate::agent::task::start::NotReplayable::Unreadable => "unreadable",
                crate::agent::task::start::NotReplayable::Subfolder =>
                    "opened at a repository subfolder",
            }
        )),
        Err(_) => Err("no recorded start".into()),
    }
}

/// Kept Agent tasks, newest first, each marked with whether it can be replayed.
pub(crate) fn candidates(store: &MemoryStore) -> Result<Vec<Candidate>> {
    Ok(store
        .task_evidence()?
        .into_iter()
        .filter(|e| e.outcome == "kept" || e.outcome == "keptAfterEdits")
        .map(|e| {
            let start = start_of(&e);
            Candidate {
                id: e.id,
                at: e.at,
                request: e.request,
                replayable: start.is_ok(),
                reason: start.err(),
            }
        })
        .collect())
}

/// The memory the developer consented to: version, brief and lessons.
pub(crate) type Snapshot = (
    u64,
    crate::memory::model::Brief,
    Vec<crate::memory::model::Lesson>,
);

/// `root` resolves the approved source folder again before every replay; a failure stops
/// the measurement with `WorkspaceDenied` after the partial report is saved.
#[allow(clippy::too_many_arguments)]
pub(crate) fn measure(
    app_data: &Path,
    root: &dyn Fn() -> Result<PathBuf>,
    store: &MemoryStore,
    tasks: &[Uuid],
    snapshot: Snapshot,
    endpoint: Endpoint,
    cloud: Option<CloudScope>,
    allow_unsandboxed: bool,
    progress: &dyn Fn(Progress),
    stop: &AtomicBool,
) -> Result<Report> {
    sweep(app_data);
    let model = endpoint.name().to_owned();
    let is_cloud = endpoint.is_cloud();
    let mut replay =
        |e: &Evidence, start: &Start, memory: Option<&ReplayMemory>, stop: &AtomicBool| {
            let source = root().map_err(|_| CopyError::Io)?;
            replay_once(
                app_data,
                &source,
                RunSpec {
                    evidence: e,
                    start,
                    memory,
                    endpoint: endpoint.clone(),
                    cloud: cloud.clone(),
                    allow_unsandboxed,
                },
                stop,
            )
        };
    let (report, denied) = measure_with(
        store,
        tasks,
        snapshot,
        (model, is_cloud),
        progress,
        stop,
        &|| root().is_ok(),
        &mut replay,
    )?;
    store.save_report(&report)?;
    if denied {
        return Err(MemoryError::WorkspaceDenied);
    }
    Ok(report)
}

type Replay<'a> = dyn FnMut(
        &Evidence,
        &Start,
        Option<&ReplayMemory>,
        &AtomicBool,
    ) -> std::result::Result<RunResult, CopyError>
    + 'a;

/// The loop behind `measure`, with the replay itself passed in so tests can script it.
#[allow(clippy::too_many_arguments)]
fn measure_with(
    store: &MemoryStore,
    tasks: &[Uuid],
    (version, brief, lessons): Snapshot,
    (model, cloud): (String, bool),
    progress: &dyn Fn(Progress),
    stop: &AtomicBool,
    authorized: &dyn Fn() -> bool,
    replay: &mut Replay,
) -> Result<(Report, bool)> {
    let mut unique = Vec::new();
    for id in tasks {
        if !unique.contains(id) {
            unique.push(*id);
        }
    }
    let records = unique
        .iter()
        .map(|id| store.inspect_evidence(*id))
        .collect::<Result<Vec<_>>>()?;
    // Only a kept task with a recorded comparison has something to measure against.
    if records.iter().any(|e| {
        !matches!(e.outcome.as_str(), "kept" | "keptAfterEdits")
            || e.verification["comparison"]["status"] != "recorded"
    }) {
        return Err(MemoryError::InvalidInput);
    }
    // The consented snapshot is used as given, so nothing learned since can leak in.
    let mut denied = false;
    let total = records.len() * REPEATS * 2;
    let mut done = 0;
    let mut results = Vec::new();
    let mut skipped = false;
    'tasks: for e in &records {
        if stop.load(Relaxed) {
            skipped = true;
            break;
        }
        let corrected = e.outcome == "keptAfterEdits" || e.correction.is_some();
        let start = match start_of(e) {
            Ok(start) => start,
            Err(why) => {
                results.push(TaskResult::new(
                    e.id,
                    &e.request,
                    corrected,
                    Some(&why),
                    vec![],
                    vec![],
                ));
                done += REPEATS * 2;
                continue;
            }
        };
        let memory = ReplayMemory::new(version, brief.clone(), lessons.clone(), e.id);
        let (mut on, mut off): (Vec<Done>, Vec<Done>) = (vec![], vec![]);
        let mut failed = None;
        for repeat in 0..REPEATS {
            // Alternate which mode goes first so order effects do not favour one side.
            for with_memory in [repeat % 2 == 0, repeat % 2 != 0] {
                // Before every clone, the approved folder must still be approved.
                if !stop.load(Relaxed) {
                    denied = !authorized();
                }
                if denied || stop.load(Relaxed) {
                    skipped = true;
                    results.push(TaskResult::new(e.id, &e.request, corrected, None, on, off));
                    break 'tasks;
                }
                progress(Progress {
                    done,
                    total,
                    task: e.id,
                    memory: with_memory,
                });
                match replay(e, &start, with_memory.then_some(&memory), stop) {
                    Ok(r)
                        if stop.load(Relaxed)
                            && r.error == Some(crate::agent::AgentError::Cancelled) =>
                    {
                        // Cut short by the stop, so it is not a result.
                        skipped = true;
                    }
                    Ok(r) => {
                        let d = Done::new(&r);
                        if with_memory { &mut on } else { &mut off }.push(d);
                    }
                    Err(e) => {
                        failed = Some(format!("could not recreate the start: {e:?}"));
                        break;
                    }
                }
                done += 1;
            }
            if failed.is_some() {
                done = (done / (REPEATS * 2) + 1) * REPEATS * 2;
                break;
            }
        }
        results.push(TaskResult::new(
            e.id,
            &e.request,
            corrected,
            failed.as_deref(),
            on,
            off,
        ));
    }
    let report = Report {
        id: Uuid::new_v4(),
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        model,
        cloud,
        memory_version: version,
        network: "environment-level only".into(),
        sandboxed: sandbox_summary(&results).into(),
        stopped: skipped,
        runs_dropped: false,
        summary: Summary::of(&results),
        tasks: results,
    };
    Ok((report, denied))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Verification;
    use crate::memory::model::Lesson;
    use run::Match;
    use serde_json::json;
    use std::cell::RefCell;

    fn ok() -> RunResult {
        RunResult {
            verification: Verification::Passed,
            files: vec![],
            input_tokens: 3,
            output_tokens: 2,
            sandboxed: Some(true),
            matched: Match::Exact,
            error: None,
        }
    }

    fn record(
        store: &MemoryStore,
        at: u64,
        outcome: &str,
        verification: serde_json::Value,
    ) -> Uuid {
        let e = Evidence {
            id: Uuid::new_v4(),
            model: "m".into(),
            cloud: false,
            outcome: outcome.into(),
            request: "Do it".into(),
            plan: String::new(),
            files: vec![],
            verification,
            lesson_ids: vec![],
            brief_version: 0,
            correction: None,
            at,
            vote: None,
            drafted: false,
        };
        store.record_task(&e).unwrap();
        e.id
    }

    fn replayable() -> serde_json::Value {
        json!({
            "comparison": {"status":"recorded"},
            "start": {"status":"replayable","head":"h","patch":"","untracked":[]},
        })
    }

    fn store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = MemoryStore::open_new(dir.path(), Uuid::new_v4()).unwrap();
        (dir, s)
    }

    fn run(store: &MemoryStore, ids: &[Uuid], stop: &AtomicBool, replay: &mut Replay) -> Report {
        let snapshot = store.prompt_inputs().unwrap();
        measure_with(
            store,
            ids,
            snapshot,
            ("m".into(), false),
            &|_| {},
            stop,
            &|| true,
            replay,
        )
        .unwrap()
        .0
    }

    #[test]
    fn a_candidate_matches_the_shared_contract() {
        let candidate = Candidate {
            id: Uuid::from_u128(1),
            at: 5,
            request: "Fix it".into(),
            replayable: false,
            reason: Some("not replayable: too large".into()),
        };
        assert_eq!(
            serde_json::to_value(&candidate).unwrap(),
            *crate::contract_fixtures::at("/memory/candidate")
        );
    }

    #[test]
    fn runs_interleave_on_and_off_and_alternate_which_goes_first() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let log = RefCell::new(vec![]);
        let r = run(&s, &[id], &AtomicBool::new(false), &mut |_, _, m, _| {
            log.borrow_mut().push(m.is_some());
            Ok(ok())
        });
        // The order alternates per repeat, so neither mode always goes first.
        assert_eq!(*log.borrow(), [true, false, false, true, true, false]);
        assert_eq!(r.summary.counted, 1);
        assert_eq!(r.tasks[0].on_rate, Some(1.0));
    }

    #[test]
    fn runs_use_the_consented_snapshot_even_if_memory_changed_before_they_start() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let snapshot = s.prompt_inputs().unwrap();
        let consented = snapshot.0;
        let lesson = Lesson {
            id: Uuid::new_v4(),
            kind: crate::memory::model::LessonKind::Fact,
            command: None,
            text: "Added while the dialog was open".into(),
            scope: crate::memory::model::Scope::default(),
            evidence: vec![],
            weight: 0,
            status: crate::memory::model::LessonStatus::Active,
            source: crate::memory::model::LessonSource::Hand,
            created: 1,
            updated: 1,
        };
        s.save_lesson(
            s.version().unwrap(),
            &lesson,
            crate::memory::store::Actor::Developer,
        )
        .unwrap();
        assert_ne!(s.version().unwrap(), consented);
        let seen = RefCell::new(vec![]);
        let (r, _) = measure_with(
            &s,
            &[id],
            snapshot,
            ("m".into(), false),
            &|_| {},
            &AtomicBool::new(false),
            &|| true,
            &mut |_, _, m, _| {
                if let Some(m) = m {
                    seen.borrow_mut().push((m.version, m.lessons.len()));
                }
                Ok(ok())
            },
        )
        .unwrap();
        assert_eq!(*seen.borrow(), [(consented, 0); 3]);
        assert_eq!(r.memory_version, consented);
    }

    #[test]
    fn a_revoked_source_folder_stops_the_measurement_before_the_next_clone() {
        let (_d, s) = store();
        let a = record(&s, 1, "kept", replayable());
        let b = record(&s, 2, "kept", replayable());
        let checks = RefCell::new(0);
        let calls = RefCell::new(0);
        let (r, denied) = measure_with(
            &s,
            &[a, b],
            s.prompt_inputs().unwrap(),
            ("m".into(), false),
            &|_| {},
            &AtomicBool::new(false),
            &|| {
                *checks.borrow_mut() += 1;
                *checks.borrow() <= 2
            },
            &mut |_, _, _, _| {
                *calls.borrow_mut() += 1;
                Ok(ok())
            },
        )
        .unwrap();
        assert!(denied && r.stopped);
        assert_eq!(*calls.borrow(), 2);
        assert_eq!((r.tasks[0].on.len(), r.tasks[0].off.len()), (1, 1));
        assert_eq!(r.tasks[0].inconclusive.as_deref(), Some("stopped"));
        assert_eq!(r.tasks.len(), 1);
    }

    #[test]
    fn memory_snapshot_is_fixed() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let lesson = Lesson {
            id: Uuid::new_v4(),
            kind: crate::memory::model::LessonKind::Fact,
            command: None,
            text: "Added mid-measurement".into(),
            scope: crate::memory::model::Scope::default(),
            evidence: vec![],
            weight: 0,
            status: crate::memory::model::LessonStatus::Active,
            source: crate::memory::model::LessonSource::Hand,
            created: 1,
            updated: 1,
        };
        let start_version = s.version().unwrap();
        let seen = RefCell::new(vec![]);
        let r = run(&s, &[id], &AtomicBool::new(false), &mut |_, _, m, _| {
            if let Some(m) = m {
                seen.borrow_mut().push(m.lessons.len());
            }
            if seen.borrow().len() == 1 {
                s.save_lesson(
                    s.version().unwrap(),
                    &lesson,
                    crate::memory::store::Actor::Developer,
                )
                .unwrap();
            }
            Ok(ok())
        });
        assert_eq!(*seen.borrow(), [0, 0, 0]);
        assert_eq!(r.memory_version, start_version);
        assert_ne!(s.version().unwrap(), start_version);
    }

    #[test]
    fn candidates_mark_unreplayable_with_reason() {
        let (_d, s) = store();
        let good = record(&s, 3, "kept", replayable());
        record(&s, 2, "rolledBack", replayable());
        let big = record(
            &s,
            1,
            "keptAfterEdits",
            json!({"comparison":{"status":"recorded"},"start":{"status":"notReplayable","reason":"tooLarge"}}),
        );
        let none = record(&s, 0, "kept", json!({"comparison":{"status":"noChanges"}}));
        let c = candidates(&s).unwrap();
        assert_eq!(
            c.iter().map(|c| c.id).collect::<Vec<_>>(),
            [good, big, none]
        );
        assert!(c[0].replayable && c[0].reason.is_none());
        assert_eq!(c[1].reason.as_deref(), Some("not replayable: too large"));
        assert_eq!(c[2].reason.as_deref(), Some("no comparison baseline"));
    }

    #[test]
    fn a_duplicate_id_counts_once_and_a_rolled_back_task_is_refused() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let calls = RefCell::new(0);
        let r = run(&s, &[id; 10], &AtomicBool::new(false), &mut |_, _, _, _| {
            *calls.borrow_mut() += 1;
            Ok(ok())
        });
        assert_eq!(
            (r.tasks.len(), *calls.borrow(), r.summary.meets_minimum),
            (1, 6, false)
        );
        let bad = record(&s, 2, "rolledBack", replayable());
        let none = record(&s, 3, "kept", json!({"comparison":{"status":"noChanges"}}));
        for ids in [vec![bad], vec![id, none]] {
            let err = measure_with(
                &s,
                &ids,
                s.prompt_inputs().unwrap(),
                ("m".into(), false),
                &|_| {},
                &AtomicBool::new(false),
                &|| true,
                &mut |_, _, _, _| panic!("no run"),
            );
            assert_eq!(err.unwrap_err(), MemoryError::InvalidInput);
        }
    }

    #[test]
    fn stop_after_the_last_run_is_not_a_stop() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let n = RefCell::new(0);
        let r = run(&s, &[id], &AtomicBool::new(false), &mut |_, _, _, stop| {
            *n.borrow_mut() += 1;
            if *n.borrow() == 6 {
                stop.store(true, Relaxed);
            }
            Ok(ok())
        });
        assert!(!r.stopped);
        assert_eq!(r.summary.counted, 1);
        assert_eq!(r.sandboxed, "all");
    }

    #[test]
    fn a_failed_copy_makes_the_task_inconclusive() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let calls = RefCell::new(0);
        let r = run(&s, &[id], &AtomicBool::new(false), &mut |_, _, _, _| {
            *calls.borrow_mut() += 1;
            Err(CopyError::Git)
        });
        assert_eq!(*calls.borrow(), 1);
        assert_eq!(r.summary.counted, 0);
        assert!(r.tasks[0].inconclusive.is_some());
    }

    #[test]
    fn a_stop_keeps_finished_runs_and_marks_the_task_stopped() {
        let (_d, s) = store();
        let a = record(&s, 1, "kept", replayable());
        let b = record(&s, 2, "kept", replayable());
        let stop = AtomicBool::new(false);
        let calls = RefCell::new(0);
        let r = run(&s, &[a, b], &stop, &mut |_, _, _, stop| {
            *calls.borrow_mut() += 1;
            if *calls.borrow() == 2 {
                stop.store(true, Relaxed);
            }
            Ok(ok())
        });
        assert_eq!(*calls.borrow(), 2);
        assert!(r.stopped);
        assert_eq!(r.tasks.len(), 1);
        assert_eq!(r.tasks[0].inconclusive.as_deref(), Some("stopped"));
        assert_eq!((r.tasks[0].on.len(), r.tasks[0].off.len()), (1, 1));
        assert_eq!(r.summary.counted, 0);
    }
}
