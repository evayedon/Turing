//! Planning, approval, supervised execution and checkpoint review.

use super::{
    checkpoint::{ChangeKind, Checkpoint, CheckpointState},
    git_warning,
    mcp::{McpHost, McpServerScope, McpToolView, McpToolset},
    model::{self, Endpoint, ToolCall},
    policy::{self, Action, AskReason, Decision, Phase, Scope},
    tools::{self, ToolArgs, ToolRefusal},
    AgentError, AgentEvent, ChangedFile, CloudScope, Limits, PlanAdjustments, PlanView,
    ReviewDecision, ReviewReason, ReviewView, SandboxView, Verification,
};
use crate::{
    ask::{self, Source},
    execution::{
        argv::{self, ArgvOutcome, ArgvRun},
        sandbox::{self, Availability, Sandbox, TaskGrants},
        ExecutionError,
    },
    memory::{MemorySection, MemoryUse},
    workspace::{search, Registry, WorkspaceService},
};
use cap_std::fs::Dir;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};
use uuid::Uuid;

mod mcp_tools;
pub(crate) mod measurement;
pub(crate) mod start;
mod workspace_tools;

#[cfg(test)]
mod tests;

const MAX_UNTRACKED: usize = 50;
const OUTPUT_TAIL: usize = 8 * 1024;
/// Largest v0.3 tool result sent to the model.
const RESULT_BYTES: usize = 32 * 1024;

// Test seam: a shorter MCP call timeout for the end-to-end tests.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MCP_CALL_SECS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Lets a cloud task reach the plain-HTTP fake server.
    pub(crate) static TEST_PLAIN_CLOUD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) trait Approver: Send + Sync {
    /// Task-start consent naming every place task data may go: the cloud model, if any, and
    /// every MCP server the task may call (all of them have network access). `memory` is
    /// the project memory a cloud task sends, listed in full; it is `None` for local models.
    fn task_scope(
        &self,
        cloud: Option<&CloudScope>,
        mcp: &[McpServerScope],
        memory: Option<&MemorySection>,
    ) -> bool;
    #[allow(clippy::too_many_arguments)]
    fn plan(
        &self,
        plan: &PlanView,
        verification: &[Vec<String>],
        sandbox: &SandboxView,
        network: bool,
        limits: &Limits,
        cloud: Option<&CloudScope>,
        mcp: &[McpToolView],
    ) -> bool;
    fn action(&self, reason: AskReason, summary: &str) -> bool;
    fn overwrite_after_agent(&self, path: &str) -> bool;
}

pub(crate) trait Host: Send + Sync {
    fn emit(&self, event: AgentEvent) -> Result<(), AgentError>;
    fn cancelled(&self) -> bool;
    fn dirty(&self) -> HashSet<String>;
    fn plan_adjustments(&self) -> Result<PlanAdjustments, AgentError>;
    fn teaching(&self) -> Option<String> {
        None
    }
    fn review_decision(&self) -> Result<ReviewDecision, AgentError>;
}

pub(crate) trait Verifier: Send {
    /// The plan dialog's sandbox statement, decided without running anything.
    fn preview(&self, argv: Option<&[String]>, network: bool) -> SandboxView;
    fn prepare(
        &mut self,
        argv: Option<&[String]>,
        network: bool,
        record_grant: &mut dyn FnMut(&Path) -> io::Result<()>,
    ) -> SandboxView;
    fn run(
        &self,
        argv: &[String],
        tests: bool,
        stopped: &AtomicBool,
    ) -> Result<ArgvOutcome, ExecutionError>;
    fn release(&mut self, task_id: Uuid, grants: &[String]) -> io::Result<()>;
}

pub(crate) struct ArgvVerifier {
    task_id: Uuid,
    cwd: Dir,
    root: PathBuf,
    temp: tempfile::TempDir,
    sandbox: Option<Sandbox>,
    network: bool,
}

impl ArgvVerifier {
    pub(crate) fn new(
        task_id: Uuid,
        registry: &Registry,
        owner: &str,
        id: &str,
    ) -> Result<Self, AgentError> {
        Ok(Self {
            task_id,
            root: registry
                .language_root(owner, id)
                .map_err(|_| AgentError::WorkspaceDenied)?
                .into(),
            cwd: registry
                .terminal_directory(owner, id)
                .map_err(|_| AgentError::WorkspaceDenied)?,
            temp: tempfile::tempdir().map_err(|_| AgentError::CheckpointIo)?,
            sandbox: None,
            network: false,
        })
    }
}

impl Verifier for ArgvVerifier {
    fn preview(&self, argv: Option<&[String]>, network: bool) -> SandboxView {
        let Some(program) = argv.and_then(|argv| argv.first()) else {
            return SandboxView {
                sandboxed: false,
                label: "No verification command".into(),
            };
        };
        let path = std::env::var_os("PATH");
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let preview = argv::resolve_program(program, path.as_deref())
            .map_err(|_| "Verification program unavailable")
            .and_then(|program| {
                sandbox::preview_for_program(
                    &self.root,
                    self.temp.path(),
                    home.as_deref().map(Path::new),
                    &program,
                    network,
                )
            });
        sandbox_statement(preview)
    }

    fn prepare(
        &mut self,
        argv: Option<&[String]>,
        network: bool,
        record: &mut dyn FnMut(&Path) -> io::Result<()>,
    ) -> SandboxView {
        // Switching executables must never reuse another program's sandbox or grants.
        self.sandbox = None;
        self.network = network;
        let unavailable = |label: &str| SandboxView {
            sandboxed: false,
            label: label.into(),
        };
        let Some(program) = argv.and_then(|argv| argv.first()) else {
            return unavailable("No verification command");
        };
        let path = std::env::var_os("PATH");
        let Ok(program) = argv::resolve_program(program, path.as_deref()) else {
            return unavailable("Verification program unavailable");
        };
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        match sandbox::detect_for_program(
            &self.cwd,
            &self.root,
            self.temp.path(),
            home.as_deref().map(Path::new),
            &program,
            network,
            TaskGrants {
                task_id: self.task_id,
                record,
            },
        ) {
            Availability::Available(sandbox) => {
                let label = sandbox.label().into();
                self.sandbox = Some(sandbox);
                SandboxView {
                    sandboxed: true,
                    label,
                }
            }
            Availability::Unavailable(reason) => unavailable(reason),
        }
    }

    fn run(
        &self,
        argv: &[String],
        tests: bool,
        stopped: &AtomicBool,
    ) -> Result<ArgvOutcome, ExecutionError> {
        argv::run_argv(ArgvRun {
            argv,
            cwd: &self.cwd,
            cwd_path: &self.root,
            temp: self.temp.path(),
            timeout: argv::COMMAND_TIMEOUT,
            network: !tests || self.network,
            sandbox: self.sandbox.as_ref().filter(|_| tests),
            stopped,
        })
    }

    fn release(&mut self, task_id: Uuid, grants: &[String]) -> io::Result<()> {
        self.sandbox = None;
        sandbox::revoke_grants(task_id, grants)
    }
}

pub(crate) struct TaskContext<'a> {
    pub task_id: Uuid,
    pub owner: &'a str,
    pub workspace_id: &'a str,
    pub workspace: &'a WorkspaceService,
    pub app_data: &'a Path,
    pub endpoint: Endpoint,
    pub cloud: Option<CloudScope>,
    pub request: &'a str,
    pub host: &'a dyn Host,
    pub approver: &'a dyn Approver,
    pub verifier: &'a mut dyn Verifier,
    pub mcp: &'a dyn McpHost,
    /// The project memory for this task, built by the caller; `None` sends the v0.4 messages.
    pub memory: Option<MemorySection>,
    /// A replay of a past task: memory is a held-out snapshot and nothing is recorded.
    pub replay: Option<&'a crate::memory::ReplayMemory>,
}

struct Task<'a> {
    plan_summary: String,
    rejected: std::sync::Mutex<Vec<String>>,
    recorded: bool,
    start_head: Option<String>,
    start: Option<start::Capture>,
    memory_root: Option<std::path::PathBuf>,
    ctx: TaskContext<'a>,
    started: Instant,
    limits: Limits,
    calls: u32,
    tokens: u64,
    tool_calls: u32,
    messages: Vec<Value>,
    sources: Vec<Source>,
    verification: Vec<Vec<String>>,
    prepared_program: Option<String>,
    check_results: Vec<Value>,
    network: bool,
    sandboxed: bool,
    latest_test: Option<ArgvOutcome>,
    verify_pending: bool,
    git_warnings: Vec<String>,
    /// The MCP tools snapshot taken at task start, with rules downgraded by changes.
    mcp: McpToolset,
    /// MCP functions whose tool the server removed during the task.
    mcp_gone: HashSet<String>,
    /// A Claude task's one tool list for every request: thinking signatures bind it.
    task_tools: Option<Value>,
    /// Which memory this task has sent to the model, brief version and lesson IDs.
    memory_used: Option<MemoryUse>,
    /// Follow-up lessons already in `messages` but not yet sent to the model.
    pending_memory: Vec<Uuid>,
    /// Bytes of memory text already in `messages`; one budget covers the whole task.
    memory_bytes: usize,
}

pub(crate) async fn run_task(ctx: TaskContext<'_>) -> Result<(), AgentError> {
    if ctx.host.cancelled() {
        return Err(AgentError::Cancelled);
    }
    if ctx.endpoint.is_cloud() != ctx.cloud.is_some() {
        return Err(AgentError::InvalidRequest);
    }
    let mcp = ctx.mcp.toolset();
    let scopes = mcp.scopes();
    let cloud_memory = ctx.memory.as_ref().filter(|_| ctx.cloud.is_some());
    if (ctx.cloud.is_some() || !scopes.is_empty())
        && !ctx
            .approver
            .task_scope(ctx.cloud.as_ref(), &scopes, cloud_memory)
    {
        return Err(AgentError::CloudConsentDeclined);
    }
    let mut limits = Limits::MAX;
    #[cfg(test)]
    if let Some(secs) = TEST_MCP_CALL_SECS.get() {
        limits.mcp_call_secs = secs;
    }
    if let Some(scope) = &ctx.cloud {
        limits.model_calls = limits.model_calls.min(scope.max_calls);
        limits.total_tokens = limits.total_tokens.min(scope.max_tokens);
    }
    let mut messages = vec![json!({"role":"system","content":model::SYSTEM_PROMPT})];
    if let Some(memory) = &ctx.memory {
        messages.push(json!({"role":"system","content":memory.text}));
    }
    messages.push(json!({"role":"user","content":ctx.request}));
    let memory_used = ctx.memory.as_ref().map(MemorySection::used);
    let memory_bytes = ctx.memory.as_ref().map_or(0, |m| m.text.len());
    let https = ctx.cloud.is_some();
    #[cfg(test)]
    let https = https && !TEST_PLAIN_CLOUD.get();
    let client = model::client(https)?;
    let memory_root = ctx.memory.as_ref().and_then(|m| m.binding.clone());
    let start_root = memory_root.as_ref().and_then(|_| {
        Some(
            ctx.workspace
                .registry()
                .ok()?
                .language_root(ctx.owner, ctx.workspace_id)
                .ok()?
                .to_owned(),
        )
    });
    let start = start_root.as_deref().and_then(start::capture);
    let start_head = start.as_ref().map(|s| s.head.clone());
    let task_tools = ctx
        .endpoint
        .is_anthropic()
        .then(|| tools::task_tools(&mcp.schemas));
    let mut task = Task {
        plan_summary: String::new(),
        rejected: Default::default(),
        recorded: false,
        memory_root,
        start_head,
        start,
        ctx,
        started: Instant::now(),
        limits,
        calls: 0,
        tokens: 0,
        tool_calls: 0,
        messages,
        sources: vec![],
        verification: vec![],
        prepared_program: None,
        check_results: vec![],
        network: false,
        sandboxed: false,
        latest_test: None,
        verify_pending: false,
        git_warnings: Vec::new(),
        task_tools,
        mcp,
        mcp_gone: HashSet::new(),
        memory_used,
        pending_memory: Vec::new(),
        memory_bytes,
    };
    let result = async {
        task.emit(AgentEvent::Planning)?;
        let plan = match task.run_phase(&client, None).await {
            PhaseEnd::Plan(plan) => plan,
            PhaseEnd::Review(ReviewReason::Cancelled, _) => return Err(AgentError::Cancelled),
            PhaseEnd::Review(ReviewReason::Failed { code }, _) => return Err(code),
            PhaseEnd::Review(_, _) => return Err(AgentError::InvalidRequest),
        };
        task.plan_summary = plan.summary.clone();
        task.execute_plan(&client, plan).await
    }
    .await;
    if let Err(code) = &result {
        if !task.recorded {
            task.record(
                if *code == AgentError::Cancelled {
                    "cancelled"
                } else {
                    "failed"
                },
                None,
                &[],
            );
        }
    }
    result
}

enum PhaseEnd {
    Plan(tools::PlanArgs),
    Review(ReviewReason, Option<String>),
}

enum ToolResult {
    Value(Value),
    Plan(tools::PlanArgs),
    Finish(String),
}

impl Task<'_> {
    fn record(&self, outcome: &str, review: Option<&ReviewView>, edits: &[String]) {
        use crate::memory::store::learning::{excerpt, Evidence};
        if self.ctx.replay.is_some() {
            return;
        }
        let (Some(root), Some(used)) = (&self.memory_root, &self.memory_used) else {
            return;
        };
        let Some(key) = self
            .registry()
            .ok()
            .and_then(|r| crate::drafts::approved(&r, self.ctx.owner, self.ctx.workspace_id).ok())
            .map(|x| x.0)
        else {
            return;
        };
        let Some(store) = crate::memory::for_workspace(self.ctx.app_data, &key) else {
            return;
        };
        if store.root != *root {
            return;
        }
        let mut files = Vec::new();
        let mut budget = 48000;
        if let Some(view) = review {
            for f in view.files.iter().take(128) {
                let mut item = json!({"path":excerpt(&f.relative_path,512),"change":f.change,"edited":edits.contains(&f.relative_path)});
                if budget > 0 {
                    let (before, after) = crate::memory::store::learning::hunk(
                        f.before.as_deref().unwrap_or(""),
                        f.after.as_deref().unwrap_or(""),
                    );
                    if before.len() + after.len() <= budget {
                        budget -= before.len() + after.len();
                        item["before"] = json!(before);
                        item["after"] = json!(after);
                    }
                }
                files.push(item);
            }
        }
        let rejected = self.rejected.lock().map(|v| v.clone()).unwrap_or_default();
        let correction = self
            .ctx
            .host
            .teaching()
            .map(|t| excerpt(&t, 1024))
            .or_else(|| match outcome {
                "rolledBack" | "rollbackIncomplete" | "keptAfterEdits" => Some(outcome.into()),
                _ => None,
            });
        let mut evidence = Evidence {
            id: self.ctx.task_id,
            at: crate::memory::commands::now(),
            request: excerpt(self.ctx.request, 2048),
            plan: excerpt(&self.plan_summary, 1024),
            files,
            model: self.ctx.endpoint.name().to_owned(),
            cloud: self.ctx.endpoint.is_cloud(),
            verification: json!({
            "startHead":self.start_head,
            "start":start::replay_start(self.start.as_ref(), review),
            "comparison":measurement::target(outcome, review, self.ctx.request, &self.verification),
            "command": self.verification.first().map(|a|excerpt(&a.join(" "),512)),
            // The exact approved argv list, in order, for replay.
            "commands": self.verification.iter().map(|argv| argv.iter().map(|arg| excerpt(arg, 512)).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "checks":self.check_results,
            "result":review.map(|v|&v.verification),
            "reason":review.map(|v|&v.reason),
            "rejected":rejected,
            "editedPaths":edits.iter().take(32).map(|p|excerpt(p,256)).collect::<Vec<_>>()
            }),
            lesson_ids: used.lesson_ids.clone(),
            brief_version: used.brief_version,
            outcome: outcome.into(),
            correction,
            vote: None,
            drafted: false,
        };
        while serde_json::to_vec(&evidence).is_ok_and(|v| v.len() > 90000)
            && !evidence.files.is_empty()
        {
            evidence.files.pop();
        }
        let _ = store.record_task(&evidence);
    }

    fn emit(&self, event: AgentEvent) -> Result<(), AgentError> {
        self.ctx.host.emit(event)
    }

    fn registry(&self) -> Result<std::sync::MutexGuard<'_, Registry>, ToolRefusal> {
        let registry = self.ctx.workspace.registry()?;
        registry.language_root(self.ctx.owner, self.ctx.workspace_id)?;
        Ok(registry)
    }

    fn check(&self) -> Result<(), ReviewReason> {
        if self.ctx.host.cancelled() {
            return Err(ReviewReason::Cancelled);
        }
        if self.started.elapsed() >= Duration::from_secs(self.limits.wall_clock_secs) {
            return Err(ReviewReason::Limit { limit: "wallClock" });
        }
        if self.registry().is_err() {
            return Err(ReviewReason::Failed {
                code: AgentError::WorkspaceDenied,
            });
        }
        Ok(())
    }

    fn model_budget(&self) -> Result<(), ReviewReason> {
        for (exhausted, limit) in [
            (self.calls >= self.limits.model_calls, "modelCalls"),
            (self.tokens >= self.limits.total_tokens, "tokens"),
            (self.tool_calls >= self.limits.tool_calls, "toolCalls"),
        ] {
            if exhausted {
                return Err(ReviewReason::Limit { limit });
            }
        }
        Ok(())
    }

    async fn run_phase(
        &mut self,
        client: &reqwest::Client,
        mut checkpoint: Option<&mut Checkpoint>,
    ) -> PhaseEnd {
        let mut text_only = 0;
        let phase = if checkpoint.is_some() {
            Phase::Executing
        } else {
            Phase::Planning
        };
        let schema = match &self.task_tools {
            Some(all) => all.clone(),
            None => {
                let mut schema = if checkpoint.is_some() {
                    tools::execution_tools()
                } else {
                    tools::planning_tools()
                };
                if let Value::Array(tools) = &mut schema {
                    tools.extend(self.mcp.schemas.iter().cloned());
                }
                schema
            }
        };
        loop {
            let completion = match self.next_completion(client, &schema).await {
                Ok(completion) => completion,
                Err(reason) => return PhaseEnd::Review(reason, None),
            };
            if completion.tool_calls.is_empty() {
                text_only += 1;
                if text_only == 2 {
                    let reason = if phase == Phase::Planning && self.ctx.cloud.is_none() {
                        ReviewReason::Failed {
                            code: AgentError::ModelCannotCallTools,
                        }
                    } else {
                        ReviewReason::GaveUp
                    };
                    return PhaseEnd::Review(reason, completion.content);
                }
                // Anthropic rejects an assistant turn with no blocks, so an empty reply is
                // dropped; the API merges the two user turns that then meet.
                let empty = matches!(&completion.native, Some(Value::Array(b)) if b.is_empty());
                if !empty {
                    let mut message = json!({"role":"assistant","content":completion.content.unwrap_or_default()});
                    keep_native(&mut message, completion.native);
                    self.messages.push(message);
                }
                let instruction = if phase == Phase::Planning {
                    "Use submit_plan to propose a plan."
                } else {
                    "Use the available tools or finish with a factual summary."
                };
                self.messages
                    .push(json!({"role":"user","content":instruction}));
                continue;
            }
            text_only = 0;
            let mut message = json!({
                "role":"assistant", "content":completion.content,
                "tool_calls":completion.tool_calls.iter().map(|call| json!({
                    "id":call.id, "type":"function", "function":{"name":call.name,"arguments":call.arguments}
                })).collect::<Vec<_>>(),
            });
            keep_native(&mut message, completion.native);
            self.messages.push(message);
            let mut pending_plan = None;
            for call in completion.tool_calls {
                if let Err(reason) = self.check() {
                    return PhaseEnd::Review(reason, None);
                }
                if self.tool_calls >= self.limits.tool_calls {
                    return PhaseEnd::Review(ReviewReason::Limit { limit: "toolCalls" }, None);
                }
                self.tool_calls += 1;
                let mcp = self.mcp.lookup(&call.name).cloned();
                // An MCP result was already cut to `MAX_RESULT_BYTES` of raw text with a marker;
                // its escaped JSON may be larger and is never refused for size.
                let cap = if mcp.is_some() {
                    usize::MAX
                } else {
                    RESULT_BYTES
                };
                let result = if pending_plan.is_some() {
                    Err(ToolRefusal::Policy(policy::Denial::NotInPhase))
                } else if let Some(view) = mcp {
                    // MCP functions are routed first and never reach the built-in tools.
                    self.call_mcp(phase, &call, view)
                        .await
                        .map(ToolResult::Value)
                } else {
                    tools::parse(&call)
                        .and_then(|args| self.dispatch(phase, args, checkpoint.as_deref_mut()))
                };
                let value = match result {
                    Ok(ToolResult::Value(value)) => value,
                    Ok(ToolResult::Plan(plan)) => {
                        pending_plan = Some(plan);
                        json!({"status":"submitted"})
                    }
                    Ok(ToolResult::Finish(summary)) => {
                        return PhaseEnd::Review(ReviewReason::Finished, Some(summary))
                    }
                    Err(refused) => {
                        // A cancel or limit reached during an approval dialog stops the
                        // task; it is not a refusal.
                        if let Err(reason) = self.check() {
                            self.add_tool_result(
                                &call,
                                json!({ "stopped": stop_code(&reason) }),
                                RESULT_BYTES,
                            );
                            return PhaseEnd::Review(reason, None);
                        }
                        let reason = refused.reason_code();
                        let tool: String = call.name.chars().take(128).collect();
                        if let Err(code) = self.emit(AgentEvent::Refused { tool, reason }) {
                            return PhaseEnd::Review(ReviewReason::Failed { code }, None);
                        }
                        json!({"refused":reason})
                    }
                };
                self.add_tool_result(&call, value, cap);
            }
            if let Some(plan) = pending_plan {
                return PhaseEnd::Plan(plan);
            }
        }
    }

    async fn next_completion(
        &mut self,
        client: &reqwest::Client,
        schema: &Value,
    ) -> Result<model::Completion, ReviewReason> {
        self.check()?;
        self.model_budget()?;
        let estimated_prompt = prompt_bytes(&self.messages)
            .saturating_add(schema.to_string().len())
            .div_ceil(4) as u64;
        if estimated_prompt.saturating_add(u64::from(self.ctx.endpoint.max_output_tokens()))
            > self.limits.total_tokens.saturating_sub(self.tokens)
        {
            return Err(ReviewReason::Limit { limit: "tokens" });
        }
        if let Some(used) = &mut self.memory_used {
            used.lesson_ids.append(&mut self.pending_memory);
        }
        let completion = ask::interruptible(
            model::complete(client, &self.ctx.endpoint, &self.messages, schema),
            &|| self.check(),
        )
        .await?
        .map_err(|code| ReviewReason::Failed { code })?;
        self.calls += 1;
        let (input_tokens, output_tokens) =
            completion.usage.as_ref().map_or((None, None), |usage| {
                (Some(usage.input_tokens), Some(usage.output_tokens))
            });
        let estimated_output = completion
            .content
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(
                completion
                    .tool_calls
                    .iter()
                    .map(|call| call.arguments.len())
                    .sum(),
            )
            .div_ceil(4) as u64;
        self.tokens = self
            .tokens
            .saturating_add(input_tokens.unwrap_or(estimated_prompt))
            .saturating_add(output_tokens.unwrap_or(estimated_output));
        let sources = std::mem::take(&mut self.sources);
        self.emit(AgentEvent::ModelCall {
            number: self.calls,
            sources,
            input_tokens,
            output_tokens,
        })
        .map_err(|code| ReviewReason::Failed { code })?;
        if self.tokens >= self.limits.total_tokens {
            return Err(ReviewReason::Limit { limit: "tokens" });
        }
        Ok(completion)
    }

    fn add_tool_result(&mut self, call: &ToolCall, value: Value, cap: usize) {
        let content = value.to_string();
        let content = if content.len() <= cap {
            content
        } else {
            json!({"refused":"RESULT_TOO_LARGE","instruction":"Request a smaller result."})
                .to_string()
        };
        self.messages
            .push(json!({"role":"tool","tool_call_id":call.id,"content":content}));
    }

    async fn execute_plan(
        &mut self,
        client: &reqwest::Client,
        plan: tools::PlanArgs,
    ) -> Result<(), AgentError> {
        self.limits = self.limits.within(plan.limits.as_ref());
        let verification = plan.verification.or_else(|| {
            self.registry().ok().and_then(|registry| {
                registry
                    .authorize(self.ctx.owner, self.ctx.workspace_id)
                    .ok()
                    .and_then(argv::detect_test_command)
            })
        });
        let planned_files = plan.files.clone();
        let plan = PlanView {
            summary: plan.summary,
            steps: plan.steps,
            files: plan.files,
        };
        let lesson_checks = self.lesson_checks(&planned_files).unwrap_or_default();
        self.emit(AgentEvent::Plan {
            plan: plan.clone(),
            verification,
            lesson_checks,
            limits: self.limits,
            cloud: self.ctx.cloud.clone(),
            mcp_tools: self.mcp.tools.clone(),
        })?;
        let adjustments = self.ctx.host.plan_adjustments()?;
        self.check().map_err(phase_error)?;
        let commands: Vec<_> = adjustments
            .verification
            .into_iter()
            .chain(adjustments.additional_verification)
            .collect();
        if commands.len() > 6
            || commands.iter().any(|argv| {
                !tools::valid_argv(argv) || policy::ordinary_verification(argv).is_err()
            })
        {
            return Err(AgentError::InvalidRequest);
        }
        self.verification = commands;
        self.network = adjustments.allow_network;
        let (identity, display) = {
            let registry = self.registry().map_err(|_| AgentError::WorkspaceDenied)?;
            crate::drafts::approved(&registry, self.ctx.owner, self.ctx.workspace_id)
                .map_err(|_| AgentError::WorkspaceDenied)?
        };
        let followup = self.memory_followup(&identity, &planned_files);
        let mut checkpoint =
            Checkpoint::create(self.ctx.app_data, self.ctx.task_id, identity, display)
                .map_err(|_| AgentError::CheckpointIo)?;
        let first = self.verification.first().map(Vec::as_slice);
        let mut sandbox_preview = self.ctx.verifier.preview(first, self.network);
        if self.verification.len() > 1 {
            let mut labels = vec![format!("1. {}", sandbox_preview.label)];
            for (index, argv) in self.verification.iter().enumerate().skip(1) {
                let view = self.ctx.verifier.preview(Some(argv), self.network);
                sandbox_preview.sandboxed &= view.sandboxed;
                labels.push(format!("{}. {}", index + 1, view.label));
            }
            sandbox_preview.label = labels.join("\n");
        }
        if !self.ctx.approver.plan(
            &plan,
            &self.verification,
            &sandbox_preview,
            self.network,
            &self.limits,
            self.ctx.cloud.as_ref(),
            &self.mcp.tools,
        ) {
            checkpoint.discard().map_err(|_| AgentError::CheckpointIo)?;
            return Err(AgentError::PlanDeclined);
        }
        self.check().map_err(phase_error)?;
        let baseline = self.fingerprints();
        // Detect may run the selected executable with --version in the
        // workspace. The plan must already be approved before any launch.
        self.prepared_program = first.and_then(|a| a.first()).cloned();
        let sandbox = self.ctx.verifier.prepare(first, self.network, &mut |path| {
            checkpoint.note_acl_grant(path)
        });
        self.sandboxed = sandbox.sandboxed;
        let execution = async {
            self.emit(AgentEvent::Executing {
                network: self.network,
                sandbox,
            })?;
            if let Some(section) = followup {
                self.memory_bytes += section.text.len();
                self.messages
                    .push(json!({"role":"system","content":section.text}));
                // Credited in `next_completion`, once the request carrying it is sent.
                self.pending_memory = section.lesson_ids;
            }
            // Preserve the original model payload for zero or one check.
            let verification = if self.verification.len() > 1 {
                json!(self.verification)
            } else {
                json!(self.verification.first())
            };
            self.messages.push(json!({"role":"user","content":json!({
                "status":"approved", "verification":verification, "network":self.network,
                "instruction":"Execute the approved plan using tools."
            }).to_string()}));
            let PhaseEnd::Review(mut reason, summary) =
                self.run_phase(client, Some(&mut checkpoint)).await
            else {
                return Err(AgentError::InferenceFailed);
            };
            if self.ctx.host.cancelled() {
                reason = ReviewReason::Cancelled;
            }
            if let ReviewReason::Failed { code } = reason {
                self.emit(AgentEvent::Error { code })?;
            }
            if self.verify_pending
                && !matches!(
                    reason,
                    ReviewReason::Cancelled | ReviewReason::Failed { .. }
                )
                && self.check().is_ok()
                && !self.verification.is_empty()
            {
                let _ = self.run_checks(Phase::Executing, Some(&mut checkpoint));
                if self.ctx.host.cancelled() {
                    reason = ReviewReason::Cancelled;
                }
            }
            checkpoint
                .set_state(CheckpointState::Review)
                .map_err(|_| AgentError::CheckpointIo)?;
            Ok((reason, summary))
        }
        .await;
        self.release(&checkpoint)?;
        let (reason, summary) = execution?;
        let review = self.review(&checkpoint, baseline.as_ref(), reason, summary)?;
        self.emit(AgentEvent::Review(review.clone()))?;
        let decision = self.ctx.host.review_decision()?;
        let edits = if decision == ReviewDecision::Keep && self.memory_root.is_some() {
            let mut registry = self.registry().map_err(|_| AgentError::WorkspaceDenied)?;
            checkpoint.edited_paths(&mut registry, self.ctx.owner, self.ctx.workspace_id)
        } else {
            vec![]
        };
        // Re-read the diff after Keep: the developer may have saved edits during review,
        // inside or outside the agent's files, and the record must describe what was kept.
        let final_view = if decision != ReviewDecision::Keep || self.memory_root.is_none() {
            review
        } else {
            let refreshed = self.review(
                &checkpoint,
                baseline.as_ref(),
                review.reason.clone(),
                review.summary.clone(),
            );
            match refreshed {
                Ok(current) => current,
                Err(_) => {
                    // Never label the stale pre-edit view as the kept result.
                    ReviewView {
                        incomplete_diff: true,
                        files: vec![],
                        ..review
                    }
                }
            }
        };
        let report = if decision == ReviewDecision::RollBack {
            Some(checkpoint.rollback(
                &|| self.registry().ok(),
                self.ctx.owner,
                self.ctx.workspace_id,
                &mut |path| self.ctx.approver.overwrite_after_agent(path),
            ))
        } else {
            None
        };
        let complete = report.as_ref().is_none_or(|report| report.complete);
        // Keep or a complete rollback: revoke the grant log, then drop the checkpoint. A partial
        // rollback keeps both for another attempt.
        if complete {
            checkpoint.discard().map_err(|_| AgentError::CheckpointIo)?;
        }
        let outcome = if !complete {
            "rollbackIncomplete"
        } else if decision == ReviewDecision::RollBack {
            "rolledBack"
        } else if !edits.is_empty() {
            "keptAfterEdits"
        } else {
            match final_view.reason {
                ReviewReason::Cancelled => "cancelled",
                ReviewReason::Failed { .. } => "failed",
                _ => "kept",
            }
        };
        self.record(outcome, Some(&final_view), &edits);
        self.recorded = true;
        self.emit(AgentEvent::Finished {
            outcome: decision,
            report,
        })?;
        if complete {
            Ok(())
        } else {
            Err(AgentError::RollbackIncomplete)
        }
    }

    fn lesson_checks(&self, files: &[String]) -> Option<Vec<crate::memory::LessonCheck>> {
        if self.ctx.replay.is_some() {
            return None;
        }
        let root = self.memory_root.as_ref()?;
        let key = {
            let r = self.registry().ok()?;
            crate::drafts::approved(&r, self.ctx.owner, self.ctx.workspace_id)
                .ok()?
                .0
        };
        let store = crate::memory::for_workspace(self.ctx.app_data, &key)?;
        if store.root != *root {
            return None;
        }
        crate::memory::checks_for(&store, self.ctx.request, files, &|path| {
            self.registry()
                .ok()?
                .read(self.ctx.owner, self.ctx.workspace_id, path)
                .ok()
                .map(|f| f.content)
        })
    }

    /// Lessons scoped to the planned files that the model has not seen yet. A broken
    /// memory sends nothing, and neither does a cloud task: only the lessons its start
    /// consent listed may reach the cloud.
    fn memory_followup(&self, key: &str, files: &[String]) -> Option<MemorySection> {
        if self.ctx.cloud.is_some() {
            return None;
        }
        let used = self.memory_used.as_ref()?;
        let read = |path: &str| {
            let registry = self.registry().ok()?;
            let file = registry.read(self.ctx.owner, self.ctx.workspace_id, path);
            file.ok().map(|f| f.content)
        };
        if let Some(replay) = self.ctx.replay {
            return crate::memory::followup_from(
                replay.version,
                &replay.lessons,
                self.ctx.request,
                files,
                &used.lesson_ids,
                self.memory_bytes,
                &read,
            );
        }
        let store = crate::memory::for_workspace(self.ctx.app_data, key)?;
        if self.memory_root.as_ref() != Some(&store.root) {
            return None;
        }
        crate::memory::followup_for(
            &store,
            self.ctx.request,
            files,
            &used.lesson_ids,
            self.memory_bytes,
            &read,
        )
    }

    fn release(&mut self, checkpoint: &Checkpoint) -> Result<(), AgentError> {
        self.ctx
            .verifier
            .release(self.ctx.task_id, checkpoint.acl_grants())
            .map_err(|_| AgentError::CheckpointIo)
    }

    fn fingerprints(&self) -> Option<search::AgentScan> {
        let dir = self
            .registry()
            .ok()?
            .terminal_directory(self.ctx.owner, self.ctx.workspace_id)
            .ok()?;
        search::agent_fingerprints(&dir).ok()
    }

    fn review(
        &self,
        checkpoint: &Checkpoint,
        before: Option<&search::AgentScan>,
        reason: ReviewReason,
        summary: Option<String>,
    ) -> Result<ReviewView, AgentError> {
        let mut files = Vec::new();
        let mut incomplete_diff = false;
        for file in checkpoint.changed_paths() {
            let original = checkpoint
                .original(&file.relative_path)
                .map_err(|_| AgentError::CheckpointIo)?;
            let existed = original.is_some();
            let before = original.and_then(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|_| incomplete_diff = true)
                    .ok()
            });
            let (exists, after) = match self.registry().ok().map(|registry| {
                registry.read(self.ctx.owner, self.ctx.workspace_id, &file.relative_path)
            }) {
                Some(Ok(file)) => (Some(true), Some(file.content)),
                Some(Err(crate::workspace::WorkspaceError::NotFound)) => (Some(false), None),
                _ => {
                    incomplete_diff = true;
                    (None, None)
                }
            };
            if before == after {
                continue;
            }
            // A developer may delete or recreate a file during review: describe what is there.
            let change = match (existed, exists) {
                (false, Some(true)) => ChangeKind::Created,
                (true, Some(false)) => ChangeKind::Deleted,
                (true, Some(true)) => ChangeKind::Modified,
                _ => file.change,
            };
            let redact = |text: Option<String>| {
                text.filter(|text| !crate::workspace::ask::excluded_content(text))
            };
            files.push(ChangedFile {
                relative_path: file.relative_path,
                change,
                before: redact(before),
                after: redact(after),
            });
        }
        let mut untracked_changes = Vec::new();
        if let (Some(before), Some(after)) = (before, self.fingerprints()) {
            // A partial scan cannot show that nothing else changed.
            incomplete_diff |= !before.complete || !after.complete;
            let (before, after) = (&before.files, &after.files);
            let recorded: HashSet<_> = checkpoint
                .changed_paths()
                .into_iter()
                .map(|file| file.relative_path)
                .collect();
            let paths = before
                .keys()
                .chain(after.keys())
                .collect::<std::collections::BTreeSet<_>>();
            untracked_changes = paths
                .into_iter()
                .filter(|path| !recorded.contains(*path) && before.get(*path) != after.get(*path))
                .take(MAX_UNTRACKED)
                .cloned()
                .collect();
        } else {
            incomplete_diff = true;
        }
        let verification = match (
            !self.verification.is_empty(),
            &self.latest_test,
            self.verify_pending,
        ) {
            (false, _, _) => Verification::NoCommand,
            (_, Some(outcome), false) if !outcome.cancelled => {
                if outcome.exit_code == Some(0) && !outcome.timed_out {
                    Verification::Passed
                } else {
                    Verification::Failed {
                        exit_code: outcome.exit_code,
                        timed_out: outcome.timed_out,
                    }
                }
            }
            _ => Verification::NotRun,
        };
        Ok(ReviewView {
            incomplete_diff,
            reason,
            files,
            untracked_changes,
            git_warnings: self.git_warnings.clone(),
            verification,
            sandboxed: self.latest_test.as_ref().map(|outcome| outcome.sandboxed),
            summary,
            memory: self.memory_used.clone(),
        })
    }

    fn authorize_action(&self, phase: Phase, action: &Action<'_>) -> Result<(), ToolRefusal> {
        self.authorize(phase, action, || approval_text(action))
    }

    /// Authorizes an edit or write whose result is `action`'s content; an approval dialog
    /// shows the diff from `before`.
    fn authorize_change(
        &self,
        phase: Phase,
        action: &Action<'_>,
        before: &str,
    ) -> Result<(), ToolRefusal> {
        self.authorize(phase, action, || {
            let after = match action {
                Action::Edit { content, .. } | Action::Write { content, .. } => content,
                _ => "",
            };
            format!("{}\n{}", approval_text(action), unified_diff(before, after))
        })
    }

    /// The policy decision alone, without asking.
    fn decision(&self, phase: Phase, action: &Action<'_>) -> Decision {
        let scope = Scope {
            tests: &self.verification,
            sandboxed: self.sandboxed,
        };
        policy::decide(phase, &scope, action, &self.ctx.host.dirty())
    }

    fn authorize(
        &self,
        phase: Phase,
        action: &Action<'_>,
        summary: impl FnOnce() -> String,
    ) -> Result<(), ToolRefusal> {
        self.check().map_err(|_| ToolRefusal::Interrupted)?;
        let scope = Scope {
            tests: &self.verification,
            sandboxed: self.sandboxed,
        };
        let decide = || policy::decide(phase, &scope, action, &self.ctx.host.dirty());
        match decide() {
            Decision::Allow => Ok(()),
            Decision::Deny(denial) => Err(denial.into()),
            Decision::Ask(reason) => {
                let key = policy::action_key(action);
                let summary = summary();
                let granted = self.ctx.approver.action(reason, &summary);
                self.emit(AgentEvent::Approval {
                    reason: approval_reason(reason),
                    summary,
                    granted,
                })
                .map_err(|_| ToolRefusal::WorkspaceError)?;
                self.check().map_err(|_| ToolRefusal::Interrupted)?;
                if !granted {
                    if let Ok(mut rejected) = self.rejected.lock() {
                        if rejected.len() < 16 {
                            rejected.push(approval_reason(reason).to_owned());
                        }
                    }
                    return Err(ToolRefusal::ApprovalDeclined);
                }
                match decide() {
                    Decision::Ask(current)
                        if current == reason && key == policy::action_key(action) =>
                    {
                        Ok(())
                    }
                    Decision::Deny(reason) => Err(reason.into()),
                    _ => Err(ToolRefusal::ApprovalDeclined),
                }
            }
        }
    }

    /// Both run_tests and final verification use the same immutable approved list.
    fn run_checks(
        &mut self,
        phase: Phase,
        checkpoint: Option<&mut Checkpoint>,
    ) -> Result<Value, ToolRefusal> {
        let checkpoint = checkpoint.ok_or(policy::Denial::NotInPhase)?;
        if self.verification.is_empty() {
            return Err(policy::Denial::TestsNotApproved.into());
        }
        self.latest_test = None;
        self.check_results.clear();
        self.verify_pending = false;
        let mut aggregate: Option<ArgvOutcome> = None;
        let mut results = Vec::new();
        for argv in self.verification.clone() {
            self.check().map_err(|_| ToolRefusal::Interrupted)?;
            if self.prepared_program.as_ref() != argv.first() {
                let view = self.ctx.verifier.prepare(
                    self.git_warnings.is_empty().then_some(argv.as_slice()),
                    self.network,
                    &mut |path| checkpoint.note_acl_grant(path),
                );
                self.sandboxed = view.sandboxed && self.git_warnings.is_empty();
                self.prepared_program = argv.first().cloned();
            }
            let mut result = self.execute_command(phase, &argv, true).inspect_err(|_| {
                self.latest_test = None;
            })?;
            let outcome = self.latest_test.take().ok_or(ToolRefusal::Interrupted)?;
            let cancelled = outcome.cancelled;
            self.check_results.push(json!({
                "command":crate::memory::store::learning::excerpt(&argv.join(" "),512),
                "exitCode":outcome.exit_code,"timedOut":outcome.timed_out,"cancelled":cancelled
            }));
            let sandboxed = outcome.sandboxed && aggregate.as_ref().is_none_or(|old| old.sandboxed);
            // A later success cannot mask an earlier failure.
            if cancelled
                || aggregate
                    .as_ref()
                    .is_none_or(|old| old.exit_code == Some(0) && !old.timed_out)
            {
                aggregate = Some(outcome);
            }
            if let Some(summary) = &mut aggregate {
                summary.sandboxed = sandboxed;
            }
            if self.verification.len() > 1 {
                for key in ["stdout", "stderr"] {
                    result[key] = json!(tail(result[key].as_str().unwrap_or(""), 1024));
                }
            }
            results.push(result);
            if cancelled {
                break;
            }
        }
        self.latest_test = aggregate;
        if self.verification.len() == 1 {
            results.into_iter().next().ok_or(ToolRefusal::Interrupted)
        } else {
            Ok(json!({"checks":results}))
        }
    }

    fn execute_command(
        &mut self,
        phase: Phase,
        argv: &[String],
        tests: bool,
    ) -> Result<Value, ToolRefusal> {
        let action = if tests {
            Action::RunTests { argv }
        } else {
            Action::RunCommand { argv }
        };
        self.authorize_action(phase, &action)?;
        if tests {
            self.emit(AgentEvent::Verifying)
                .map_err(|_| ToolRefusal::Interrupted)?;
        }
        let stopped = AtomicBool::new(false);
        let complete = AtomicBool::new(false);
        let (host, workspace, owner, id) = (
            self.ctx.host,
            self.ctx.workspace,
            self.ctx.owner,
            self.ctx.workspace_id,
        );
        let deadline = self.started + Duration::from_secs(self.limits.wall_clock_secs);
        // Where the sandbox cannot deny creating `.git` or hook config by name, compare the
        // workspace before and after each sandboxed test run.
        let watched = (tests && self.sandboxed && !sandbox::DENIES_HOOK_CREATION)
            .then(|| {
                let root = self
                    .registry()
                    .ok()?
                    .language_root(owner, id)
                    .ok()?
                    .to_path_buf();
                Some((sandbox::hook_entries(&root).ok(), root))
            })
            .flatten();
        let outcome = std::thread::scope(|threads| {
            let watcher = threads.spawn(|| {
                while !complete.load(Relaxed) {
                    let revoked = workspace
                        .registry()
                        .map_or(true, |registry| registry.language_root(owner, id).is_err());
                    if host.cancelled() || revoked || Instant::now() >= deadline {
                        stopped.store(true, Relaxed);
                        break;
                    }
                    std::thread::park_timeout(Duration::from_millis(50));
                }
            });
            let result = self.ctx.verifier.run(argv, tests, &stopped);
            complete.store(true, Relaxed);
            watcher.thread().unpark();
            result
        });
        let mut outcome = match outcome {
            Ok(outcome) => outcome,
            Err(_) => ArgvOutcome {
                exit_code: None,
                timed_out: false,
                cancelled: stopped.load(Relaxed),
                truncated: false,
                stdout: String::new(),
                stderr: "The command could not be started.".into(),
                sandboxed: tests && self.sandboxed,
            },
        };
        // Output reaches the model and the timeline only with credential values hidden.
        outcome.stdout = redact_output(&outcome.stdout);
        outcome.stderr = redact_output(&outcome.stderr);
        if tests {
            self.latest_test = Some(outcome.clone());
            self.verify_pending = false;
        } else {
            // An approved command can modify code outside of the edit tools.
            self.verify_pending = true;
        }
        self.emit(AgentEvent::Command {
            argv: argv.to_vec(),
            tests,
            outcome: outcome.clone(),
            network: !tests || self.network,
        })
        .map_err(|_| ToolRefusal::WorkspaceError)?;
        if let Some((before, root)) = watched {
            let created = match (before, sandbox::hook_entries(&root)) {
                (Some((before, _)), Ok((after, unreadable))) => {
                    let mut created = sandbox::created_hook_entries(&before, &after, &root);
                    // A directory the scan cannot read may hide one: fail closed, naming it.
                    // The warning makes later runs unsandboxed, so it is not repeated in a task.
                    created.extend(sandbox::created_hook_entries(
                        &Default::default(),
                        &unreadable,
                        &root,
                    ));
                    created
                }
                // Unknown counts as created: fail closed.
                _ => vec![".".into()],
            };
            let mut recorded = Ok(());
            if !created.is_empty() {
                // Git could run something the test planted, so later runs need approval, and
                // the Git panel refuses hook-running operations until the developer confirms.
                self.sandboxed = false;
                recorded = self
                    .registry()
                    .ok()
                    .and_then(|registry| crate::drafts::approved(&registry, owner, id).ok())
                    .ok_or(ToolRefusal::WorkspaceError)
                    .and_then(|(identity, _)| {
                        git_warning::record(self.ctx.app_data, &identity, &created)
                            .map_err(|_| ToolRefusal::WorkspaceError)
                    });
            }
            for relative_path in created {
                self.git_warnings.push(relative_path.clone());
                self.emit(AgentEvent::GitWarning { relative_path })
                    .map_err(|_| ToolRefusal::WorkspaceError)?;
            }
            recorded?;
        }
        let mut result = serde_json::to_value(outcome).map_err(|_| ToolRefusal::WorkspaceError)?;
        // The two streams together send at most the last 16 KiB of output.
        for key in ["stdout", "stderr"] {
            let text = result[key].as_str().unwrap_or("");
            result[key] = if crate::workspace::ask::excluded_content(text) {
                json!("")
            } else {
                json!(tail(text, OUTPUT_TAIL))
            };
        }
        Ok(result)
    }
}

/// The history's bytes as a request sends them: an Anthropic turn counts only its replayed
/// blocks, never its OpenAI-format copy.
fn prompt_bytes(messages: &[Value]) -> usize {
    messages
        .iter()
        .map(|message| match message.get("anthropic") {
            Some(native) => native.to_string().len(),
            None => message.to_string().len(),
        })
        .sum()
}

/// Keeps an Anthropic turn's blocks for verbatim replay.
fn keep_native(message: &mut Value, native: Option<Value>) {
    if let Some(native) = native {
        message["anthropic"] = native;
    }
}

/// The plan dialog's wording for a [`sandbox::preview_for_program`] result.
fn sandbox_statement(preview: Result<&str, &str>) -> SandboxView {
    match preview {
        Ok(mechanism) if cfg!(windows) => SandboxView {
            sandboxed: true,
            label: format!("Tests run sandboxed ({mechanism}) if the container can be set up; this can only be confirmed at run time. Any unsandboxed run will ask for approval first."),
        },
        Ok(mechanism) => SandboxView {
            sandboxed: true,
            label: format!("Tests run sandboxed ({mechanism}). A self-check confirms this before the first run; if it fails, each run will ask for approval first."),
        },
        Err(reason) => SandboxView {
            sandboxed: false,
            label: format!("Tests run unsandboxed — each run will ask for approval ({reason})."),
        },
    }
}

fn stop_code(reason: &ReviewReason) -> &'static str {
    match reason {
        ReviewReason::Cancelled => "cancelled",
        ReviewReason::Limit { limit } => limit,
        _ => "failed",
    }
}

fn phase_error(reason: ReviewReason) -> AgentError {
    match reason {
        ReviewReason::Cancelled => AgentError::Cancelled,
        ReviewReason::Failed { code } => code,
        _ => AgentError::InvalidRequest,
    }
}

fn approval_reason(reason: AskReason) -> &'static str {
    match reason {
        AskReason::BuildConfigEdit => "buildConfigEdit",
        AskReason::Rename => "rename",
        AskReason::Delete => "delete",
        AskReason::UnsandboxedTests => "unsandboxedTests",
        AskReason::Command(_) => "command",
        AskReason::McpCall => "mcpCall",
    }
}

fn approval_text(action: &Action<'_>) -> String {
    let text = match action {
        Action::Write { path, .. } | Action::Edit { path, .. } | Action::Delete { path } => {
            json!(path)
        }
        Action::Rename { from, to } => json!({"from":from,"to":to}),
        Action::RunTests { argv } | Action::RunCommand { argv } => json!(argv),
        _ => Value::Null,
    };
    let visible = ask::cloud::dialog_text(&text.to_string());
    let mut chars = visible.chars();
    let mut summary: String = chars.by_ref().take(599).collect();
    if chars.next().is_some() {
        summary.push('…');
    }
    summary
}

const DIFF_LINES: usize = 60;
const DIFF_LINE_CHARS: usize = 300;
const DIFF_CONTEXT: usize = 3;

/// A one-hunk unified diff of `before` → `after`: the common leading and trailing lines are
/// trimmed to three lines of context. Bounded to [`DIFF_LINES`] lines with a marker.
fn unified_diff(before: &str, after: &str) -> String {
    let (old, new): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = prefix.saturating_sub(DIFF_CONTEXT);
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let trailing = suffix.min(DIFF_CONTEXT);
    let range = |count: usize| {
        let first = if count == 0 { start } else { start + 1 };
        format!("{first},{count}")
    };
    let old_count = old_end + trailing - start;
    let new_count = new_end + trailing - start;
    let lines: Vec<String> = old[start..prefix]
        .iter()
        .map(|line| format!(" {line}"))
        .chain(old[prefix..old_end].iter().map(|line| format!("-{line}")))
        .chain(new[prefix..new_end].iter().map(|line| format!("+{line}")))
        .chain(
            old[old_end..old_end + trailing]
                .iter()
                .map(|line| format!(" {line}")),
        )
        .collect();
    let mut diff = format!("@@ -{} +{} @@", range(old_count), range(new_count));
    for line in lines.iter().take(DIFF_LINES) {
        diff.push('\n');
        let mut chars = line.chars();
        diff.extend(chars.by_ref().take(DIFF_LINE_CHARS));
        if chars.next().is_some() {
            diff.push('…');
        }
    }
    if lines.len() > DIFF_LINES {
        diff.push_str(&format!(
            "\n… diff truncated: {} more lines",
            lines.len() - DIFF_LINES
        ));
    }
    diff
}

/// Replaces the rest of the line after `NAME=` or `NAME:` with `[redacted]` when the name
/// mentions a token, secret, key, password or credential, in any case. When that value is
/// empty, the immediately following line (a YAML or wrapped value) is redacted after its
/// indentation instead.
pub(crate) fn redact_output(text: &str) -> String {
    const KEY: &str = r#"(?i)(\b[A-Z0-9_]*(?:TOKEN|SECRET|KEY|PASSWORD|PASSWD|CREDENTIAL)[A-Z0-9_]*["']?[ \t]*[=:][ \t]*)"#;
    static CREDENTIAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(&format!(r"{KEY}\S[^\r\n]*")).expect("built-in credential pattern")
    });
    static EMPTY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(&format!("{KEY}$")).expect("built-in credential pattern")
    });
    let mut redacted = String::with_capacity(text.len());
    let mut value_follows = false;
    for line in text.split_inclusive('\n') {
        let (body, end) = line.split_at(line.trim_end_matches(['\r', '\n']).len());
        let value = body.trim_start();
        if value_follows && !value.is_empty() {
            redacted.push_str(&body[..body.len() - value.len()]);
            redacted.push_str("[redacted]");
        } else {
            redacted.push_str(&CREDENTIAL.replace_all(body, "${1}[redacted]"));
        }
        redacted.push_str(end);
        value_follows = EMPTY.is_match(body);
    }
    redacted
}

fn tail(text: &str, bytes: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(bytes))..]
}
