//! Process-spawning tests for the MCP client and server lifecycle, against the scripted
//! `mcp_fixtures/fake-mcp.js` stdio server and the in-process `FakeHttpMcp`.

use super::sandbox::{isolated_tempdir, ServerProfile};
use super::session::{resolve_server_program, ServerProcess, SessionSpec};
use crate::mcp::{
    approval::McpApprover,
    client::Connection,
    store::{CwdMode, McpStore, ServerDefinition, Transport, WorkspaceAccess},
    McpError, McpService, ServerState, StartContext, CALL_TIMEOUT, INIT_TIMEOUT, MAX_RESULT_BYTES,
};
use crate::workspace::WorkspaceService;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::async_runtime::block_on;
use uuid::Uuid;

const FAKE_MCP: &str = include_str!("mcp_fixtures/fake-mcp.js");
/// Bounds waits for things that do happen; CI hosts can be several times slower.
pub(super) const DEADLINE: Duration = Duration::from_secs(60);
const LONG: Duration = CALL_TIMEOUT;

/// Node runs sandboxed on macOS and Linux; Windows has no sandbox for Node, so it asks.
pub(super) fn allow_unsandboxed(reason: &str) -> bool {
    assert!(
        cfg!(windows) || std::env::var_os("TURING_CI_REQUIRE_SANDBOX").is_none(),
        "asked to run unsandboxed: {reason}"
    );
    true
}

pub(super) struct Approver;

impl McpApprover for Approver {
    fn unsandboxed_start(&self, _def: &ServerDefinition, reason: &str) -> bool {
        allow_unsandboxed(reason)
    }
}

/// Approves every unsandboxed start, for services that force one.
struct Approving;

impl McpApprover for Approving {
    fn unsandboxed_start(&self, _def: &ServerDefinition, _reason: &str) -> bool {
        true
    }
}

pub(super) struct Declining(pub(super) AtomicUsize);

impl McpApprover for Declining {
    fn unsandboxed_start(&self, _def: &ServerDefinition, _reason: &str) -> bool {
        self.0.fetch_add(1, SeqCst);
        false
    }
}

/// Holds the first start inside its approval until released; later starts go straight on.
struct Gated {
    calls: AtomicUsize,
    entered: Mutex<mpsc::Sender<()>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl McpApprover for Gated {
    fn unsandboxed_start(&self, _def: &ServerDefinition, _reason: &str) -> bool {
        if self.calls.fetch_add(1, SeqCst) == 0 {
            self.entered.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(DEADLINE).unwrap();
        }
        true
    }
}

pub(super) fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

pub(super) struct Workspace {
    pub(super) service: WorkspaceService,
    pub(super) owner: String,
    pub(super) id: String,
    _folder: tempfile::TempDir,
}

impl Workspace {
    pub(super) fn open(owner: &str) -> Self {
        let folder = isolated_tempdir();
        let service = WorkspaceService::for_window(owner);
        let id = service
            .registry()
            .unwrap()
            .register(owner, folder.path())
            .unwrap()
            .id;
        Self {
            service,
            owner: owner.to_owned(),
            id,
            _folder: folder,
        }
    }
}

pub(super) struct Harness {
    _root: tempfile::TempDir,
    pub(super) store: McpStore,
    node: PathBuf,
}

impl Harness {
    pub(super) fn new() -> Self {
        let root = isolated_tempdir();
        Self {
            store: McpStore::open(root.path()).unwrap(),
            node: resolve_server_program("node").expect("node on PATH"),
            _root: root,
        }
    }

    /// A fake-mcp server whose script lives in its data directory, readable by the sandbox.
    pub(super) fn server(&self, args: &[&str]) -> ServerDefinition {
        let id = Uuid::new_v4();
        let script = self.data(id).join("fake-mcp.js");
        fs::write(&script, FAKE_MCP).unwrap();
        let mut argv = vec![script.to_str().unwrap().to_owned()];
        argv.extend(args.iter().map(|arg| (*arg).to_owned()));
        let def = ServerDefinition {
            id,
            name: "Fake".into(),
            transport: Transport::Stdio {
                program: self.node.to_str().unwrap().to_owned(),
                args: argv,
                cwd: CwdMode::DataDir,
            },
            secrets: Vec::new(),
            workspace_access: WorkspaceAccess::None,
        };
        // Saved, so a start finds it still current (`ctx` enables it).
        self.store.save_definition(&def).unwrap();
        def
    }

    pub(super) fn data(&self, id: Uuid) -> PathBuf {
        self.store.data_dir(id).unwrap()
    }

    pub(super) fn ctx<'a>(
        &'a self,
        workspace: &'a Workspace,
        approver: &'a dyn McpApprover,
        init_timeout: Duration,
    ) -> StartContext<'a> {
        // A start re-reads that its server is still enabled: enable every saved server here.
        if let Ok(registry) = workspace.service.registry() {
            if let Ok((key, _)) =
                crate::drafts::approved(&registry, &workspace.owner, &workspace.id)
            {
                let ids: Vec<_> = self
                    .store
                    .definitions()
                    .unwrap()
                    .iter()
                    .map(|d| d.id)
                    .collect();
                self.store
                    .update_workspace(&key, |settings| {
                        for id in ids {
                            settings.servers.entry(id).or_default().enabled = true;
                        }
                        Ok(())
                    })
                    .unwrap();
            }
        }
        StartContext {
            store: &self.store,
            owner: &workspace.owner,
            workspace_id: &workspace.id,
            registry: &workspace.service,
            approver,
            init_timeout,
        }
    }

    /// Starts `def` directly (not through `McpService`), with `env` as its declared secrets.
    fn process(&self, def: &ServerDefinition, env: &[(String, String)]) -> ServerProcess {
        let Transport::Stdio { args, .. } = &def.transport else {
            unreachable!()
        };
        let data = self.data(def.id);
        let temp = self._root.path().join(format!("temp-{}", def.id));
        fs::create_dir(&temp).unwrap();
        let cwd = cap_std::fs::Dir::open_ambient_dir(&data, cap_std::ambient_authority()).unwrap();
        ServerProcess::start(
            SessionSpec {
                session_id: Uuid::new_v4(),
                program: &self.node,
                args,
                cwd: &cwd,
                cwd_path: &data,
                profile: ServerProfile {
                    data: &data,
                    temp: &temp,
                    workspace: None,
                },
                env,
                record_grant: &mut |_| Ok(()),
            },
            &allow_unsandboxed,
        )
        .unwrap()
    }
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn names(tools: &[rmcp::model::Tool]) -> Vec<&str> {
    tools.iter().map(|tool| tool.name.as_ref()).collect()
}

fn never() -> bool {
    false
}

/// Servers started with its port hold a connection to it while they live.
pub(super) struct Liveness(TcpListener);

impl Liveness {
    pub(super) fn new() -> Self {
        Self(TcpListener::bind("127.0.0.1:0").unwrap())
    }

    pub(super) fn port(&self) -> String {
        self.0.local_addr().unwrap().port().to_string()
    }

    /// The next server's connection and the tag it sent, or `None` when that server had
    /// already ended: Windows resets a queued connection whose process died (WSAECONNRESET from
    /// `accept`, or from the tag read), and the reset discards the tag.
    fn accept(&self) -> Option<(String, TcpStream)> {
        self.0.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + DEADLINE;
        let mut stream = loop {
            match self.0.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no server connected");
                    thread::sleep(Duration::from_millis(50));
                }
                Err(error) if reset(&error) => return None,
                Err(error) => panic!("{error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut tag = Vec::new();
        let mut byte = [0];
        loop {
            match stream.read(&mut byte) {
                Ok(1) if byte[0] == b'\n' => break,
                Ok(1) => tag.push(byte[0]),
                // Closed before the whole tag arrived: the server ended.
                Ok(_) => return None,
                Err(error) if reset(&error) => return None,
                Err(error) => panic!("reading the server's tag: {error}"),
            }
        }
        Some((String::from_utf8(tag).unwrap(), stream))
    }

    /// The next server's connection, which must still be live.
    pub(super) fn accept_live(&self) -> (String, TcpStream) {
        self.accept()
            .expect("the server ended before its connection was accepted")
    }
}

fn reset(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
    )
}

/// Whether the server holding `stream` has ended (its socket closed), without waiting.
fn ended_now(stream: &TcpStream) -> bool {
    stream.set_nonblocking(true).unwrap();
    let ended = match (&*stream).read(&mut [0; 16]) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::WouldBlock,
    };
    stream.set_nonblocking(false).unwrap();
    ended
}

/// Waits for the server holding `stream` to end.
pub(super) fn ended(stream: &TcpStream) -> bool {
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    match (&*stream).read(&mut [0; 16]) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => !matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ),
    }
}

#[test]
fn stdio_initialize_and_list_tools() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    // Tauri's async commands need `Send` futures.
    fn send<T: Send>(future: T) -> T {
        future
    }
    let connection = block_on(send(service.connection(&ctx, &def))).unwrap();
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Ready);
    let tools = block_on(connection.list_tools()).unwrap();
    assert_eq!(names(&tools), ["create_issue", "search_issues"]);
    // A second request reuses the running server.
    let again = block_on(service.connection(&ctx, &def)).unwrap();
    assert!(Arc::ptr_eq(&connection, &again));
    service.stop_all();
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
    assert!(!connection.alive());
}

#[test]
fn http_initialize_list_and_call() {
    let server = FakeHttpMcp::start(false);
    let headers = vec![("Authorization".to_owned(), "Bearer http-secret".to_owned())];
    let connection = block_on(Connection::connect_http(server.url(), headers, LONG)).unwrap();
    assert_eq!(connection.sandbox(), None);
    let tools = block_on(connection.list_tools()).unwrap();
    assert_eq!(names(&tools), ["echo", "write"]);
    let outcome =
        block_on(connection.call_tool("echo", args(json!({ "query": "bug" })), LONG, &never))
            .unwrap();
    assert_eq!(outcome.text, r#"{"query":"bug"}"#);
    assert!(!outcome.is_error);
    let posts = server.posts();
    assert!(posts.len() >= 3, "{posts:?}");
    for headers in &posts {
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer http-secret")
        );
    }
    block_on(connection.close());

    let redirecting = FakeHttpMcp::start(true);
    let refused = block_on(Connection::connect_http(
        redirecting.url(),
        Vec::new(),
        LONG,
    ));
    assert_eq!(refused.err(), Some(McpError::ProtocolError));
    assert!(redirecting.paths().iter().all(|path| path == "/mcp"));
}

#[test]
fn secret_headers_never_go_through_a_proxy() {
    let server = FakeHttpMcp::start(false);
    // A proxy that accepts but never answers: a request sent there would hang the start.
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", proxy.local_addr().unwrap());
    let builder = reqwest::Client::builder().proxy(reqwest::Proxy::all(address).unwrap());
    let headers = vec![("Authorization".to_owned(), "Bearer http-secret".to_owned())];
    let connection = block_on(Connection::connect_http_with(
        builder,
        server.url(),
        headers,
        LONG,
    ))
    .unwrap();
    assert_eq!(
        names(&block_on(connection.list_tools()).unwrap()),
        ["echo", "write"]
    );
    proxy.set_nonblocking(true).unwrap();
    assert!(
        matches!(proxy.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock),
        "a request went to the proxy"
    );
    block_on(connection.close());
}

#[test]
fn a_workspace_closed_while_a_caller_waits_to_start_gets_no_server() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let liveness = Liveness::new();
    let def = harness.server(&["basic", &liveness.port(), "s"]);
    // Forced unsandboxed, so the first start pauses inside its approval.
    let service = McpService::forcing_unsandboxed();
    let (entered, started) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let approver = Gated {
        calls: AtomicUsize::new(0),
        entered: Mutex::new(entered),
        release: Mutex::new(released),
    };
    let ctx = harness.ctx(&workspace, &approver, INIT_TIMEOUT);
    thread::scope(|scope| {
        let first = scope.spawn(|| block_on(service.connection(&ctx, &def)));
        started.recv_timeout(DEADLINE).unwrap();
        // The second caller passed the workspace check and now waits for the start gate.
        let second = scope.spawn(|| block_on(service.connection(&ctx, &def)));
        wait_until("the second caller to wait for the gate", || {
            service.start_waiters(&workspace.id, def.id) == 2
        });
        // What workspace_close does.
        workspace
            .service
            .registry()
            .unwrap()
            .close(&workspace.owner, &workspace.id)
            .unwrap();
        service.stop_workspace(&workspace.id);
        release.send(()).unwrap();
        // The closed workspace wins over "stopped while starting".
        assert_eq!(first.join().unwrap().err(), Some(McpError::WorkspaceDenied));
        assert_eq!(
            second.join().unwrap().err(),
            Some(McpError::WorkspaceDenied)
        );
    });
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
    assert_eq!(approver.calls.load(SeqCst), 1);
    liveness.0.set_nonblocking(true).unwrap();
    assert_eq!(
        liveness.0.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let logs = fs::read_dir(harness.store.grants_dir()).unwrap();
    assert_eq!(logs.count(), 0);
}

#[test]
fn init_timeout_moves_the_server_to_failed() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["never-init"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, Duration::from_secs(2));
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::InitTimeout));
    assert!(matches!(
        service.state(&workspace.id, def.id),
        ServerState::Failed {
            error: McpError::InitTimeout,
            ..
        }
    ));
}

#[test]
fn oversized_or_garbage_stdout_fails_the_server_cleanly() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let liveness = Liveness::new();
    let def = harness.server(&["garbage", &liveness.port(), "garbage"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::ProtocolError));
    assert!(matches!(
        service.state(&workspace.id, def.id),
        ServerState::Failed {
            error: McpError::ProtocolError,
            ..
        }
    ));
    if let Some((tag, stream)) = liveness.accept() {
        assert_eq!(tag, "garbage");
        assert!(ended(&stream), "the server process is still running");
    }
}

#[test]
fn a_crash_during_a_call_marks_failed_with_stderr_tail() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    let error = block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "crash" })),
        LONG,
        &never,
    ))
    .err();
    assert_eq!(error, Some(McpError::ServerFailed));
    wait_until("the crash's stderr line", || {
        matches!(
            service.state(&workspace.id, def.id),
            ServerState::Failed { error: McpError::ServerFailed, stderr }
                if stderr.iter().any(|line| line.contains("crashing on purpose"))
        )
    });
    // Restart on demand.
    let restarted = block_on(service.connection(&ctx, &def)).unwrap();
    assert!(restarted.alive());
    service.stop(&workspace.id, def.id);
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
    assert!(!restarted.alive());
}

#[test]
fn call_timeout_cancels_the_request() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    let error = block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "hang" })),
        Duration::from_secs(2),
        &never,
    ))
    .err();
    assert_eq!(error, Some(McpError::CallTimeout));
    let cancelled = harness.data(def.id).join("cancelled");
    wait_until("notifications/cancelled", || cancelled.exists());
    service.stop_all();
}

#[test]
fn interruption_cancels_promptly() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    let polls = AtomicUsize::new(0);
    let interrupted = || polls.fetch_add(1, SeqCst) > 0;
    let error = block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "hang" })),
        Duration::from_secs(3600),
        &interrupted,
    ))
    .err();
    assert_eq!(error, Some(McpError::Cancelled));
    let cancelled = harness.data(def.id).join("cancelled");
    wait_until("notifications/cancelled", || cancelled.exists());
    // The connection stays usable.
    let outcome = block_on(connection.call_tool("search_issues", Map::new(), LONG, &never));
    assert_eq!(outcome.unwrap().text, "{}");
    service.stop_all();
}

#[test]
fn results_are_bounded_with_a_marker() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    let outcome = block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "big" })),
        LONG,
        &never,
    ))
    .unwrap();
    let marker = format!(
        "\n[Turing truncated this result: {} bytes omitted]",
        200 * 1024 - MAX_RESULT_BYTES
    );
    assert!(outcome.truncated);
    assert_eq!(outcome.result_bytes, 200 * 1024);
    assert_eq!(outcome.text.len(), MAX_RESULT_BYTES + marker.len());
    assert!(outcome.text.ends_with(&marker));
    assert_eq!(outcome.sent_bytes, r#"{"mode":"big"}"#.len());
    service.stop_all();
}

#[test]
fn results_and_stderr_are_redacted_with_the_server_secrets() {
    let harness = Harness::new();
    let def = harness.server(&["basic"]);
    let secret = "mcp-secret-value-123".to_owned();
    let process = harness.process(&def, &[("MCP_KEY".to_owned(), secret.clone())]);
    let connection = block_on(Connection::connect_stdio(
        process,
        vec![secret.clone()],
        LONG,
    ))
    .unwrap();
    let outcome = block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "secret" })),
        LONG,
        &never,
    ))
    .unwrap();
    assert_eq!(outcome.text, "key is [redacted]");
    wait_until("the secret stderr line", || {
        !connection.stderr_tail().is_empty()
    });
    let tail = connection.stderr_tail();
    assert!(tail.iter().all(|line| !line.contains(&secret)), "{tail:?}");
    assert!(
        tail.iter().any(|line| line.contains("[redacted]")),
        "{tail:?}"
    );
    block_on(connection.close());
}

#[test]
fn list_changed_sets_the_flag() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let connection = block_on(service.connection(&ctx, &def)).unwrap();
    let before = block_on(connection.list_tools()).unwrap();
    assert!(!connection.take_list_changed());
    block_on(connection.call_tool(
        "search_issues",
        args(json!({ "mode": "change" })),
        LONG,
        &never,
    ))
    .unwrap();
    wait_until("tools/list_changed", || connection.take_list_changed());
    assert!(!connection.take_list_changed());
    let after = block_on(connection.list_tools()).unwrap();
    let description = |tools: &[rmcp::model::Tool]| tools[1].description.clone();
    assert_ne!(description(&before), description(&after));
    service.stop_all();
}

#[test]
fn a_start_refuses_a_server_disabled_or_edited_since_the_caller_read_it() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::forcing_unsandboxed();
    let approver = Declining(AtomicUsize::new(0));
    let ctx = harness.ctx(&workspace, &approver, LONG);
    let key = crate::drafts::approved(
        &workspace.service.registry().unwrap(),
        &workspace.owner,
        &workspace.id,
    )
    .unwrap()
    .0;

    // Disabled while the caller waited for the start gate.
    harness
        .store
        .update_workspace(&key, |settings| {
            settings.servers.get_mut(&def.id).unwrap().enabled = false;
            Ok(())
        })
        .unwrap();
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::Cancelled));

    // Re-enabled, but edited: the caller's copy is stale.
    let ctx = harness.ctx(&workspace, &approver, LONG);
    let edited = ServerDefinition {
        name: "Edited".into(),
        ..def.clone()
    };
    harness.store.save_definition(&edited).unwrap();
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::Cancelled));

    // Neither reached the unsandboxed-start approval, so no process was started.
    assert_eq!(approver.0.load(SeqCst), 0);
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
}

#[test]
fn declined_unsandboxed_start_maps_to_unsandboxed_declined() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::forcing_unsandboxed();
    let approver = Declining(AtomicUsize::new(0));
    let ctx = harness.ctx(&workspace, &approver, LONG);
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::UnsandboxedDeclined));
    assert_eq!(approver.0.load(SeqCst), 1);
    assert_eq!(service.state(&workspace.id, def.id), ServerState::Stopped);
    // Nothing is left to recover: the session's grant log is gone.
    let grants = harness.store.grants_dir();
    assert_eq!(fs::read_dir(grants).unwrap().count(), 0);
}

#[test]
fn a_closed_workspace_cannot_start_servers() {
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    let service = McpService::default();
    workspace
        .service
        .registry()
        .unwrap()
        .close(&workspace.owner, &workspace.id)
        .unwrap();
    let ctx = harness.ctx(&workspace, &Approver, INIT_TIMEOUT);
    let error = block_on(service.connection(&ctx, &def)).err();
    assert_eq!(error, Some(McpError::WorkspaceDenied));
}

#[test]
fn stop_server_stop_workspace_and_stop_all_end_every_process() {
    let harness = Harness::new();
    let (a, b) = (Workspace::open("window-a"), Workspace::open("window-b"));
    let liveness = Liveness::new();
    let port = liveness.port();
    let x = harness.server(&["basic", &port, "x"]);
    let y = harness.server(&["basic", &port, "y"]);
    let service = McpService::default();
    let mut sockets: HashMap<String, Vec<TcpStream>> = HashMap::new();
    for workspace in [&a, &b] {
        let ctx = harness.ctx(workspace, &Approver, LONG);
        for def in [&x, &y] {
            block_on(service.connection(&ctx, def)).unwrap();
            let (tag, stream) = liveness.accept_live();
            sockets.entry(tag).or_default().push(stream);
        }
    }
    assert_eq!(sockets["x"].len(), 2);
    assert_eq!(sockets["y"].len(), 2);

    service.stop_server(x.id);
    assert!(sockets["x"].iter().all(ended));
    assert!(!sockets["y"].iter().any(ended_now));
    for workspace in [&a, &b] {
        assert_eq!(service.state(&workspace.id, x.id), ServerState::Stopped);
        assert_eq!(service.state(&workspace.id, y.id), ServerState::Ready);
    }

    service.stop_workspace(&a.id);
    assert_eq!(service.state(&a.id, y.id), ServerState::Stopped);
    assert_eq!(service.state(&b.id, y.id), ServerState::Ready);
    wait_until("workspace a's server to end", || {
        sockets["y"]
            .iter()
            .filter(|stream| ended_now(stream))
            .count()
            == 1
    });

    service.stop_all();
    assert!(sockets["y"].iter().all(ended));
    assert_eq!(service.state(&b.id, y.id), ServerState::Stopped);
    assert_eq!(fs::read_dir(harness.store.grants_dir()).unwrap().count(), 0);
}

/// A streamable-HTTP MCP server on loopback: JSON replies to POSTs, 202 to notifications and
/// 405 to anything else. It records each POST's headers and every request path.
pub(super) struct FakeHttpMcp {
    port: u16,
    posts: Arc<Mutex<Vec<HashMap<String, String>>>>,
    paths: Arc<Mutex<Vec<String>>>,
}

impl FakeHttpMcp {
    /// `redirect` answers every request with a 307 to `/evil`.
    pub(super) fn start(redirect: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let posts = Arc::default();
        let paths = Arc::default();
        let (thread_posts, thread_paths) = (Arc::clone(&posts), Arc::clone(&paths));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (posts, paths) = (Arc::clone(&thread_posts), Arc::clone(&thread_paths));
                thread::spawn(move || {
                    let _ = serve_http(stream, redirect, &posts, &paths);
                });
            }
        });
        Self { port, posts, paths }
    }

    pub(super) fn url(&self) -> reqwest::Url {
        format!("http://127.0.0.1:{}/mcp", self.port)
            .parse()
            .unwrap()
    }

    pub(super) fn posts(&self) -> Vec<HashMap<String, String>> {
        self.posts.lock().unwrap().clone()
    }

    pub(super) fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

type Shared<T> = Arc<Mutex<Vec<T>>>;

fn serve_http(
    stream: TcpStream,
    redirect: bool,
    posts: &Shared<HashMap<String, String>>,
    paths: &Shared<String>,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line)? == 0 {
            return Ok(());
        }
        let mut parts = request_line.split_whitespace();
        let (method, path) = (
            parts.next().unwrap_or_default().to_owned(),
            parts.next().unwrap_or_default().to_owned(),
        );
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let length = headers
            .get("content-length")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        paths.lock().unwrap().push(path);
        let (status, extra, reply) = if redirect {
            ("307 Temporary Redirect", "Location: /evil\r\n", None)
        } else if method != "POST" {
            ("405 Method Not Allowed", "", None)
        } else {
            posts.lock().unwrap().push(headers);
            match http_reply(&serde_json::from_slice(&body).unwrap_or_default()) {
                Some(reply) => ("200 OK", "Content-Type: application/json\r\n", Some(reply)),
                None => ("202 Accepted", "", None),
            }
        };
        let body = reply.map(|reply| reply.to_string()).unwrap_or_default();
        write!(
            writer,
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        writer.flush()?;
    }
}

/// The JSON-RPC reply to `request`, or `None` for a notification.
fn http_reply(request: &Value) -> Option<Value> {
    let id = request.get("id")?.clone();
    let params = request.get("params").cloned().unwrap_or_default();
    let text = |text: String| json!({ "content": [{ "type": "text", "text": text }] });
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "fake-http-mcp", "version": "1.0.0" },
        }),
        "tools/list" => json!({ "tools": [
            { "name": "echo", "description": "Echo", "inputSchema": { "type": "object" } },
            { "name": "write", "description": "Write", "inputSchema": { "type": "object" } },
        ] }),
        "tools/call" if params["name"] == "write" => text("ok".into()),
        "tools/call" => text(params["arguments"].to_string()),
        _ => {
            return Some(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": "Method not found" },
            }))
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

#[test]
fn a_fresh_start_rechecks_cached_tools() {
    use crate::mcp::{
        store::{ServerCache, WorkspaceMcp, WorkspaceServer},
        tools::{ToolInfo, ToolRule, ToolRuleEntry},
    };
    let harness = Harness::new();
    let workspace = Workspace::open("main");
    let def = harness.server(&["basic"]);
    harness.store.save_definition(&def).unwrap();
    let key = crate::drafts::approved(
        &workspace.service.registry().unwrap(),
        &workspace.owner,
        &workspace.id,
    )
    .unwrap()
    .0;
    // Cached from an earlier run, when search_issues had another description and was allowed.
    let schema = json!({ "type": "object", "properties": { "query": { "type": "string" } } });
    let old = crate::mcp::tools::tool_identity("search_issues", "Search issues (old)", &schema);
    let stale = ToolInfo {
        name: "search_issues".into(),
        title: None,
        description: "Search issues (old)".into(),
        input_schema: schema,
        annotations: None,
        identity: old.clone(),
    };
    harness
        .store
        .save_cache(
            def.id,
            &ServerCache {
                tools: vec![stale],
                sandboxed: Some(true),
                sandbox_label: None,
            },
        )
        .unwrap();
    let allowed = ToolRuleEntry {
        rule: ToolRule::Allow,
        identity: old.clone(),
        changed: false,
    };
    let mut rules = WorkspaceMcp::default();
    rules.servers.insert(
        def.id,
        WorkspaceServer {
            enabled: true,
            tools: [
                ("search_issues".to_owned(), allowed.clone()),
                ("removed".to_owned(), allowed),
            ]
            .into(),
        },
    );
    harness.store.save_workspace(&key, &rules).unwrap();

    // Forced unsandboxed, so the recorded sandbox state does not depend on the host.
    let service = McpService::forcing_unsandboxed();
    let ctx = harness.ctx(&workspace, &Approving, INIT_TIMEOUT);
    block_on(service.connection(&ctx, &def)).unwrap();

    let server = &harness.store.workspace(&key).unwrap().servers[&def.id];
    assert!(server.enabled);
    let entry = &server.tools["search_issues"];
    assert_eq!(entry.rule, ToolRule::Ask);
    assert!(entry.changed);
    assert_ne!(entry.identity, old);
    assert_eq!(
        server.tools.keys().collect::<Vec<_>>(),
        ["create_issue", "search_issues"]
    );
    let cache = crate::mcp::tools::cached(&harness.store, def.id);
    let names: Vec<_> = cache.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["create_issue", "search_issues"]);
    assert_eq!(cache.tools[1].identity, entry.identity);
    assert_eq!(cache.sandboxed, Some(false));
    assert_eq!(cache.sandbox_label.as_deref(), Some("forced by a test"));

    // discover on the running server lists the same tools and leaves the rules alone.
    let tools = block_on(service.discover(&ctx, &def)).unwrap();
    assert_eq!(tools, cache.tools);
    service.stop_all();
}
