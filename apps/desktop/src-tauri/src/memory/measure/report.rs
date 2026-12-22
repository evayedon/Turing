//! What a measurement reports: per-task results, the summary, and the small header the
//! history list shows. Everything here is a plain value; the runner fills it in.
use super::run::{Match, RunResult};
use crate::agent::Verification;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const REPEATS: usize = 3;
/// Fewer conclusive tasks than this say too little to compare memory on and off.
const MIN_COUNTED: usize = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunView {
    pub matched: Match,
    pub verification: Verification,
    pub tokens: u64,
}

/// A finished run plus whether its verification gave a usable answer.
pub(crate) struct Done {
    pub view: RunView,
    usable: bool,
}

impl Done {
    pub(crate) fn new(r: &RunResult) -> Self {
        // The recorded verification never started or timed out: the run says nothing.
        let usable = match &r.verification {
            Verification::Passed => true,
            Verification::Failed { timed_out, .. } => !timed_out && r.error.is_none(),
            _ => false,
        };
        Self {
            view: RunView {
                matched: r.matched,
                verification: r.verification.clone(),
                tokens: r.tokens,
            },
            usable,
        }
    }
}

fn success(v: &RunView) -> bool {
    v.matched != Match::No && v.verification == Verification::Passed
}

fn rate(runs: &[RunView]) -> f64 {
    runs.iter().filter(|v| success(v)).count() as f64 / REPEATS as f64
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskResult {
    pub id: Uuid,
    pub request: String,
    pub inconclusive: Option<String>,
    pub on: Vec<RunView>,
    pub off: Vec<RunView>,
    pub on_rate: f64,
    pub off_rate: f64,
    pub corrections_avoided: u32,
}

impl TaskResult {
    /// `corrected`: the developer had to correct the original run. `failed` is why the
    /// copy could not be made, if it could not.
    pub(crate) fn new(
        id: Uuid,
        request: &str,
        corrected: bool,
        failed: Option<&str>,
        on: Vec<Done>,
        off: Vec<Done>,
    ) -> Self {
        let inconclusive = if let Some(why) = failed {
            Some(why.to_owned())
        } else if on.len() < REPEATS || off.len() < REPEATS {
            Some("stopped".to_owned())
        } else if on.iter().chain(&off).all(|d| !d.usable) {
            Some("verification did not run".to_owned())
        } else {
            None
        };
        let on: Vec<_> = on.into_iter().map(|d| d.view).collect();
        let off: Vec<_> = off.into_iter().map(|d| d.view).collect();
        Self {
            id,
            request: request.to_owned(),
            inconclusive,
            on_rate: rate(&on),
            off_rate: rate(&off),
            corrections_avoided: if corrected {
                on.iter().filter(|v| v.matched != Match::No).count() as u32
            } else {
                0
            },
            on,
            off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    pub counted: usize,
    pub on_mean: f64,
    pub off_mean: f64,
    pub on_spread: [f64; 2],
    pub off_spread: [f64; 2],
    pub tokens: u64,
    pub meets_minimum: bool,
}

impl Summary {
    pub(crate) fn of(tasks: &[TaskResult]) -> Self {
        let kept: Vec<_> = tasks.iter().filter(|t| t.inconclusive.is_none()).collect();
        let stats = |f: fn(&TaskResult) -> f64| {
            let all: Vec<f64> = kept.iter().map(|t| f(t)).collect();
            if all.is_empty() {
                return (0.0, [0.0; 2]);
            }
            let mean = all.iter().sum::<f64>() / all.len() as f64;
            let min = all.iter().copied().fold(f64::MAX, f64::min);
            let max = all.iter().copied().fold(f64::MIN, f64::max);
            (mean, [min, max])
        };
        let (on_mean, on_spread) = stats(|t| t.on_rate);
        let (off_mean, off_spread) = stats(|t| t.off_rate);
        Self {
            counted: kept.len(),
            on_mean,
            off_mean,
            on_spread,
            off_spread,
            tokens: tasks
                .iter()
                .flat_map(|t| t.on.iter().chain(&t.off))
                .map(|v| v.tokens)
                .sum(),
            meets_minimum: kept.len() >= MIN_COUNTED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    pub id: Uuid,
    pub at: u64,
    pub model: String,
    pub cloud: bool,
    pub memory_version: u64,
    pub network: String,
    pub sandboxed: bool,
    pub stopped: bool,
    pub tasks: Vec<TaskResult>,
    pub summary: Summary,
}

/// What the history list shows, without the per-task detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReportHeader {
    pub id: Uuid,
    pub at: u64,
    pub model: String,
    pub counted: usize,
    pub on_mean: f64,
    pub off_mean: f64,
    pub meets_minimum: bool,
    pub stopped: bool,
}

impl Report {
    pub(crate) fn header(&self) -> ReportHeader {
        ReportHeader {
            id: self.id,
            at: self.at,
            model: self.model.clone(),
            counted: self.summary.counted,
            on_mean: self.summary.on_mean,
            off_mean: self.summary.off_mean,
            meets_minimum: self.summary.meets_minimum,
            stopped: self.stopped,
        }
    }

    /// Drops the per-run detail; the rates and the summary stay.
    pub(crate) fn drop_runs(&mut self) {
        for t in &mut self.tasks {
            t.on.clear();
            t.off.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn run(ok: bool) -> Done {
        Done::new(&RunResult {
            verification: if ok {
                Verification::Passed
            } else {
                Verification::Failed {
                    exit_code: Some(1),
                    timed_out: false,
                }
            },
            diff_sha256: None,
            files: vec![],
            tokens: 10,
            matched: if ok { Match::Exact } else { Match::No },
            error: None,
        })
    }

    pub(crate) fn task(on: usize, off: usize) -> TaskResult {
        let runs = |n: usize| (0..REPEATS).map(|i| run(i < n)).collect::<Vec<_>>();
        TaskResult::new(Uuid::new_v4(), "r", false, None, runs(on), runs(off))
    }

    #[test]
    fn summary_means_and_spread() {
        let s = Summary::of(&[task(3, 1), task(1, 1)]);
        assert_eq!(s.counted, 2);
        assert!((s.on_mean - 2.0 / 3.0).abs() < 1e-9);
        assert!((s.off_mean - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(s.on_spread, [1.0 / 3.0, 1.0]);
        assert_eq!(s.tokens, 120);
    }

    #[test]
    fn inconclusive_task_is_not_counted() {
        let dead = Done::new(&RunResult {
            verification: Verification::NotRun,
            diff_sha256: None,
            files: vec![],
            tokens: 0,
            matched: Match::No,
            error: None,
        });
        let unusable = |n| {
            (0..n).map(|_| Done {
                view: dead.view.clone(),
                usable: false,
            })
        };
        let bad = TaskResult::new(
            Uuid::new_v4(),
            "r",
            false,
            None,
            unusable(3).collect(),
            unusable(3).collect(),
        );
        assert!(bad.inconclusive.is_some());
        let mut tasks: Vec<_> = (0..9).map(|_| task(3, 0)).collect();
        tasks.push(bad);
        let s = Summary::of(&tasks);
        assert_eq!(s.counted, 9);
        assert!(!s.meets_minimum);
        assert_eq!(s.on_mean, 1.0);
        tasks.push(task(3, 0));
        assert!(Summary::of(&tasks).meets_minimum);
    }

    #[test]
    fn fewer_than_three_runs_per_mode_is_stopped() {
        let t = TaskResult::new(Uuid::new_v4(), "r", false, None, vec![run(true)], vec![]);
        assert_eq!(t.inconclusive.as_deref(), Some("stopped"));
    }

    #[test]
    fn corrections_avoided_counts_matching_memory_runs_of_corrected_tasks() {
        let on = vec![run(true), run(false), run(true)];
        let t = TaskResult::new(Uuid::new_v4(), "r", true, None, on, vec![]);
        assert_eq!(t.corrections_avoided, 2);
    }
}
