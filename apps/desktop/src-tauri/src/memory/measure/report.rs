//! What a measurement reports: per-task results, the summary, and the small header the
//! history list shows. Everything here is a plain value; the runner fills it in.
use super::run::{Match, RunResult};
use crate::agent::Verification;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) const REPEATS: usize = 3;
/// Fewer conclusive tasks than this say too little to compare memory on and off.
const MIN_COUNTED: usize = 10;
const COST_NOTE: &str = "Turing has no price table; cost = tokens × the provider's price";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunView {
    pub matched: Match,
    pub verification: Verification,
    pub tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Whether the verification ran in the sandbox; `None` if it never ran.
    pub sandboxed: Option<bool>,
}

/// A finished run plus whether its verification gave a usable answer.
pub(crate) struct Done {
    pub view: RunView,
    usable: bool,
}

impl Done {
    pub(crate) fn new(r: &RunResult) -> Self {
        // A verification that never started or timed out says nothing about the change. An
        // agent error otherwise counts as a failure: memory may have caused it.
        let usable = match &r.verification {
            Verification::Passed => true,
            Verification::Failed { timed_out, .. } => !timed_out,
            Verification::NotRun | Verification::NoCommand => false,
        };
        Self {
            view: RunView {
                matched: r.matched,
                verification: r.verification.clone(),
                tokens: r.input_tokens + r.output_tokens,
                input_tokens: r.input_tokens,
                output_tokens: r.output_tokens,
                sandboxed: r.sandboxed,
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
    pub on_rate: Option<f64>,
    pub off_rate: Option<f64>,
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
        } else if !on
            .iter()
            .chain(&off)
            .any(|d| d.view.verification == Verification::Passed)
        {
            // Failing everywhere, memory or not, points at the copy (e.g. no installed
            // dependencies), not at memory.
            Some("verification never passed, with or without memory".to_owned())
        } else {
            None
        };
        let on: Vec<_> = on.into_iter().map(|d| d.view).collect();
        let off: Vec<_> = off.into_iter().map(|d| d.view).collect();
        let counted = inconclusive.is_none();
        Self {
            id,
            request: request.to_owned(),
            on_rate: counted.then(|| rate(&on)),
            off_rate: counted.then(|| rate(&off)),
            corrections_avoided: if corrected {
                on.iter().filter(|v| v.matched != Match::No).count() as u32
            } else {
                0
            },
            inconclusive,
            on,
            off,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TokenTotals {
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    pub counted: usize,
    pub on_mean: Option<f64>,
    pub off_mean: Option<f64>,
    /// Min and max over the repeats of the success rate across counted tasks.
    pub on_spread: Option<[f64; 2]>,
    pub off_spread: Option<[f64; 2]>,
    pub on_tokens: TokenTotals,
    pub off_tokens: TokenTotals,
    pub corrections_avoided: u32,
    pub cost: Option<f64>,
    pub cost_note: String,
    pub meets_minimum: bool,
}

impl Summary {
    pub(crate) fn of(tasks: &[TaskResult]) -> Self {
        let kept: Vec<_> = tasks.iter().filter(|t| t.inconclusive.is_none()).collect();
        // Rate of successes among counted tasks, for each repeat.
        let per_repeat = |runs: fn(&TaskResult) -> &Vec<RunView>| -> Option<(f64, [f64; 2])> {
            if kept.is_empty() {
                return None;
            }
            let rates: Vec<f64> = (0..REPEATS)
                .map(|i| {
                    kept.iter().filter(|t| success(&runs(t)[i])).count() as f64 / kept.len() as f64
                })
                .collect();
            let min = rates.iter().copied().fold(f64::MAX, f64::min);
            let max = rates.iter().copied().fold(f64::MIN, f64::max);
            Some((rates.iter().sum::<f64>() / REPEATS as f64, [min, max]))
        };
        let on = per_repeat(|t| &t.on);
        let off = per_repeat(|t| &t.off);
        let totals = |runs: fn(&TaskResult) -> &Vec<RunView>| {
            tasks
                .iter()
                .flat_map(|t| runs(t).iter())
                .fold(TokenTotals::default(), |a, v| TokenTotals {
                    input: a.input + v.input_tokens,
                    output: a.output + v.output_tokens,
                })
        };
        Self {
            counted: kept.len(),
            on_mean: on.map(|x| x.0),
            off_mean: off.map(|x| x.0),
            on_spread: on.map(|x| x.1),
            off_spread: off.map(|x| x.1),
            on_tokens: totals(|t| &t.on),
            off_tokens: totals(|t| &t.off),
            corrections_avoided: kept.iter().map(|t| t.corrections_avoided).sum(),
            cost: None,
            cost_note: COST_NOTE.into(),
            meets_minimum: kept.len() >= MIN_COUNTED,
        }
    }
}

/// "all", "some" or "none" of the runs that reached verification ran it sandboxed, or
/// "notRun" when none reached it.
pub(crate) fn sandbox_summary(tasks: &[TaskResult]) -> &'static str {
    let seen: Vec<bool> = tasks
        .iter()
        .flat_map(|t| t.on.iter().chain(&t.off))
        .filter(|v| {
            matches!(
                v.verification,
                Verification::Passed | Verification::Failed { .. }
            )
        })
        .filter_map(|v| v.sandboxed)
        .collect();
    if seen.is_empty() {
        "notRun"
    } else if !seen.iter().any(|s| *s) {
        "none"
    } else if seen.iter().all(|s| *s) {
        "all"
    } else {
        "some"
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
    /// "all", "some" or "none" of the verifying runs were sandboxed; "notRun" if none verified.
    pub sandboxed: String,
    /// A run was skipped because the developer stopped the measurement.
    pub stopped: bool,
    /// Per-run detail was dropped to fit the size cap.
    pub runs_dropped: bool,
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
    pub on_mean: Option<f64>,
    pub off_mean: Option<f64>,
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
        self.runs_dropped = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentError;

    fn result(v: Verification, matched: Match, error: Option<AgentError>) -> RunResult {
        RunResult {
            verification: v,
            files: vec![],
            input_tokens: 6,
            output_tokens: 4,
            sandboxed: Some(true),
            matched,
            error,
        }
    }

    pub(crate) fn run(ok: bool) -> Done {
        Done::new(&if ok {
            result(Verification::Passed, Match::Exact, None)
        } else {
            let failed = Verification::Failed {
                exit_code: Some(1),
                timed_out: false,
            };
            result(failed, Match::No, None)
        })
    }

    /// A task whose repeat `i` on-run succeeds when `on[i]`.
    fn task_of(on: [bool; 3], off: [bool; 3]) -> TaskResult {
        let runs = |p: [bool; 3]| p.iter().map(|ok| run(*ok)).collect::<Vec<_>>();
        TaskResult::new(Uuid::new_v4(), "r", false, None, runs(on), runs(off))
    }

    pub(crate) fn task(on: usize, off: usize) -> TaskResult {
        let p = |n: usize| [n > 0, n > 1, n > 2];
        task_of(p(on), p(off))
    }

    #[test]
    fn a_report_matches_the_shared_contract() {
        let view = |matched, verification, sandboxed| RunView {
            matched,
            verification,
            tokens: 10,
            input_tokens: 6,
            output_tokens: 4,
            sandboxed,
        };
        let tokens = TokenTotals {
            input: 6,
            output: 4,
        };
        let report = Report {
            id: Uuid::from_u128(3),
            at: 7,
            model: "m".into(),
            cloud: false,
            memory_version: 4,
            network: "environment-level only".into(),
            sandboxed: "some".into(),
            stopped: false,
            runs_dropped: false,
            tasks: vec![TaskResult {
                id: Uuid::from_u128(4),
                request: "Fix it".into(),
                inconclusive: None,
                on: vec![view(Match::Exact, Verification::Passed, Some(true))],
                off: vec![view(
                    Match::No,
                    Verification::Failed {
                        exit_code: Some(1),
                        timed_out: false,
                    },
                    None,
                )],
                on_rate: Some(1.0),
                off_rate: Some(0.0),
                corrections_avoided: 1,
            }],
            summary: Summary {
                counted: 1,
                on_mean: Some(1.0),
                off_mean: None,
                on_spread: Some([0.5, 1.0]),
                off_spread: None,
                on_tokens: tokens,
                off_tokens: tokens,
                corrections_avoided: 1,
                cost: None,
                cost_note: COST_NOTE.into(),
                meets_minimum: false,
            },
        };
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            *crate::contract_fixtures::at("/memory/report")
        );
    }

    #[test]
    fn summary_means_and_spread_are_over_repeats() {
        let s = Summary::of(&[
            task_of([true; 3], [true, false, false]),
            task_of([true, false, false], [true, false, false]),
        ]);
        assert_eq!(s.counted, 2);
        assert_eq!(s.on_spread, Some([0.5, 1.0]));
        assert!((s.on_mean.unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert!((s.off_mean.unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(s.off_spread, Some([0.0, 1.0]));
        assert_eq!(
            s.on_tokens,
            TokenTotals {
                input: 36,
                output: 24
            }
        );
        assert_eq!(s.cost, None);
        assert!(s.cost_note.contains("no price table"));
    }

    #[test]
    fn nothing_counted_has_no_means() {
        let s = Summary::of(&[]);
        assert_eq!((s.on_mean, s.off_mean, s.on_spread), (None, None, None));
    }

    #[test]
    fn inconclusive_task_is_not_counted() {
        let dead = || (0..3).map(|_| Done::new(&result(Verification::NotRun, Match::No, None)));
        let bad = TaskResult::new(
            Uuid::new_v4(),
            "r",
            false,
            None,
            dead().collect(),
            dead().collect(),
        );
        assert!(bad.inconclusive.is_some());
        assert_eq!(bad.on_rate, None);
        let mut tasks: Vec<_> = (0..9).map(|_| task(3, 0)).collect();
        tasks.push(bad);
        let s = Summary::of(&tasks);
        assert_eq!(s.counted, 9);
        assert!(!s.meets_minimum);
        assert_eq!(s.on_mean, Some(1.0));
        tasks.push(task(3, 0));
        assert!(Summary::of(&tasks).meets_minimum);
    }

    #[test]
    fn which_verifications_are_usable() {
        let failed = |timed_out| Verification::Failed {
            exit_code: Some(1),
            timed_out,
        };
        let usable = |v, e| Done::new(&result(v, Match::No, e)).usable;
        assert!(!usable(Verification::NotRun, None));
        assert!(!usable(Verification::NoCommand, None));
        assert!(!usable(failed(true), None));
        assert!(!usable(failed(true), Some(AgentError::Cancelled)));
        assert!(usable(failed(false), Some(AgentError::Cancelled)));
        assert!(usable(Verification::Passed, None));
    }

    #[test]
    fn an_agent_error_with_a_real_failure_is_a_counted_failure() {
        let d = || {
            Done::new(&result(
                Verification::Failed {
                    exit_code: Some(1),
                    timed_out: false,
                },
                Match::No,
                Some(AgentError::Cancelled),
            ))
        };
        let t = TaskResult::new(
            Uuid::new_v4(),
            "r",
            false,
            None,
            (0..3).map(|_| d()).collect(),
            vec![run(true), d(), d()],
        );
        assert_eq!(t.inconclusive, None);
        assert_eq!(t.on_rate, Some(0.0));
    }

    #[test]
    fn verification_failing_in_every_run_is_inconclusive_and_not_counted() {
        let all_fail = task(0, 0);
        assert_eq!(
            all_fail.inconclusive.as_deref(),
            Some("verification never passed, with or without memory")
        );
        assert_eq!((all_fail.on_rate, all_fail.off_rate), (None, None));
        let mut tasks: Vec<_> = (0..10).map(|_| task(0, 0)).collect();
        assert_eq!(Summary::of(&tasks).counted, 0);
        assert!(!Summary::of(&tasks).meets_minimum);
        // One pass on either side is enough to compare.
        tasks = (0..10)
            .map(|i| if i % 2 == 0 { task(1, 0) } else { task(0, 1) })
            .collect();
        assert!(tasks.iter().all(|t| t.inconclusive.is_none()));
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

    #[test]
    fn sandbox_summary_is_all_some_or_none() {
        let mut t = task(3, 3);
        assert_eq!(sandbox_summary(std::slice::from_ref(&t)), "all");
        t.on[0].sandboxed = Some(false);
        assert_eq!(sandbox_summary(std::slice::from_ref(&t)), "some");
        for v in t.on.iter_mut().chain(&mut t.off) {
            v.sandboxed = Some(false);
        }
        assert_eq!(sandbox_summary(&[t]), "none");
        assert_eq!(sandbox_summary(&[]), "notRun");
        let dead = (0..3)
            .map(|_| Done::new(&result(Verification::NotRun, Match::No, None)))
            .collect::<Vec<_>>();
        let unverified = TaskResult::new(Uuid::new_v4(), "r", false, None, dead, vec![]);
        assert_eq!(sandbox_summary(&[unverified]), "notRun");
    }
}
