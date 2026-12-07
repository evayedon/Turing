//! MCP server definitions, secrets, URL rules, redaction, and the server lifecycle (v0.4).

pub(crate) mod approval;
pub(crate) mod client;
pub(crate) mod grants;
pub(crate) mod redact;
pub(crate) mod secrets;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod url;

use crate::{
    execution::{
        sandbox::ServerProfile,
        session::{resolve_server_program, ServerProcess, SessionSpec, StderrTail},
        ExecutionError,
    },
    workspace::WorkspaceService,
};
use approval::McpApprover;
use client::Connection;
use grants::GrantLog;
use serde::Serialize;
use std::{
    cell::Cell,
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};
use store::{CwdMode, McpStore, SecretKind, ServerDefinition, Transport};
use uuid::Uuid;

/// Most server definitions one device keeps.
pub(crate) const MAX_SERVERS: usize = 32;
/// Longest a server may take to answer `initialize` (and, later, `tools/list`).
pub(crate) const INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest one tool call may run.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest tool result passed on; the rest is cut with a marker.
pub(crate) const MAX_RESULT_BYTES: usize = 64 * 1024;
/// Largest JSON-RPC message a server may send (one stdio line, or one HTTP body or event).
pub(crate) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum McpError {
    InvalidDefinition,
    InvalidUrl,
    InvalidSecretName,
    CredentialStore,
    SecretMissing,
    NotFound,
    WorkspaceDenied,
    TooMany,
    StartFailed,
    InitTimeout,
    ServerFailed,
    ProtocolError,
    CallTimeout,
    Cancelled,
    ApprovalDeclined,
    UnsandboxedDeclined,
    /// B1: Allow is refused on a local server that runs unsandboxed.
    AllowUnavailable,
    /// Workspace access cannot be granted on this OS.
    GrantUnavailable,
    ImportInvalid,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerState {
    Stopped,
    Starting,
    Ready,
    Failed {
        error: McpError,
        stderr: Vec<String>,
    },
}

/// What a start needs. Data, cache and grant paths always come from `store`.
pub(crate) struct StartContext<'a> {
    pub store: &'a McpStore,
    pub owner: &'a str,
    pub workspace_id: &'a str,
    pub registry: &'a WorkspaceService,
    pub approver: &'a dyn McpApprover,
    pub init_timeout: Duration,
}

/// A running server: its connection, its grant log, and its temp directory.
struct Session {
    connection: Arc<Connection>,
    grants: Option<GrantLog>,
    _temp: Option<tempfile::TempDir>,
}

impl Session {
    fn stop(self) {
        let paths = self
            .grants
            .as_ref()
            .map(|log| log.paths().to_vec())
            .unwrap_or_default();
        // A log whose grants could not be revoked stays, so recovery retries them.
        if self.connection.terminate(&paths).is_ok() {
            if let Some(log) = self.grants {
                let _ = log.finish();
            }
        }
    }
}

enum Slot {
    Starting,
    Ready(Session),
    Failed { error: McpError, stderr: StderrTail },
}

type Key = (String, Uuid);

/// One window's MCP server sessions: one per workspace and server, started lazily.
#[derive(Default)]
pub(crate) struct McpService {
    slots: Mutex<HashMap<Key, Slot>>,
    /// One start at a time per workspace and server.
    starts: Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>,
    #[cfg(test)]
    force_unsandboxed: bool,
}

impl McpService {
    /// How many callers hold this server's start gate or wait for it.
    #[cfg(test)]
    pub(crate) fn start_waiters(&self, workspace_id: &str, id: Uuid) -> usize {
        lock(&self.starts)
            .get(&(workspace_id.to_owned(), id))
            .map_or(0, |gate| Arc::strong_count(gate) - 1)
    }

    #[cfg(test)]
    pub(crate) fn forcing_unsandboxed() -> Self {
        Self {
            force_unsandboxed: true,
            ..Self::default()
        }
    }

    /// The server's connection, started if it is not running. The start (sandbox probe,
    /// spawn and any approval) blocks the polling thread, so drive this from a blocking one.
    pub(crate) async fn connection(
        &self,
        ctx: &StartContext<'_>,
        def: &ServerDefinition,
    ) -> Result<Arc<Connection>, McpError> {
        self.recover_grants_once(ctx.store);
        if !workspace_open(ctx) {
            return Err(McpError::WorkspaceDenied);
        }
        def.validate()?;
        let key = (ctx.workspace_id.to_owned(), def.id);
        let gate = Arc::clone(lock(&self.starts).entry(key.clone()).or_default());
        let _start = gate.lock().await;
        if let Some(Slot::Ready(session)) = lock(&self.slots).get(&key) {
            if session.connection.alive() {
                return Ok(Arc::clone(&session.connection));
            }
        }
        // Restart on demand: whatever is left of a failed session goes first.
        self.stop_where(|candidate| *candidate == key);
        lock(&self.slots).insert(key.clone(), Slot::Starting);
        let started = self.start(ctx, def).await;
        let mut slots = lock(&self.slots);
        // Checked again under the lock: the workspace may have closed while this caller waited
        // for the gate or started, after its close already stopped this workspace's sessions.
        let open = workspace_open(ctx);
        let starting = matches!(slots.get(&key), Some(Slot::Starting));
        if !open || !starting {
            // Never keep a server for a closed workspace, or one stopped while starting.
            if starting {
                slots.remove(&key);
            }
            drop(slots);
            if let Ok(session) = started {
                session.stop();
            }
            return Err(if open {
                McpError::Cancelled
            } else {
                McpError::WorkspaceDenied
            });
        }
        match started {
            Ok(session) => {
                let connection = Arc::clone(&session.connection);
                slots.insert(key, Slot::Ready(session));
                Ok(connection)
            }
            Err((McpError::UnsandboxedDeclined, _)) => {
                slots.remove(&key);
                Err(McpError::UnsandboxedDeclined)
            }
            Err((error, stderr)) => {
                slots.insert(key, Slot::Failed { error, stderr });
                Err(error)
            }
        }
    }

    pub(crate) fn state(&self, workspace_id: &str, id: Uuid) -> ServerState {
        let key = (workspace_id.to_owned(), id);
        let mut slots = lock(&self.slots);
        let dead = match slots.get(&key) {
            None => return ServerState::Stopped,
            Some(Slot::Starting) => return ServerState::Starting,
            Some(Slot::Ready(session)) if session.connection.alive() => return ServerState::Ready,
            Some(Slot::Ready(session)) => session.connection.stderr(),
            Some(Slot::Failed { error, stderr }) => {
                return ServerState::Failed {
                    error: *error,
                    stderr: stderr.lines(),
                }
            }
        };
        let failed = Slot::Failed {
            error: McpError::ServerFailed,
            stderr: dead.clone(),
        };
        let previous = slots.insert(key, failed);
        drop(slots);
        // The server died on its own: reap it and revoke its grants now.
        if let Some(Slot::Ready(session)) = previous {
            session.stop();
        }
        ServerState::Failed {
            error: McpError::ServerFailed,
            stderr: dead.lines(),
        }
    }

    pub(crate) fn stop(&self, workspace_id: &str, id: Uuid) {
        self.stop_where(|(workspace, server)| workspace == workspace_id && *server == id);
    }

    /// Every workspace's session of the server.
    pub(crate) fn stop_server(&self, id: Uuid) {
        self.stop_where(|(_, server)| *server == id);
    }

    pub(crate) fn stop_workspace(&self, workspace_id: &str) {
        self.stop_where(|(workspace, _)| workspace == workspace_id);
    }

    pub(crate) fn stop_all(&self) {
        self.stop_where(|_| true);
    }

    /// Kills servers that outlived a crash and revokes their grants, once per process and
    /// before any session of this process exists.
    pub(crate) fn recover_grants_once(&self, store: &McpStore) {
        static RECOVERED: OnceLock<()> = OnceLock::new();
        RECOVERED.get_or_init(|| {
            let _ = grants::recover_stale(&store.grants_dir());
        });
    }

    fn stop_where(&self, matches: impl Fn(&Key) -> bool) {
        let mut stopped = Vec::new();
        lock(&self.slots).retain(|key, slot| {
            if !matches(key) {
                return true;
            }
            if let Slot::Ready(session) = std::mem::replace(slot, Slot::Starting) {
                stopped.push(session);
            }
            false
        });
        for session in stopped {
            session.stop();
        }
    }

    async fn start(
        &self,
        ctx: &StartContext<'_>,
        def: &ServerDefinition,
    ) -> Result<Session, (McpError, StderrTail)> {
        let failed = |error| (error, StderrTail::default());
        let secrets = secrets::load(&secrets::Keyring, def).map_err(failed)?;
        let values = |kind: SecretKind| -> Vec<(String, String)> {
            secrets
                .iter()
                .filter(|(name, _)| name.kind == kind)
                .map(|(name, value)| (name.name.clone(), value.expose().to_owned()))
                .collect()
        };
        match &def.transport {
            Transport::Http { url } => {
                let url = url::validate_remote_url(url).map_err(failed)?;
                let connection =
                    Connection::connect_http(url, values(SecretKind::Header), ctx.init_timeout)
                        .await
                        .map_err(failed)?;
                Ok(Session {
                    connection: Arc::new(connection),
                    grants: None,
                    _temp: None,
                })
            }
            Transport::Stdio { program, args, cwd } => {
                // shortcut: a workspace working directory needs the Task 8 workspace grant;
                // until then such a server does not start (fails closed).
                if *cwd == CwdMode::Workspace {
                    return Err(failed(McpError::StartFailed));
                }
                self.start_stdio(ctx, def, program, args, values(SecretKind::Env))
                    .await
            }
        }
    }

    async fn start_stdio(
        &self,
        ctx: &StartContext<'_>,
        def: &ServerDefinition,
        program: &str,
        args: &[String],
        env: Vec<(String, String)>,
    ) -> Result<Session, (McpError, StderrTail)> {
        let failed = |error| (error, StderrTail::default());
        let program = resolve_server_program(program).map_err(|_| failed(McpError::StartFailed))?;
        let data = ctx.store.data_dir(def.id).map_err(failed)?;
        let temp = tempfile::Builder::new()
            .prefix("turing-mcp-")
            .tempdir()
            .map_err(|_| failed(McpError::Io))?;
        let cwd = cap_std::fs::Dir::open_ambient_dir(&data, cap_std::ambient_authority())
            .map_err(|_| failed(McpError::Io))?;
        let session_id = Uuid::new_v4();
        let mut log = GrantLog::create(&ctx.store.grants_dir(), session_id)
            .map_err(|_| failed(McpError::Io))?;
        // A block, so nothing that is not `Send` (the `Cell`) is held across the await below.
        let started = {
            let declined = Cell::new(false);
            let approve = |reason: &'static str| {
                let approved = ctx.approver.unsandboxed_start(def, reason);
                declined.set(!approved);
                approved
            };
            let spec = SessionSpec {
                session_id,
                program: &program,
                args,
                cwd: &cwd,
                cwd_path: &data,
                profile: ServerProfile {
                    data: &data,
                    temp: temp.path(),
                    workspace: None,
                },
                env: &env,
                record_grant: &mut |path: &Path| log.record(path),
            };
            #[cfg(test)]
            let started = if self.force_unsandboxed {
                ServerProcess::start_with(spec, &approve, |_, _, _, _, _| {
                    crate::execution::sandbox::Availability::Unavailable("forced by a test")
                })
            } else {
                ServerProcess::start(spec, &approve)
            };
            #[cfg(not(test))]
            let started = ServerProcess::start(spec, &approve);
            started.map_err(|error| (error, declined.get()))
        };
        let abandon = |log: GrantLog, error| {
            if crate::execution::sandbox::revoke_grants(session_id, log.paths()).is_ok() {
                let _ = log.finish();
            }
            error
        };
        let process = match started {
            Ok(process) => process,
            Err((ExecutionError::ProcessUnavailable, true)) => {
                return Err(failed(abandon(log, McpError::UnsandboxedDeclined)));
            }
            Err(_) => return Err(failed(abandon(log, McpError::StartFailed))),
        };
        if let Some(pid) = process.pid() {
            if log.record_process(pid).is_err() {
                let _ = process.stop(log.paths());
                return Err(failed(abandon(log, McpError::Io)));
            }
        }
        let stderr = process.stderr();
        let secrets = env.into_iter().map(|(_, value)| value).collect();
        match Connection::connect_stdio(process, secrets, ctx.init_timeout).await {
            Ok(connection) => Ok(Session {
                connection: Arc::new(connection),
                grants: Some(log),
                _temp: Some(temp),
            }),
            // The dropped process was killed; its grants go with the log.
            Err(error) => Err((abandon(log, error), stderr)),
        }
    }
}

fn workspace_open(ctx: &StartContext<'_>) -> bool {
    ctx.registry
        .registry()
        .is_ok_and(|registry| registry.authorize(ctx.owner, ctx.workspace_id).is_ok())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
