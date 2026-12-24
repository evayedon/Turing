//! One replay: the recorded Agent task runs again in a disposable copy through the normal
//! agent loop and sandboxed verifier. The approver below decides, without a dialog, what may
//! run on the developer's machine, so it allows only what stays inside the copy.
use super::copy::{recreate, CopyError};
use crate::agent::{
    mcp::{McpServerScope, McpToolView, NoMcp},
    model::Endpoint,
    policy::AskReason,
    task::{
        measurement::{target, Target},
        run_task,
        start::Start,
        Approver, ArgvVerifier, Host, TaskContext,
    },
    AgentError, AgentEvent, CloudScope, Limits, PlanAdjustments, PlanView, ReviewDecision,
    ReviewReason, ReviewView, SandboxView, Verification,
};
use crate::memory::{store::learning::Evidence, MemorySection, ReplayMemory};
use crate::workspace::WorkspaceService;
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Mutex,
    },
};
use uuid::Uuid;

pub(crate) struct RunSpec<'a> {
    pub evidence: &'a Evidence,
    pub start: &'a Start,
    /// `None` runs without memory.
    pub memory: Option<&'a ReplayMemory>,
    pub endpoint: Endpoint,
    pub cloud: Option<CloudScope>,
    pub allow_unsandboxed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Match {
    Exact,
    FilesAndVerification,
    No,
}

#[derive(Debug)]
pub(crate) struct RunResult {
    pub verification: Verification,
    /// Changed paths, sorted.
    #[cfg_attr(not(test), allow(dead_code))] // only the matching tests read it
    pub files: Vec<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Whether the verification ran in the sandbox; `None` if it never ran.
    pub sandboxed: Option<bool>,
    pub matched: Match,
    pub error: Option<AgentError>,
}

struct ReplayHost<'a> {
    commands: Vec<Vec<String>>,
    stop: &'a AtomicBool,
    review: Mutex<Option<ReviewView>>,
    /// Input and output tokens.
    tokens: Mutex<(u64, u64)>,
}

impl Host for ReplayHost<'_> {
    fn emit(&self, event: AgentEvent) -> Result<(), AgentError> {
        match event {
            AgentEvent::Review(view) => *self.review.lock().unwrap() = Some(view),
            AgentEvent::ModelCall {
                input_tokens,
                output_tokens,
                ..
            } => {
                let mut t = self.tokens.lock().unwrap();
                t.0 += input_tokens.unwrap_or(0);
                t.1 += output_tokens.unwrap_or(0);
            }
            _ => {}
        }
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.stop.load(Relaxed)
    }
    fn dirty(&self) -> HashSet<String> {
        HashSet::new()
    }
    fn plan_adjustments(&self) -> Result<PlanAdjustments, AgentError> {
        Ok(PlanAdjustments {
            verification: self.commands.first().cloned(),
            additional_verification: self.commands.iter().skip(1).cloned().collect(),
            allow_network: false,
        })
    }
    fn review_decision(&self) -> Result<ReviewDecision, AgentError> {
        Ok(ReviewDecision::Keep)
    }
}

struct ReplayApprover<'a> {
    /// Test seam: runs when the plan is approved, after the checkpoint exists.
    after_plan: &'a (dyn Fn() + Send + Sync),
    cloud: bool,
    allow_unsandboxed: bool,
}

impl Approver for ReplayApprover<'_> {
    // Consent for the whole measurement was given once, up front.
    fn task_scope(
        &self,
        cloud: Option<&CloudScope>,
        mcp: &[McpServerScope],
        _: Option<&MemorySection>,
    ) -> bool {
        cloud.is_some() == self.cloud && mcp.is_empty()
    }
    fn plan(
        &self,
        _: &PlanView,
        _: &[Vec<String>],
        _: &SandboxView,
        _: bool,
        _: &Limits,
        _: Option<&CloudScope>,
        _: &[McpToolView],
    ) -> bool {
        (self.after_plan)();
        true
    }
    fn action(&self, reason: AskReason, _: &str) -> bool {
        match reason {
            AskReason::BuildConfigEdit | AskReason::Rename | AskReason::Delete => true,
            AskReason::UnsandboxedTests => self.allow_unsandboxed,
            // `run_command` runs unsandboxed with network and the policy cannot bound it, so
            // a replay only runs the recorded verification through `run_tests`.
            AskReason::Command(_) | AskReason::McpCall => false,
        }
    }
    fn overwrite_after_agent(&self, _: &str) -> bool {
        true
    }
}

pub(crate) fn replay_once(
    app_data: &Path,
    source_root: &Path,
    spec: RunSpec,
    stop: &AtomicBool,
) -> Result<RunResult, CopyError> {
    replay_with(app_data, source_root, spec, stop, &|| {})
}

fn replay_with(
    app_data: &Path,
    source_root: &Path,
    spec: RunSpec,
    stop: &AtomicBool,
    after_plan: &(dyn Fn() + Send + Sync),
) -> Result<RunResult, CopyError> {
    let commands: Vec<Vec<String>> =
        serde_json::from_value(spec.evidence.verification["commands"].clone()).unwrap_or_default();
    // Nothing to verify against: fail before any tokens are spent.
    if commands.is_empty() {
        return Err(CopyError::NotReplayable);
    }
    let copy = recreate(app_data, source_root, spec.start)?;
    let task_id = Uuid::new_v4();
    let service = WorkspaceService::for_window(&format!("replay-{}", Uuid::new_v4()));
    let id = service
        .registry()
        .map_err(|_| CopyError::Io)?
        .register("replay", copy.path())
        .map_err(|_| CopyError::Io)?
        .id;
    let mut verifier = {
        let registry = service.registry().map_err(|_| CopyError::Io)?;
        ArgvVerifier::new(task_id, &registry, "replay", &id).map_err(|_| CopyError::Io)?
    };
    let request = spec.evidence.request.as_str();
    let memory = spec.memory.map(|replay| {
        replay.section(request, &|path| {
            let registry = service.registry().ok()?;
            registry.read("replay", &id, path).ok().map(|f| f.content)
        })
    });
    let host = ReplayHost {
        commands: commands.clone(),
        stop,
        review: Mutex::new(None),
        tokens: Mutex::new((0, 0)),
    };
    let approver = ReplayApprover {
        after_plan,
        cloud: spec.cloud.is_some(),
        allow_unsandboxed: spec.allow_unsandboxed,
    };
    let outcome = tauri::async_runtime::block_on(run_task(TaskContext {
        task_id,
        owner: "replay",
        workspace_id: &id,
        workspace: &service,
        app_data,
        endpoint: spec.endpoint,
        cloud: spec.cloud,
        request,
        host: &host,
        approver: &approver,
        verifier: &mut verifier,
        mcp: &NoMcp,
        memory,
        replay: spec.memory,
    }));
    // Failure paths release the checkpoint but leave it on disk; only Keep discards it.
    if app_data
        .join("agent-checkpoints")
        .join(task_id.to_string())
        .exists()
    {
        let _ = crate::agent::checkpoint::discard_unreadable(app_data, task_id);
    }
    let review = host.review.lock().unwrap().take();
    let (input_tokens, output_tokens) = *host.tokens.lock().unwrap();
    let mut files: Vec<String> = review
        .iter()
        .flat_map(|view| view.files.iter().map(|f| f.relative_path.clone()))
        .collect();
    files.sort();
    let diff_sha256 = match target("kept", review.as_ref(), request, &commands) {
        Target::Recorded { diff_sha256, .. } => Some(diff_sha256),
        _ => None,
    };
    let verification = review
        .as_ref()
        .map_or(Verification::NotRun, |v| v.verification.clone());
    let comparison = &spec.evidence.verification["comparison"];
    let mut recorded: Vec<&str> = spec
        .evidence
        .files
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    recorded.sort_unstable();
    // `record()` may have trimmed `files`, so a shorter list cannot prove the file set.
    let complete = comparison["fileCount"].as_u64() == Some(recorded.len() as u64)
        && recorded.len() == spec.evidence.files.len();
    // Only a task that finished on its own can match; a failed, limited or cancelled one
    // that was still kept proves nothing.
    let clean = review.as_ref().is_some_and(|v| {
        v.reason == ReviewReason::Finished
            && !v.incomplete_diff
            && v.untracked_changes.is_empty()
            && v.git_warnings.is_empty()
    });
    let matched = if clean
        && diff_sha256.is_some()
        && diff_sha256.as_deref() == comparison["diffSha256"].as_str()
    {
        Match::Exact
    } else if clean && complete && verification == Verification::Passed && files == recorded {
        Match::FilesAndVerification
    } else {
        Match::No
    };
    Ok(RunResult {
        verification,
        files,
        input_tokens,
        output_tokens,
        sandboxed: review.as_ref().and_then(|v| v.sandboxed),
        matched,
        error: outcome.err().or(match review.as_ref().map(|v| &v.reason) {
            Some(ReviewReason::Failed { code }) => Some(*code),
            Some(ReviewReason::Cancelled) => Some(AgentError::Cancelled),
            _ => None,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::fake_server::Script;
    use serde_json::{json, Value};
    use std::{fs, process::Command};

    fn approver(unsandboxed: bool) -> ReplayApprover<'static> {
        ReplayApprover {
            after_plan: &|| {},
            cloud: false,
            allow_unsandboxed: unsandboxed,
        }
    }

    #[test]
    fn approver_allows_only_in_copy_actions() {
        use crate::agent::policy::CommandClass::*;
        use AskReason::*;
        let table = [
            (BuildConfigEdit, true, true),
            (Rename, true, true),
            (Delete, true, true),
            (Command(Ordinary), false, false),
            (UnsandboxedTests, false, true),
            (Command(Dependency), false, false),
            (Command(Network), false, false),
            (Command(GitHistory), false, false),
            (McpCall, false, false),
        ];
        for (reason, closed, open) in table {
            assert_eq!(approver(false).action(reason, ""), closed, "{reason:?}");
            assert_eq!(approver(true).action(reason, ""), open, "{reason:?}");
        }
        assert!(approver(false).overwrite_after_agent("a.txt"));
    }

    #[test]
    fn approver_refuses_mcp_scope() {
        let server = McpServerScope {
            name: "s".into(),
            remote: false,
            target: "s".into(),
        };
        assert!(!approver(false).task_scope(None, &[server], None));
        assert!(approver(false).task_scope(None, &[], None));
        assert!(!approver(false).task_scope(
            Some(&crate::agent::CloudScope {
                model: "m",
                provider: "p",
                notice: "n",
                max_calls: 1,
                max_tokens: 1
            }),
            &[],
            None
        ));
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    struct Setup {
        source: tempfile::TempDir,
        app_data: tempfile::TempDir,
        start: Start,
        evidence: Evidence,
    }

    fn call(name: &str, arguments: Value) -> Value {
        json!({"tool_calls":[{"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]})
    }

    fn script(new: &str) -> Vec<Value> {
        script_for("a.txt", "one", new)
    }

    fn script_for(path: &str, old: &str, new: &str) -> Vec<Value> {
        vec![
            call(
                "submit_plan",
                json!({"summary":"Do it","steps":["Change"],"files":[]}),
            ),
            call("edit_file", json!({"path":path,"old":old,"new":new})),
            call("run_tests", json!({})),
            call("finish", json!({"summary":"Done"})),
        ]
    }

    /// A repo whose recorded task changed `a.txt` from "one" to "two" and ran `cargo --version`.
    fn setup() -> Setup {
        let source = tempfile::tempdir().unwrap();
        let root = source.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.txt"), "bee\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "x"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        let view = ReviewView {
            incomplete_diff: false,
            reason: crate::agent::ReviewReason::Finished,
            files: vec![crate::agent::ChangedFile {
                relative_path: "a.txt".into(),
                change: crate::agent::checkpoint::ChangeKind::Modified,
                before: Some("one\n".into()),
                after: Some("two\n".into()),
            }],
            untracked_changes: vec![],
            git_warnings: vec![],
            verification: Verification::Passed,
            sandboxed: Some(true),
            summary: None,
            memory: None,
        };
        let commands = vec![vec!["cargo".to_owned(), "--version".to_owned()]];
        let Target::Recorded {
            diff_sha256,
            file_count,
        } = target("kept", Some(&view), "Do the task", &commands)
        else {
            panic!("recorded")
        };
        let evidence = Evidence {
            id: Uuid::new_v4(),
            model: "m".into(),
            cloud: false,
            outcome: "kept".into(),
            request: "Do the task".into(),
            plan: "Do it".into(),
            files: vec![json!({"path":"a.txt","change":"modified","edited":true})],
            verification: json!({
                "commands": commands,
                "comparison": {"status":"recorded","diffSha256":diff_sha256,"fileCount":file_count},
            }),
            lesson_ids: vec![],
            brief_version: 0,
            correction: None,
            at: 0,
            vote: None,
            drafted: false,
        };
        let start = Start::Replayable {
            head,
            patch: String::new(),
            untracked: vec![],
        };
        Setup {
            source,
            app_data: tempfile::tempdir().unwrap(),
            start,
            evidence,
        }
    }

    fn replay(
        s: &Setup,
        script: Vec<Value>,
        memory: Option<&ReplayMemory>,
        stop: &AtomicBool,
        after_plan: &(dyn Fn() + Send + Sync),
    ) -> RunResult {
        let server = Script::new(script);
        let spec = RunSpec {
            evidence: &s.evidence,
            start: &s.start,
            memory,
            endpoint: Endpoint::local(&server.url, None).unwrap(),
            cloud: None,
            allow_unsandboxed: true,
        };
        let result =
            replay_with(s.app_data.path(), s.source.path(), spec, stop, after_plan).unwrap();
        drop(server.requests());
        result
    }

    fn assert_clean(s: &Setup) {
        assert_eq!(
            fs::read_to_string(s.source.path().join("a.txt")).unwrap(),
            "one\n"
        );
        let left = |dir: &str| {
            fs::read_dir(s.app_data.path().join(dir))
                .map(|d| d.count())
                .unwrap_or(0)
        };
        assert_eq!(left("replays"), 0, "copy removed");
        assert_eq!(left("agent-checkpoints"), 0, "checkpoint released");
        fn any_tasks(dir: &Path) -> bool {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name() == "tasks" || (e.path().is_dir() && any_tasks(&e.path())))
        }
        assert!(!any_tasks(s.app_data.path()), "nothing recorded");
    }

    #[test]
    fn replay_reproduces_a_kept_change() {
        let s = setup();
        let r = replay(&s, script("two"), None, &AtomicBool::new(false), &|| {});
        assert_eq!(r.error, None);
        assert_eq!(r.verification, Verification::Passed);
        assert_eq!(r.matched, Match::Exact);
        assert_eq!(r.files, ["a.txt"]);
        assert!(r.input_tokens + r.output_tokens > 0);
        assert_clean(&s);
    }

    #[test]
    fn replay_with_different_edit_does_not_match() {
        let s = setup();
        let r = replay(
            &s,
            script_for("b.txt", "bee", "wasp"),
            None,
            &AtomicBool::new(false),
            &|| {},
        );
        assert_eq!(r.verification, Verification::Passed);
        assert_eq!(r.matched, Match::No);
        // Same files, other content: the diff differs but the file set and tests agree.
        let r = replay(&s, script("three"), None, &AtomicBool::new(false), &|| {});
        assert_eq!(r.matched, Match::FilesAndVerification);
        assert_clean(&s);
    }

    #[test]
    fn a_trimmed_file_list_cannot_prove_the_file_set() {
        let mut s = setup();
        s.evidence.files = vec![];
        let r = replay(&s, script("three"), None, &AtomicBool::new(false), &|| {});
        assert_eq!(r.matched, Match::No);
    }

    #[test]
    fn a_command_is_refused_and_writes_nothing_outside_the_copy() {
        let s = setup();
        let mut steps = script("two");
        steps.insert(
            1,
            call(
                "run_command",
                json!({"argv":["sh","-c","echo x > ../replay-outside"]}),
            ),
        );
        let r = replay(&s, steps, None, &AtomicBool::new(false), &|| {});
        assert_eq!(r.error, None);
        assert_eq!(r.matched, Match::Exact);
        assert!(!s.app_data.path().join("replays/replay-outside").exists());
        assert!(!s.app_data.path().join("replay-outside").exists());
        assert_clean(&s);
    }

    #[test]
    fn a_model_failure_after_the_plan_leaves_no_checkpoint() {
        let s = setup();
        let steps = script("two").into_iter().take(2).collect();
        let r = replay(&s, steps, None, &AtomicBool::new(false), &|| {});
        assert!(r.error.is_some(), "{r:?}");
        assert_eq!(r.matched, Match::No);
        assert_clean(&s);
    }

    #[test]
    fn evidence_without_commands_is_refused_before_a_model_call() {
        let mut s = setup();
        s.evidence.verification["commands"] = json!([]);
        let server = Script::new(vec![]);
        let spec = RunSpec {
            evidence: &s.evidence,
            start: &s.start,
            memory: None,
            endpoint: Endpoint::local(&server.url, None).unwrap(),
            cloud: None,
            allow_unsandboxed: true,
        };
        let r = replay_with(
            s.app_data.path(),
            s.source.path(),
            spec,
            &AtomicBool::new(false),
            &|| {},
        );
        assert_eq!(r.unwrap_err(), CopyError::NotReplayable);
        assert!(server.requests().is_empty());
    }

    #[test]
    fn replay_stops_when_cancelled() {
        let s = setup();
        let stop = AtomicBool::new(false);
        let r = replay(&s, script("two"), None, &stop, &|| {
            stop.store(true, Relaxed)
        });
        assert_eq!(r.error, Some(AgentError::Cancelled));
        assert_clean(&s);
    }

    #[test]
    fn a_memory_run_records_nothing() {
        let s = setup();
        let memory = ReplayMemory::new(
            1,
            crate::memory::model::Brief::default(),
            vec![],
            s.evidence.id,
        );
        let r = replay(
            &s,
            script("two"),
            Some(&memory),
            &AtomicBool::new(false),
            &|| {},
        );
        assert_eq!(r.matched, Match::Exact);
        assert_clean(&s);
    }
}
