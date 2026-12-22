//! Replays past Agent tasks to measure what memory changes.
mod copy;
pub(crate) mod report;
pub(crate) mod run;

use super::{store::learning::Evidence, store::MemoryStore, MemoryError, ReplayMemory};
use crate::agent::{model::Endpoint, task::start::Start, CloudScope};
use copy::{sweep, CopyError};
pub(crate) use report::REPEATS;
use report::{sandbox_summary, Done, Report, Summary, TaskResult};
use run::{replay_once, RunResult, RunSpec};
use serde::Serialize;
use std::{
    path::Path,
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn measure(
    app_data: &Path,
    source_root: &Path,
    store: &MemoryStore,
    tasks: &[Uuid],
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
            replay_once(
                app_data,
                source_root,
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
    let report = measure_with(store, tasks, (model, is_cloud), progress, stop, &mut replay)?;
    store.save_report(&report)?;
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
fn measure_with(
    store: &MemoryStore,
    tasks: &[Uuid],
    (model, cloud): (String, bool),
    progress: &dyn Fn(Progress),
    stop: &AtomicBool,
    replay: &mut Replay,
) -> Result<Report> {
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
    // One snapshot for the whole measurement, so what is learned meanwhile cannot leak in.
    let (version, brief, lessons) = store.prompt_inputs()?;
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
        for _ in 0..REPEATS {
            for with_memory in [true, false] {
                if stop.load(Relaxed) {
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
    Ok(Report {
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
    })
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
        measure_with(store, ids, ("m".into(), false), &|_| {}, stop, replay).unwrap()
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
    fn runs_interleave_on_and_off() {
        let (_d, s) = store();
        let id = record(&s, 1, "kept", replayable());
        let log = RefCell::new(vec![]);
        let r = run(&s, &[id], &AtomicBool::new(false), &mut |_, _, m, _| {
            log.borrow_mut().push(m.is_some());
            Ok(ok())
        });
        assert_eq!(*log.borrow(), [true, false, true, false, true, false]);
        assert_eq!(r.summary.counted, 1);
        assert_eq!(r.tasks[0].on_rate, Some(1.0));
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
                ("m".into(), false),
                &|_| {},
                &AtomicBool::new(false),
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
