//! The agent calling real MCP servers end to end: `run_task` with a scripted model, a real
//! `McpService` running `fake-mcp.js basic` (stdio) and `FakeHttpMcp`, and stubbed approvals.

use super::mcp_client_tests::{
    ended, wait_until, Approver, FakeHttpMcp, Harness, Liveness, Workspace,
};
use crate::agent::{
    mcp::{McpHost, McpServerScope, McpServiceHost, McpToolView},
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
    secrets::{self, tests::Memory},
    store::{SecretKind, SecretName, ServerDefinition, Transport, WorkspaceAccess},
    tools::{self, ToolRule, ToolRuleEntry},
    McpError, McpService, ServerState, INIT_TIMEOUT,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
};
use tauri::async_runtime::block_on;
use uuid::Uuid;

/// The agent's developer: approves the task scope, the plan, and every MCP call whose
/// arguments do not say "declined".
#[derive(Default)]
struct Panel {
    events: Mutex<Vec<Value>>,
    cancelled: AtomicBool,
    prompts: Mutex<Vec<String>>,
    scoped: Mutex<Vec<McpServerScope>>,
    planned: Mutex<Vec<McpToolView>>,
}

impl Panel {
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

impl Host for Panel {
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
            verification: None,
            allow_network: false,
        })
    }
    fn review_decision(&self) -> Result<ReviewDecision, AgentError> {
        Ok(ReviewDecision::Keep)
    }
}

impl TaskApprover for Panel {
    fn task_scope(&self, cloud: Option<&CloudScope>, mcp: &[McpServerScope]) -> bool {
        assert!(cloud.is_none());
        *self.scoped.lock().unwrap() = mcp.to_vec();
        true
    }
    fn plan(
        &self,
        _: &PlanView,
        _: Option<&[String]>,
        _: &SandboxView,
        _: bool,
        _: &Limits,
        _: Option<&CloudScope>,
        mcp: &[McpToolView],
    ) -> bool {
        *self.planned.lock().unwrap() = mcp.to_vec();
        true
    }
    fn action(&self, reason: AskReason, summary: &str) -> bool {
        assert_eq!(reason, AskReason::McpCall, "{summary}");
        self.prompts.lock().unwrap().push(summary.into());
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
}

impl Run<'_> {
    fn host(&self) -> McpServiceHost<'_> {
        McpServiceHost::new(
            self.service,
            self.harness.ctx(self.workspace, &Approver, INIT_TIMEOUT),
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

    fn run(&self, panel: &Panel, script: Vec<Value>) -> (Result<(), AgentError>, Vec<String>) {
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
        }));
        (result, script.requests())
    }
}

/// `(server, tool, status or failure code)` of each timeline entry.
fn timeline(panel: &Panel) -> Vec<(String, String, String)> {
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

fn refused(panel: &Panel) -> Vec<String> {
    panel
        .events()
        .iter()
        .filter(|event| event["kind"] == "refused")
        .map(|event| event["reason"].as_str().unwrap().to_owned())
        .collect()
}

fn review_reason(panel: &Panel) -> Value {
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
    let run = Run {
        harness: &harness,
        workspace: &workspace,
        service: &service,
    };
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
    for entry in &calls {
        let sent = entry["sentBytes"].as_u64().unwrap() as usize;
        match entry["outcome"]["status"].as_str().unwrap() {
            "denied" | "declined" => assert_eq!(sent, 0),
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
        [json!({"kind":"mcpToolChanged","server":"Fake","tool":"search_issues"})]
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
                "Tool: search_issues",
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
fn cancelling_during_an_mcp_call_stops_the_task() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let service = McpService::default();
    let def = harness.server(&["basic"]);
    allowed_search(&harness, &workspace, &service, &def);
    let run = Run {
        harness: &harness,
        workspace: &workspace,
        service: &service,
    };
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
    assert!(panel.mcp_calls().is_empty());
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
    let run = Run {
        harness: &harness,
        workspace: &workspace,
        service: &service,
    };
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
    let run = Run {
        harness: &harness,
        workspace: &workspace,
        service: &service,
    };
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
