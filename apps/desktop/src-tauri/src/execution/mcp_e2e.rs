//! The agent calling real MCP servers end to end: `run_task` with a scripted model, a real
//! `McpService` running `fake-mcp.js basic` (stdio) and `FakeHttpMcp`, and stubbed approvals.

use super::mcp_client_tests::{
    ended, wait_until, Approver, Declining, FakeHttpMcp, Harness, Liveness, Workspace, DEADLINE,
};
use crate::agent::{
    mcp::{McpHost, McpServerScope, McpServiceHost, McpToolView, UNVERIFIED},
    model::Endpoint,
    policy::AskReason,
    task::{
        run_task, Approver as TaskApprover, ArgvVerifier, Host, TaskContext, TEST_MCP_CALL_SECS,
    },
    AgentError, AgentEvent, CloudScope, Limits, PlanAdjustments, PlanView, ReviewDecision,
    SandboxView,
};
use crate::ask::fake_server::Script;
use crate::mcp::{
    approval::McpApprover,
    secrets::{self, tests::Memory},
    store::{SecretKind, SecretName, ServerDefinition, Transport, WorkspaceAccess},
    tools::{self, ToolRule, ToolRuleEntry},
    McpError, McpService, ServerState, CALL_TIMEOUT, INIT_TIMEOUT,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::async_runtime::block_on;
use uuid::Uuid;

/// The agent's developer: approves the task scope, the plan, and every MCP call whose
/// arguments do not say "declined".
#[derive(Default)]
struct Panel<'a> {
    /// Runs inside each approval dialog, before the answer.
    on_action: Option<Box<dyn Fn() + Send + Sync + 'a>>,
    /// Runs when the plan is approved.
    on_plan: Option<Box<dyn Fn() + Send + Sync + 'a>>,
    events: Mutex<Vec<Value>>,
    cancelled: AtomicBool,
    prompts: Mutex<Vec<String>>,
    scoped: Mutex<Vec<McpServerScope>>,
    planned: Mutex<Vec<McpToolView>>,
    verification: Option<Vec<String>>,
    decision: Option<ReviewDecision>,
}

impl Panel<'_> {
    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    fn mcp_calls(&self) -> Vec<Value> {
        let events = self.events();
        events
            .into_iter()
            .filter(|e| e["kind"] == "mcpCall")
            .collect()
    }
}

impl Host for Panel<'_> {
    fn emit(&self, event: AgentEvent) -> Result<(), AgentError> {
        let event = serde_json::to_value(event).unwrap();
        self.events.lock().unwrap().push(event);
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.cancelled.load(SeqCst)
    }
    fn dirty(&self) -> HashSet<String> {
        HashSet::new()
    }
    fn plan_adjustments(&self) -> Result<PlanAdjustments, AgentError> {
        Ok(PlanAdjustments {
            additional_verification: vec![],
            verification: self.verification.clone(),
            allow_network: false,
        })
    }
    fn review_decision(&self) -> Result<ReviewDecision, AgentError> {
        Ok(self.decision.unwrap_or(ReviewDecision::Keep))
    }
}

impl TaskApprover for Panel<'_> {
    fn task_scope(
        &self,
        cloud: Option<&CloudScope>,
        mcp: &[McpServerScope],
        _: Option<&crate::memory::MemorySection>,
    ) -> bool {
        assert!(cloud.is_none());
        *self.scoped.lock().unwrap() = mcp.to_vec();
        true
    }
    fn plan(
        &self,
        _: &PlanView,
        _: &[Vec<String>],
        _: &SandboxView,
        _: bool,
        _: &Limits,
        _: Option<&CloudScope>,
        mcp: &[McpToolView],
    ) -> bool {
        *self.planned.lock().unwrap() = mcp.to_vec();
        if let Some(hook) = &self.on_plan {
            hook();
        }
        true
    }
    fn action(&self, reason: AskReason, summary: &str) -> bool {
        if self.verification.is_some() && reason == AskReason::UnsandboxedTests {
            return true;
        }
        assert_eq!(reason, AskReason::McpCall, "{summary}");
        self.prompts.lock().unwrap().push(summary.into());
        if let Some(hook) = &self.on_action {
            hook();
        }
        !summary.contains("declined")
    }
    fn overwrite_after_agent(&self, path: &str) -> bool {
        panic!("unexpected overwrite approval for {path}");
    }
}

fn call(function: &str, arguments: Value) -> Value {
    json!({"tool_calls":[{"type":"function","function":{"name":function,"arguments":arguments.to_string()}}]})
}

fn plan() -> Value {
    call(
        "submit_plan",
        json!({"summary":"Use the issue tracker","steps":["Search"],"files":[]}),
    )
}

fn finish() -> Value {
    call("finish", json!({"summary":"Done"}))
}

/// Sets `def`'s enabled flag in the workspace, as the panel's toggle does in the store.
fn set_enabled(harness: &Harness, workspace: &Workspace, def: &ServerDefinition, enabled: bool) {
    let key = crate::drafts::approved(
        &workspace.service.registry().unwrap(),
        &workspace.owner,
        &workspace.id,
    )
    .unwrap()
    .0;
    harness
        .store
        .update_workspace(&key, |stored| {
            stored.servers.entry(def.id).or_default().enabled = enabled;
            Ok(())
        })
        .unwrap();
}

/// Enables `def` in the workspace with `rules`, bound to the discovered tool versions.
fn enable(
    harness: &Harness,
    workspace: &Workspace,
    def: &ServerDefinition,
    rules: &[(&str, ToolRule)],
) {
    let key = crate::drafts::approved(
        &workspace.service.registry().unwrap(),
        &workspace.owner,
        &workspace.id,
    )
    .unwrap()
    .0;
    let cache = tools::cached(&harness.store, def.id);
    harness
        .store
        .update_workspace(&key, |stored| {
            let server = stored.servers.entry(def.id).or_default();
            server.enabled = true;
            for (tool, rule) in rules {
                let identity = cache.tools.iter().find(|t| t.name == *tool).unwrap();
                let entry = ToolRuleEntry {
                    rule: *rule,
                    identity: identity.identity.clone(),
                    changed: false,
                };
                server.tools.insert((*tool).to_owned(), entry);
            }
            Ok(())
        })
        .unwrap();
}

struct Run<'a> {
    harness: &'a Harness,
    workspace: &'a Workspace,
    service: &'a McpService,
    approver: &'a dyn McpApprover,
    init_timeout: Duration,
}

impl<'a> Run<'a> {
    fn new(harness: &'a Harness, workspace: &'a Workspace, service: &'a McpService) -> Self {
        Self {
            harness,
            workspace,
            service,
            approver: &Approver,
            init_timeout: INIT_TIMEOUT,
        }
    }

    fn host(&self) -> McpServiceHost<'_> {
        McpServiceHost::new(
            self.service,
            self.harness
                .ctx(self.workspace, self.approver, self.init_timeout),
        )
    }

    /// The function name the task will use for `tool`.
    fn function(&self, tool: &str) -> String {
        let toolset = self.host().toolset();
        toolset
            .tools
            .iter()
            .find(|view| view.tool == tool)
            .unwrap()
            .function
            .clone()
    }

    fn run(&self, panel: &Panel<'_>, script: Vec<Value>) -> (Result<(), AgentError>, Vec<String>) {
        let script = Script::new(script);
        let app_data = tempfile::tempdir().unwrap();
        let task = Uuid::new_v4();
        let mut verifier = {
            let registry = self.workspace.service.registry().unwrap();
            ArgvVerifier::new(task, &registry, &self.workspace.owner, &self.workspace.id).unwrap()
        };
        let mcp = self.host();
        let result = block_on(run_task(TaskContext {
            task_id: task,
            owner: &self.workspace.owner,
            workspace_id: &self.workspace.id,
            workspace: &self.workspace.service,
            app_data: app_data.path(),
            endpoint: Endpoint::local(&script.url, None).unwrap(),
            cloud: None,
            request: "Triage the open issues",
            host: panel,
            approver: panel,
            verifier: &mut verifier,
            mcp: &mcp,
            memory: None,
            replay: None,
        }));
        (result, script.requests())
    }
}

/// `(server, tool, status or failure code)` of each timeline entry.
fn timeline(panel: &Panel<'_>) -> Vec<(String, String, String)> {
    panel
        .mcp_calls()
        .iter()
        .map(|entry| {
            let outcome = &entry["outcome"];
            let status = outcome["code"]
                .as_str()
                .or(outcome["status"].as_str())
                .unwrap();
            (
                entry["server"].as_str().unwrap().to_owned(),
                entry["tool"].as_str().unwrap().to_owned(),
                status.to_owned(),
            )
        })
        .collect()
}

fn refused(panel: &Panel<'_>) -> Vec<String> {
    panel
        .events()
        .iter()
        .filter(|event| event["kind"] == "refused")
        .map(|event| event["reason"].as_str().unwrap().to_owned())
        .collect()
}

fn review_reason(panel: &Panel<'_>) -> Value {
    let events = panel.events();
    events
        .iter()
        .find(|e| e["kind"] == "review")
        .expect("review reached")["reason"]
        .clone()
}

#[test]
fn discovery_allow_ask_deny_change_bound_timeout_crash_cancel() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let stdio = harness.server(&["basic"]);
    let http = FakeHttpMcp::start(false);
    let remote = ServerDefinition {
        id: Uuid::new_v4(),
        name: "Http".into(),
        transport: Transport::Http {
            url: http.url().to_string(),
        },
        secrets: Vec::new(),
        workspace_access: WorkspaceAccess::None,
    };
    for def in [&stdio, &remote] {
        harness.store.save_definition(def).unwrap();
        let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
        block_on(service.discover(&ctx, def)).unwrap();
    }
    enable(
        &harness,
        &workspace,
        &stdio,
        &[
            ("search_issues", ToolRule::Allow),
            ("create_issue", ToolRule::Ask),
        ],
    );
    enable(
        &harness,
        &workspace,
        &remote,
        &[("echo", ToolRule::Allow), ("write", ToolRule::Off)],
    );
    let run = Run::new(&harness, &workspace, &service);
    let (search, create, echo, write) = (
        run.function("search_issues"),
        run.function("create_issue"),
        run.function("echo"),
        run.function("write"),
    );
    let panel = Panel::default();
    TEST_MCP_CALL_SECS.set(Some(2));
    let (result, requests) = run.run(
        &panel,
        vec![
            plan(),
            call(&search, json!({"query":"open"})),
            call(&create, json!({"title":"a"})),
            call(&create, json!({"title":"declined"})),
            call(&write, json!({"path":"x"})),
            call(&search, json!({"mode":"change"})),
            call(&echo, json!({"query":"between"})),
            call(&search, json!({"query":"after change"})),
            call(&search, json!({"mode":"big"})),
            call(&create, json!({"mode":"hang"})),
            call(&create, json!({"mode":"crash"})),
            call(&search, json!({"query":"after crash"})),
            finish(),
        ],
    );
    TEST_MCP_CALL_SECS.set(None);
    assert_eq!(result, Ok(()));
    assert_eq!(review_reason(&panel), json!({"kind":"finished"}));

    // Consent named both servers though the model is local; the plan listed every tool.
    let scoped = panel.scoped.lock().unwrap().clone();
    assert_eq!(
        scoped
            .iter()
            .map(|s| (s.name.as_str(), s.remote))
            .collect::<Vec<_>>(),
        [("Fake", false), ("Http", true)]
    );
    let planned = panel.planned.lock().unwrap().clone();
    let mut rules: Vec<_> = planned.iter().map(|v| (v.tool.as_str(), v.rule)).collect();
    rules.sort_by_key(|(tool, _)| *tool);
    assert_eq!(
        rules,
        [
            ("create_issue", ToolRule::Ask),
            ("echo", ToolRule::Allow),
            // The snapshot caps Allow on a local server not known to run sandboxed.
            (
                "search_issues",
                if cfg!(windows) {
                    ToolRule::Ask
                } else {
                    ToolRule::Allow
                }
            ),
            ("write", ToolRule::Off),
        ]
    );

    let fake = |tool: &str, status: &str| ("Fake".to_owned(), tool.to_owned(), status.to_owned());
    let web = |tool: &str, status: &str| ("Http".to_owned(), tool.to_owned(), status.to_owned());
    assert_eq!(
        timeline(&panel),
        [
            fake("search_issues", "ok"),
            fake("create_issue", "ok"),
            fake("create_issue", "declined"),
            web("write", "denied"),
            fake("search_issues", "ok"),
            web("echo", "ok"),
            fake("search_issues", "ok"),
            fake("search_issues", "ok"),
            fake("create_issue", "MCP_TIMEOUT"),
            fake("create_issue", "MCP_UNAVAILABLE"),
            fake("search_issues", "MCP_UNAVAILABLE"),
        ]
    );
    assert_eq!(
        refused(&panel),
        [
            "APPROVAL_DECLINED",
            "MCP_TOOL_OFF",
            "MCP_TIMEOUT",
            "MCP_UNAVAILABLE",
            "MCP_UNAVAILABLE"
        ]
    );
    let calls = panel.mcp_calls();
    for (index, entry) in calls.iter().enumerate() {
        let sent = entry["sentBytes"].as_u64().unwrap() as usize;
        // Nothing reaches a denied or declined call, or the crashed server's next one.
        match entry["outcome"]["status"].as_str().unwrap() {
            "denied" | "declined" => assert_eq!(sent, 0),
            _ if index == calls.len() - 1 => assert_eq!(sent, 0),
            _ => assert_eq!(sent, entry["arguments"].as_str().unwrap().len()),
        }
    }
    // list_changed dropped search_issues to Ask for the rest of the task, reported once.
    let changed: Vec<_> = panel
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "mcpToolChanged")
        .collect();
    assert_eq!(
        changed,
        [json!({"kind":"mcpToolChanged","server":"Fake","tool":"search_issues","rule":"ask"})]
    );
    let rules: Vec<_> = calls.iter().map(|e| e["rule"].as_str().unwrap()).collect();
    if !cfg!(windows) {
        assert_eq!(
            rules,
            ["allow", "ask", "ask", "off", "allow", "allow", "ask", "ask", "ask", "ask", "ask"]
        );
        let prompts = panel.prompts.lock().unwrap().clone();
        let tools: Vec<_> = prompts
            .iter()
            .map(|p| p.lines().nth(1).unwrap().to_owned())
            .collect();
        assert_eq!(
            tools,
            [
                "Tool: create_issue",
                "Tool: create_issue",
                "Tool: search_issues",
                "Tool: search_issues",
                "Tool: create_issue",
                "Tool: create_issue",
                // The crashed server's last call is unavailable before any dialog.
            ]
        );
    }
    // The big result reached the model truncated with the marker.
    let big = &calls[7]["outcome"];
    assert_eq!(big["truncated"], true);
    assert_eq!(big["resultBytes"], 200 * 1024);
    assert!(requests
        .iter()
        .any(|request| request.contains("[Turing truncated this result: ")));
    assert!(!requests
        .iter()
        .any(|request| request.contains("RESULT_TOO_LARGE")));
    // The crashed server stayed down for the rest of the task.
    assert!(matches!(
        service.state(&workspace.id, stdio.id),
        ServerState::Failed {
            error: McpError::ServerFailed,
            ..
        }
    ));
    service.stop_all();
}

/// A task whose stdio server `search_issues` is allowed, with the server already discovered.
fn allowed_search(
    harness: &Harness,
    workspace: &Workspace,
    service: &McpService,
    def: &ServerDefinition,
) {
    harness.store.save_definition(def).unwrap();
    let ctx = harness.ctx(workspace, &Approver, INIT_TIMEOUT);
    block_on(service.discover(&ctx, def)).unwrap();
    enable(
        harness,
        workspace,
        def,
        &[("search_issues", ToolRule::Allow)],
    );
}

#[test]
fn issue_lookup_drives_verified_changes_that_can_be_kept_or_rolled_back() {
    for decision in [ReviewDecision::Keep, ReviewDecision::RollBack] {
        let harness = Harness::new();
        let workspace = Workspace::open("main");
        let service = McpService::default();
        let def = harness.server(&["basic"]);
        allowed_search(&harness, &workspace, &service, &def);
        let root = workspace
            .service
            .registry()
            .unwrap()
            .workspace_path(&workspace.owner, &workspace.id)
            .unwrap()
            .to_owned();
        let file = root.join("math.cjs");
        std::fs::write(&file, "module.exports = (a, b) => a + b;\n").unwrap();
        std::fs::write(
            root.join("verify.cjs"),
            "const test = require('node:test');\nconst assert = require('node:assert/strict');\ntest('subtract', () => assert.equal(require('./math.cjs')(5, 2), 3));\n",
        )
        .unwrap();

        let run = Run::new(&harness, &workspace, &service);
        let panel = Panel {
            verification: Some(vec!["node".into(), "--test".into(), "verify.cjs".into()]),
            decision: Some(decision),
            ..Panel::default()
        };
        let (result, requests) = run.run(
            &panel,
            vec![
                call(
                    "submit_plan",
                    json!({
                        "summary":"Fix subtraction in the issue",
                        "steps":["Search issues", "Edit math.cjs", "Verify subtraction"],
                        "files":["math.cjs"],
                    }),
                ),
                call(&run.function("search_issues"), json!({"query":"subtract"})),
                call(
                    "edit_file",
                    json!({"path":"math.cjs","old":"a + b","new":"a - b"}),
                ),
                call("run_tests", json!({})),
                finish(),
            ],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            timeline(&panel),
            [("Fake".into(), "search_issues".into(), "ok".into())]
        );
        assert!(requests
            .iter()
            .any(|request| request.contains("Fixture issue: math.cjs should subtract")));
        let events = panel.events();
        let review = events
            .iter()
            .find(|event| event["kind"] == "review")
            .unwrap();
        assert_eq!(review["verification"], json!({"status":"passed"}));
        assert_eq!(review["files"][0]["relativePath"], "math.cjs");
        assert_eq!(
            review["files"][0]["after"],
            "module.exports = (a, b) => a - b;\n"
        );
        let expected = if decision == ReviewDecision::Keep {
            "-"
        } else {
            "+"
        };
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("module.exports = (a, b) => a {expected} b;\n"),
        );
        service.stop_all();
    }
}

#[test]
fn cancelling_during_an_mcp_call_stops_the_task() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run::new(&harness, &workspace, &service);
    let search = run.function("search_issues");
    let panel = Panel::default();
    let data = harness.data(def.id);
    let (result, _) = std::thread::scope(|threads| {
        threads.spawn(|| {
            wait_until("the call to reach the server", || {
                data.join("hanging").exists()
            });
            panel.cancelled.store(true, SeqCst);
        });
        run.run(&panel, vec![plan(), call(&search, json!({"mode":"hang"}))])
    });
    assert_eq!(result, Ok(()));
    assert_eq!(review_reason(&panel), json!({"kind":"cancelled"}));
    // The server was told: rmcp sent notifications/cancelled for the abandoned request.
    wait_until("notifications/cancelled", || {
        data.join("cancelled").exists()
    });
    let calls = panel.mcp_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["outcome"], json!({"status":"interrupted"}));
    assert_eq!(calls[0]["sentBytes"], r#"{"mode":"hang"}"#.len());
    service.stop_all();
}

#[test]
fn closing_the_workspace_mid_call_stops_the_server_and_ends_the_call() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let liveness = Liveness::new();
    let def = harness.server(&["basic", &liveness.port(), "server"]);
    allowed_search(&harness, &workspace, &service, &def);
    let (_, stream) = liveness.accept_live();
    let run = Run::new(&harness, &workspace, &service);
    let search = run.function("search_issues");
    let panel = Panel::default();
    let data = harness.data(def.id);
    let (result, _) = std::thread::scope(|threads| {
        threads.spawn(|| {
            wait_until("the call to reach the server", || {
                data.join("hanging").exists()
            });
            // What `workspace_close` does.
            workspace
                .service
                .registry()
                .unwrap()
                .close(&workspace.owner, &workspace.id)
                .unwrap();
            service.stop_workspace(&workspace.id);
        });
        run.run(&panel, vec![plan(), call(&search, json!({"mode":"hang"}))])
    });
    assert!(ended(&stream), "the server process outlived its workspace");
    assert_eq!(
        review_reason(&panel),
        json!({"kind":"failed","code":"WORKSPACE_DENIED"}),
        "{result:?}"
    );
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
}

#[test]
fn secret_values_are_redacted_from_results_errors_and_stderr() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let memory = Arc::new(Memory::default());
    let service = McpService::with_secrets(Arc::clone(&memory));
    let secret = "e2e-secret-value-42";
    let mut def = harness.server(&["basic"]);
    let name = SecretName {
        kind: SecretKind::Env,
        name: "MCP_KEY".into(),
    };
    def.secrets.push(name.clone());
    secrets::set(memory.as_ref(), def.id, &name, secret).unwrap();
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run::new(&harness, &workspace, &service);
    let search = run.function("search_issues");
    let panel = Panel::default();
    let (result, requests) = run.run(
        &panel,
        vec![plan(), call(&search, json!({"mode":"secret"})), finish()],
    );
    assert_eq!(result, Ok(()));
    let calls = panel.mcp_calls();
    assert_eq!(calls[0]["outcome"]["summary"], "key is [redacted]");
    assert!(requests
        .iter()
        .any(|request| request.contains("key is [redacted]")));
    for text in requests.iter().chain(
        panel
            .events()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .iter(),
    ) {
        assert!(!text.contains(secret), "secret leaked: {text}");
    }
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    wait_until("the secret stderr line", || {
        connection
            .stderr_tail()
            .iter()
            .any(|line| line.contains("[redacted]"))
    });
    let tail = connection.stderr_tail();
    assert!(tail.iter().all(|line| !line.contains(secret)), "{tail:?}");
    service.stop_all();
}

fn arguments(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn never() -> bool {
    false
}

#[test]
fn a_change_just_before_an_allowed_call_refuses_it() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run::new(&harness, &workspace, &service);
    let host = run.host();
    let toolset = host.toolset();
    let old = &toolset
        .lookup(&run.function("search_issues"))
        .unwrap()
        .identity;
    let call = |identity: &str, mode: &str| {
        block_on(host.call(
            def.id,
            "search_issues",
            identity,
            arguments(json!({ "mode": mode })),
            CALL_TIMEOUT,
            &never,
        ))
    };
    // The server changes the tool right after this call; nothing re-checked in between.
    call(old, "change").unwrap();
    assert_eq!(call(old, "plain").err(), Some(McpError::ToolChanged));
    // The task's next check reports the new version, which then runs.
    let current = block_on(host.changed(def.id)).unwrap().unwrap();
    let new = &current
        .iter()
        .find(|(tool, _)| tool == "search_issues")
        .unwrap()
        .1;
    assert_ne!(new, old);
    assert!(call(new, "plain").is_ok());
    service.stop_all();
}

#[test]
fn a_call_is_checked_against_its_own_session_not_the_shared_cache() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run::new(&harness, &workspace, &service);
    let host = run.host();
    let toolset = host.toolset();
    let listed = toolset
        .lookup(&run.function("search_issues"))
        .unwrap()
        .identity
        .clone();
    let call = |identity: &str| {
        block_on(host.call(
            def.id,
            "search_issues",
            identity,
            arguments(json!({ "mode": "plain" })),
            CALL_TIMEOUT,
            &never,
        ))
    };
    call(&listed).unwrap();
    // Another workspace's session of this server lists a different version into the cache.
    let mut cache = harness.store.cache(def.id).unwrap();
    let other = crate::mcp::tools::tool_identity("search_issues", "Another version", &json!({}));
    cache
        .tools
        .iter_mut()
        .find(|tool| tool.name == "search_issues")
        .unwrap()
        .identity
        .clone_from(&other);
    harness.store.save_cache(def.id, &cache).unwrap();
    // This task's session still serves the version it listed, and only that one.
    assert_eq!(call(&other).err(), Some(McpError::ToolChanged));
    assert!(call(&listed).is_ok());
    service.stop_all();
}

#[test]
fn a_tool_list_that_fails_after_a_change_leaves_every_tool_unverified() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run::new(&harness, &workspace, &service);
    let host = run.host();
    let toolset = host.toolset();
    let identity = |tool: &str| {
        toolset
            .lookup(&run.function(tool))
            .unwrap()
            .identity
            .clone()
    };
    let call = |tool: &str, identity: &str| {
        block_on(host.call(
            def.id,
            tool,
            identity,
            arguments(json!({ "mode": "change-then-fail-list" })),
            CALL_TIMEOUT,
            &never,
        ))
    };
    call("search_issues", &identity("search_issues")).unwrap();
    // The stale cache would still say create_issue is unchanged; it is not trusted.
    let mut current = block_on(host.changed(def.id)).unwrap().unwrap();
    current.sort();
    assert_eq!(
        current,
        [
            ("create_issue".to_owned(), UNVERIFIED.to_owned()),
            ("search_issues".to_owned(), UNVERIFIED.to_owned()),
        ]
    );
    assert_eq!(block_on(host.changed(def.id)), Ok(None));
    assert_eq!(
        call("create_issue", &identity("create_issue")).err(),
        Some(McpError::ToolChanged)
    );
    // The task asks before every such call; the host then sends it.
    assert!(call("create_issue", UNVERIFIED).is_ok());
    service.stop_all();
}

#[test]
fn a_change_while_the_dialog_is_open_refuses_the_approved_call() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    block_on(service.discover(&ctx, &def)).unwrap();
    enable(
        &harness,
        &workspace,
        &def,
        &[("search_issues", ToolRule::Ask)],
    );
    let run = Run::new(&harness, &workspace, &service);
    let search = run.function("search_issues");
    let first = AtomicBool::new(true);
    let panel = Panel {
        // While the first dialog is open, the server changes the tool.
        on_action: Some(Box::new(|| {
            if first.swap(false, SeqCst) {
                std::thread::scope(|threads| {
                    threads
                        .spawn(|| {
                            let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
                            let connection = block_on(service.connection(&ctx, &def)).unwrap();
                            block_on(connection.call_tool(
                                "search_issues",
                                arguments(json!({ "mode": "change" })),
                                CALL_TIMEOUT,
                                &never,
                            ))
                            .unwrap();
                        })
                        .join()
                        .unwrap();
                });
            }
        })),
        ..Panel::default()
    };
    let (result, _) = run.run(
        &panel,
        vec![
            plan(),
            call(&search, json!({"query":"a"})),
            call(&search, json!({"query":"b"})),
            finish(),
        ],
    );
    assert_eq!(result, Ok(()));
    assert_eq!(refused(&panel), ["TOOL_CHANGED"]);
    let calls = panel.mcp_calls();
    assert_eq!(
        calls[0]["outcome"],
        json!({"status":"failed","code":"TOOL_CHANGED"})
    );
    assert_eq!(calls[0]["sentBytes"], 0);
    assert_eq!(calls[1]["outcome"]["status"], "ok");
    // The new version was reported and approved on its own.
    assert_eq!(panel.prompts.lock().unwrap().len(), 2);
    let changed = panel
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "mcpToolChanged")
        .count();
    assert_eq!(changed, 1);
    service.stop_all();
}

#[test]
fn a_declined_server_start_is_not_asked_again_in_the_task() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let discovering = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    block_on(discovering.discover(&ctx, &def)).unwrap();
    discovering.stop_all();
    enable(
        &harness,
        &workspace,
        &def,
        &[
            ("search_issues", ToolRule::Ask),
            ("create_issue", ToolRule::Ask),
        ],
    );
    // This task's start finds no sandbox and asks; the developer declines.
    let service = McpService::forcing_unsandboxed();
    let declining = Declining(AtomicUsize::new(0));
    let run = Run {
        approver: &declining,
        ..Run::new(&harness, &workspace, &service)
    };
    let (search, create) = (run.function("search_issues"), run.function("create_issue"));
    let panel = Panel::default();
    let (result, _) = run.run(
        &panel,
        vec![
            plan(),
            call(&search, json!({})),
            call(&create, json!({})),
            call(&search, json!({})),
            finish(),
        ],
    );
    assert_eq!(result, Ok(()));
    assert_eq!(declining.0.load(SeqCst), 1);
    assert!(panel.prompts.lock().unwrap().is_empty());
    assert_eq!(refused(&panel), ["MCP_UNAVAILABLE"; 3]);
    service.stop_all();
}

#[test]
fn cancelling_while_a_server_starts_stops_the_task() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let mut def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let discovering = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    block_on(discovering.discover(&ctx, &def)).unwrap();
    discovering.stop_all();
    enable(
        &harness,
        &workspace,
        &def,
        &[("search_issues", ToolRule::Allow)],
    );
    // Same server, now never answering `initialize`.
    if let Transport::Stdio { args, .. } = &mut def.transport {
        args[1] = "never-init".into();
    }
    harness.store.save_definition(&def).unwrap();
    let service = McpService::default();
    let run = Run {
        init_timeout: DEADLINE * 2,
        ..Run::new(&harness, &workspace, &service)
    };
    let search = run.function("search_issues");
    let panel = Panel::default();
    let started = Instant::now();
    let (result, _) = std::thread::scope(|threads| {
        threads.spawn(|| {
            wait_until("the server start", || {
                service.state(&workspace.id, def.id) == ServerState::Starting
            });
            panel.cancelled.store(true, SeqCst);
        });
        run.run(&panel, vec![plan(), call(&search, json!({}))])
    });
    assert!(started.elapsed() < DEADLINE, "the start ignored the cancel");
    assert_eq!(result, Ok(()));
    assert_eq!(review_reason(&panel), json!({"kind":"cancelled"}));
    let calls = panel.mcp_calls();
    assert_eq!(calls[0]["outcome"], json!({"status":"interrupted"}));
    assert_eq!(calls[0]["sentBytes"], 0);
    service.stop_all();
}

#[test]
fn a_server_disabled_after_the_plan_is_not_started_by_the_task() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let discovering = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    block_on(discovering.discover(&ctx, &def)).unwrap();
    discovering.stop_all();
    enable(
        &harness,
        &workspace,
        &def,
        &[
            ("search_issues", ToolRule::Allow),
            ("create_issue", ToolRule::Ask),
        ],
    );
    let service = McpService::default();
    let run = Run::new(&harness, &workspace, &service);
    let (search, create) = (run.function("search_issues"), run.function("create_issue"));
    let panel = Panel {
        on_plan: Some(Box::new(|| set_enabled(&harness, &workspace, &def, false))),
        ..Panel::default()
    };
    let (result, _) = run.run(
        &panel,
        vec![
            plan(),
            call(&search, json!({})),
            call(&create, json!({})),
            finish(),
        ],
    );
    assert_eq!(result, Ok(()));
    assert!(panel.prompts.lock().unwrap().is_empty());
    assert_eq!(refused(&panel), ["MCP_UNAVAILABLE"; 2]);
    assert_eq!(
        timeline(&panel),
        [
            (
                "Fake".into(),
                "search_issues".into(),
                "MCP_UNAVAILABLE".into()
            ),
            (
                "Fake".into(),
                "create_issue".into(),
                "MCP_UNAVAILABLE".into()
            ),
        ]
    );
    assert!(panel.mcp_calls().iter().all(|c| c["sentBytes"] == 0));
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
    service.stop_all();
}

#[test]
fn a_server_disabled_while_the_dialog_is_open_gets_no_call() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let discovering = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    block_on(discovering.discover(&ctx, &def)).unwrap();
    discovering.stop_all();
    enable(
        &harness,
        &workspace,
        &def,
        &[("search_issues", ToolRule::Ask)],
    );
    let service = McpService::default();
    let run = Run::new(&harness, &workspace, &service);
    let search = run.function("search_issues");
    let panel = Panel {
        on_action: Some(Box::new(|| set_enabled(&harness, &workspace, &def, false))),
        ..Panel::default()
    };
    let (result, _) = run.run(&panel, vec![plan(), call(&search, json!({})), finish()]);
    assert_eq!(result, Ok(()));
    assert_eq!(panel.prompts.lock().unwrap().len(), 1);
    assert_eq!(refused(&panel), ["MCP_UNAVAILABLE"]);
    let calls = panel.mcp_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["outcome"]["code"], "MCP_UNAVAILABLE");
    assert_eq!(calls[0]["sentBytes"], 0);
    service.stop_all();
}
