use super::{
    approval::NativeApprover,
    checkpoint::{self, Checkpoint, Recovery, RollbackReport},
    mcp::{McpHost, McpServiceHost, NoMcp},
    model::Endpoint,
    policy,
    task::{run_task, Approver, ArgvVerifier, Host, TaskContext},
    AgentError, AgentEvent, CloudScope, Limits, PlanAdjustments, ReviewDecision,
};
use crate::windows::{workbench, Resources};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use tauri::{ipc::Channel, Manager, WebviewWindow};
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct AgentService(Mutex<Option<Arc<Session>>>);

#[derive(Default)]
pub(crate) struct WorkspaceLeases(Mutex<HashSet<String>>);

struct WorkspaceLease<'a> {
    leases: &'a WorkspaceLeases,
    key: String,
}

impl WorkspaceLeases {
    fn claim(&self, key: String) -> Result<WorkspaceLease<'_>, AgentError> {
        if !self
            .0
            .lock()
            .map_err(|_| AgentError::Busy)?
            .insert(key.clone())
        {
            return Err(AgentError::Busy);
        }
        Ok(WorkspaceLease { leases: self, key })
    }
}

impl Drop for WorkspaceLease<'_> {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.leases.0.lock() {
            entries.remove(&self.key);
        }
    }
}

struct Session {
    owner: String,
    workspace: String,
    id: Uuid,
    started: Instant,
    input: Mutex<Input>,
    notify: Condvar,
}

enum Phase {
    Working,
    Plan {
        deadline: Instant,
        input: Option<PlanAdjustments>,
    },
    Review {
        input: Option<ReviewDecision>,
    },
}

struct Input {
    teaching: Option<String>,
    phase: Phase,
    stopped: bool,
    detached: bool,
    dirty: HashSet<String>,
}

impl Session {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Input>, AgentError> {
        self.input.lock().map_err(|_| AgentError::Cancelled)
    }

    fn submit_plan(&self, value: PlanAdjustments) -> Result<(), AgentError> {
        let mut state = self.lock()?;
        if state.stopped || state.detached {
            return Err(AgentError::Cancelled);
        }
        if let Phase::Plan { input, .. } = &mut state.phase {
            if input.is_none() {
                *input = Some(value);
                self.notify.notify_all();
                return Ok(());
            }
        }
        Err(AgentError::InvalidRequest)
    }

    fn submit_review(
        &self,
        value: ReviewDecision,
        teaching: Option<String>,
    ) -> Result<(), AgentError> {
        let mut state = self.lock()?;
        if state.detached {
            return Err(AgentError::Cancelled);
        }
        if let Phase::Review { input } = &mut state.phase {
            if input.is_none() {
                *input = Some(value);
                state.teaching = teaching;
                self.notify.notify_all();
                return Ok(());
            }
        }
        Err(AgentError::InvalidRequest)
    }

    fn stop(&self, detached: bool) {
        if let Ok(mut input) = self.input.lock() {
            input.stopped = true;
            input.detached |= detached;
            self.notify.notify_all();
        }
    }

    fn dirty(&self, paths: Vec<String>) -> Result<(), AgentError> {
        if paths.len() > 4096 || paths.iter().any(|path| path.len() > 4096) {
            return Err(AgentError::InvalidRequest);
        }
        let mut input = self.lock()?;
        if input.detached {
            return Err(AgentError::Cancelled);
        }
        input.dirty = paths
            .iter()
            .filter_map(|path| policy::dirty_key(path))
            .collect();
        Ok(())
    }
}

impl AgentService {
    fn begin(&self, owner: &str, workspace: String, id: Uuid) -> Result<Job<'_>, AgentError> {
        let mut active = self.0.lock().map_err(|_| AgentError::Busy)?;
        if active.is_some() {
            return Err(AgentError::Busy);
        }
        let session = Arc::new(Session {
            owner: owner.into(),
            workspace,
            id,
            started: Instant::now(),
            input: Mutex::new(Input {
                teaching: None,
                phase: Phase::Working,
                stopped: false,
                detached: false,
                dirty: HashSet::new(),
            }),
            notify: Condvar::new(),
        });
        *active = Some(Arc::clone(&session));
        Ok(Job {
            service: self,
            session,
        })
    }

    fn owned(&self, owner: &str, id: Uuid) -> Result<Arc<Session>, AgentError> {
        self.0
            .lock()
            .map_err(|_| AgentError::TaskNotFound)?
            .as_ref()
            .filter(|session| session.owner == owner && session.id == id)
            .cloned()
            .ok_or(AgentError::TaskNotFound)
    }

    pub(crate) fn detach(&self) {
        self.detach_if(|_| true);
    }

    pub(crate) fn detach_unless_workspace(&self, workspace: &str) {
        self.detach_if(|current| current != workspace);
    }

    pub(crate) fn detach_workspace(&self, workspace: &str) {
        self.detach_if(|current| current == workspace);
    }

    fn detach_if(&self, test: impl FnOnce(&str) -> bool) {
        if let Ok(active) = self.0.lock() {
            if let Some(session) = active.as_ref().filter(|session| test(&session.workspace)) {
                session.stop(true);
            }
        }
    }
}

struct Job<'a> {
    service: &'a AgentService,
    session: Arc<Session>,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.service.0.lock() {
            if active
                .as_ref()
                .is_some_and(|session| Arc::ptr_eq(session, &self.session))
            {
                *active = None;
            }
        }
    }
}

struct ChannelHost {
    session: Arc<Session>,
    events: Channel<AgentEvent>,
}

impl Host for ChannelHost {
    fn emit(&self, event: AgentEvent) -> Result<(), AgentError> {
        {
            let mut state = self.session.lock()?;
            if state.detached {
                return Err(AgentError::Cancelled);
            }
            match &event {
                AgentEvent::Plan { limits, .. } => {
                    state.phase = Phase::Plan {
                        deadline: self.session.started
                            + Duration::from_secs(limits.wall_clock_secs),
                        input: None,
                    }
                }
                AgentEvent::Review(_) => state.phase = Phase::Review { input: None },
                _ => {}
            }
        }
        self.events.send(event).map_err(|_| {
            self.session.stop(true);
            AgentError::Cancelled
        })
    }

    fn cancelled(&self) -> bool {
        self.session.lock().map_or(true, |state| state.stopped)
    }

    fn dirty(&self) -> HashSet<String> {
        self.session
            .lock()
            .map_or_else(|_| HashSet::new(), |state| state.dirty.clone())
    }

    fn plan_adjustments(&self) -> Result<PlanAdjustments, AgentError> {
        let mut state = self.session.lock()?;
        loop {
            if state.stopped || state.detached {
                return Err(AgentError::Cancelled);
            }
            let Phase::Plan { deadline, input } = &mut state.phase else {
                return Err(AgentError::InvalidRequest);
            };
            let duration = deadline.saturating_duration_since(Instant::now());
            if duration.is_zero() {
                return Err(AgentError::Cancelled);
            }
            if let Some(value) = input.take() {
                state.phase = Phase::Working;
                return Ok(value);
            }
            state = self
                .session
                .notify
                .wait_timeout(state, duration)
                .map_err(|_| AgentError::Cancelled)?
                .0;
        }
    }

    fn teaching(&self) -> Option<String> {
        self.session.lock().ok()?.teaching.clone()
    }
    fn review_decision(&self) -> Result<ReviewDecision, AgentError> {
        let mut state = self.session.lock()?;
        loop {
            if state.detached {
                return Err(AgentError::Cancelled);
            }
            let Phase::Review { input } = &mut state.phase else {
                return Err(AgentError::InvalidRequest);
            };
            if let Some(value) = input.take() {
                state.phase = Phase::Working;
                return Ok(value);
            }
            state = self
                .session
                .notify
                .wait(state)
                .map_err(|_| AgentError::Cancelled)?;
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentRequest {
    workspace_id: String,
    model_id: String,
    task: String,
    local_server: String,
    local_model: Option<String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum RecoveryRequest {
    List,
    Resolve {
        task_id: Uuid,
        decision: ReviewDecision,
    },
    /// Delete a checkpoint that cannot be opened, after a native confirmation.
    DeleteDamaged {
        task_id: Uuid,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum RecoveryReply {
    List { tasks: Vec<Recovery> },
    Resolved { report: Option<RollbackReport> },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewFile {
    original: Option<String>,
    current: Option<String>,
}

fn resource(window: &WebviewWindow) -> Result<Arc<Resources>, AgentError> {
    workbench(window).map_err(|_| AgentError::WorkspaceDenied)
}

fn app_data(window: &WebviewWindow) -> Result<PathBuf, AgentError> {
    window
        .path()
        .app_local_data_dir()
        .map_err(|_| AgentError::CheckpointIo)
}

fn workspace_identity(
    resources: &crate::windows::Resources,
    owner: &str,
    workspace: &str,
) -> Result<String, AgentError> {
    let registry = resources
        .workspace
        .registry()
        .map_err(|_| AgentError::WorkspaceDenied)?;
    registry
        .language_root(owner, workspace)
        .map_err(|_| AgentError::WorkspaceDenied)?;
    crate::drafts::approved(&registry, owner, workspace)
        .map(|(identity, _)| identity)
        .map_err(|_| AgentError::WorkspaceDenied)
}

fn active(window: &WebviewWindow, id: Uuid) -> Result<(Arc<Resources>, Arc<Session>), AgentError> {
    let resources = resource(window)?;
    let session = resources.agent.owned(window.label(), id)?;
    workspace_identity(&resources, window.label(), &session.workspace)?;
    Ok((resources, session))
}

/// The local server and model fields a request may carry.
pub(crate) fn local_fields_valid(server: &str, model: Option<&str>) -> bool {
    server.len() <= 2048 && model.is_none_or(|m| m.len() <= 512 && !m.chars().any(char::is_control))
}

/// The endpoint, and the cloud scope when it is a cloud model, for a model id.
pub(crate) fn select_model(
    model_id: &str,
    local_server: &str,
    local_model: Option<String>,
) -> Result<(Endpoint, Option<CloudScope>), AgentError> {
    if let Some(m) = crate::ask::cloud::model(model_id) {
        return Ok((
            Endpoint::cloud(m)?,
            Some(CloudScope {
                model: m.api_model,
                provider: m.provider.name(),
                notice: m.notice(),
                max_calls: Limits::MAX.model_calls,
                max_tokens: Limits::MAX.total_tokens,
            }),
        ));
    }
    match model_id {
        "llama.cpp" => Ok((Endpoint::local(local_server, local_model)?, None)),
        _ => Err(AgentError::InvalidRequest),
    }
}

#[tauri::command]
pub(crate) async fn agent_start(
    window: WebviewWindow,
    task_id: Uuid,
    request: AgentRequest,
    events: Channel<AgentEvent>,
) -> Result<(), AgentError> {
    let resources = resource(&window)?;
    let data = app_data(&window)?;
    let task = request.task.trim();
    if task.is_empty()
        || task.chars().count() > 4000
        || !local_fields_valid(&request.local_server, request.local_model.as_deref())
    {
        return Err(AgentError::InvalidRequest);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let owner = window.label();
        let identity = workspace_identity(&resources, owner, &request.workspace_id)?;
        let leases = window.state::<WorkspaceLeases>();
        let _lease = leases.claim(identity.clone())?;
        let job = resources
            .agent
            .begin(owner, request.workspace_id.clone(), task_id)?;
        let (endpoint, cloud) = select_model(
            &request.model_id,
            &request.local_server,
            request.local_model,
        )?;
        let (mut verifier, working_directory) = {
            let registry = resources
                .workspace
                .registry()
                .map_err(|_| AgentError::WorkspaceDenied)?;
            let directory = registry
                .language_root(owner, &request.workspace_id)
                .map_err(|_| AgentError::WorkspaceDenied)?;
            (
                ArgvVerifier::new(task_id, &registry, owner, &request.workspace_id)?,
                directory.to_string_lossy().into_owned(),
            )
        };
        let approver = NativeApprover {
            window: window.clone(),
            working_directory: Some(working_directory),
        };
        let host = ChannelHost {
            session: Arc::clone(&job.session),
            events,
        };
        // An unreadable MCP store offers no tools rather than blocking the agent.
        let store = crate::mcp::store::McpStore::open(&data).ok();
        let mcp: Box<dyn McpHost + '_> = match &store {
            Some(store) => Box::new(McpServiceHost::new(
                &resources.mcp,
                crate::mcp::StartContext {
                    store,
                    owner,
                    workspace_id: &request.workspace_id,
                    registry: &resources.workspace,
                    approver: &approver,
                    init_timeout: crate::mcp::INIT_TIMEOUT,
                },
            )),
            None => Box::new(NoMcp),
        };
        let memory = agent_memory(
            &resources,
            owner,
            &request.workspace_id,
            &data,
            request.task.trim(),
        );
        tauri::async_runtime::block_on(run_task(TaskContext {
            task_id,
            owner,
            workspace_id: &request.workspace_id,
            workspace: &resources.workspace,
            app_data: &data,
            endpoint,
            cloud,
            request: request.task.trim(),
            host: &host,
            approver: &approver,
            verifier: &mut verifier,
            mcp: mcp.as_ref(),
            memory,
            replay: None,
        }))
    })
    .await
    .map_err(|_| AgentError::InferenceFailed)?
}

/// The bound project memory for this task, or `None`: a broken memory never blocks the agent.
fn agent_memory(
    resources: &crate::windows::Resources,
    owner: &str,
    workspace_id: &str,
    data: &Path,
    task: &str,
) -> Option<crate::memory::MemorySection> {
    let key = {
        let registry = resources.workspace.registry().ok()?;
        crate::drafts::approved(&registry, owner, workspace_id)
            .ok()?
            .0
    };
    let store = crate::memory::for_workspace(data, &key)?;
    let read = |path: &str| {
        let registry = resources.workspace.registry().ok()?;
        registry
            .read(owner, workspace_id, path)
            .ok()
            .map(|f| f.content)
    };
    crate::memory::section_for(&store, task, &[], &read)
}

#[tauri::command]
pub(crate) fn agent_submit_plan(
    window: WebviewWindow,
    task_id: Uuid,
    adjustments: PlanAdjustments,
) -> Result<(), AgentError> {
    if adjustments.verification.as_deref().is_some_and(|argv| {
        !super::tools::valid_argv(argv) || super::policy::ordinary_verification(argv).is_err()
    }) {
        return Err(AgentError::InvalidRequest);
    }
    active(&window, task_id)?.1.submit_plan(adjustments)
}

#[tauri::command]
pub(crate) fn agent_stop(window: WebviewWindow, task_id: Uuid) -> Result<(), AgentError> {
    active(&window, task_id)?.1.stop(false);
    Ok(())
}

#[tauri::command]
pub(crate) fn agent_review(
    window: WebviewWindow,
    task_id: Uuid,
    decision: ReviewDecision,
    teaching: Option<String>,
) -> Result<(), AgentError> {
    if teaching.as_ref().is_some_and(|s| s.len() > 4096) {
        return Err(AgentError::InvalidRequest);
    }
    active(&window, task_id)?
        .1
        .submit_review(decision, teaching)
}

#[tauri::command]
pub(crate) fn agent_dirty_files(
    window: WebviewWindow,
    task_id: Uuid,
    paths: Vec<String>,
) -> Result<(), AgentError> {
    active(&window, task_id)?.1.dirty(paths)
}

/// Async and off the main thread: opening the checkpoint verifies every blob.
#[tauri::command]
pub(crate) async fn agent_review_file(
    window: WebviewWindow,
    task_id: Uuid,
    relative_path: String,
) -> Result<ReviewFile, AgentError> {
    tauri::async_runtime::spawn_blocking(move || review_file(&window, task_id, &relative_path))
        .await
        .map_err(|_| AgentError::CheckpointIo)?
}

fn review_file(
    window: &WebviewWindow,
    task_id: Uuid,
    relative_path: &str,
) -> Result<ReviewFile, AgentError> {
    let (resources, session) = active(window, task_id)?;
    {
        // Checked, then released: the I/O below never holds the session lock.
        let state = session.lock()?;
        if state.detached || !matches!(state.phase, Phase::Review { input: None }) {
            return Err(AgentError::TaskNotFound);
        }
    }
    let parts =
        crate::workspace::relative_parts(relative_path).map_err(|_| AgentError::InvalidRequest)?;
    if parts.is_empty() || relative_path.len() > 4096 || parts.join("/") != relative_path {
        return Err(AgentError::InvalidRequest);
    }
    let protected = policy::decide(
        policy::Phase::Planning,
        &policy::Scope {
            tests: &[],
            sandboxed: false,
        },
        &policy::Action::Read {
            path: relative_path,
        },
        &HashSet::new(),
    ) != policy::Decision::Allow;
    if protected {
        return Ok(ReviewFile {
            original: None,
            current: None,
        });
    }
    let snapshot =
        Checkpoint::open(&app_data(window)?, task_id).map_err(|_| AgentError::CheckpointIo)?;
    let identity = workspace_identity(&resources, window.label(), &session.workspace)?;
    check_checkpoint(&snapshot, &identity)?;
    let original = snapshot
        .original(relative_path)
        .map_err(|_| AgentError::TaskNotFound)?
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| AgentError::CheckpointIo)?;
    let current = {
        let registry = resources
            .workspace
            .registry()
            .map_err(|_| AgentError::WorkspaceDenied)?;
        registry
            .language_root(window.label(), &session.workspace)
            .map_err(|_| AgentError::WorkspaceDenied)?;
        match registry.read(window.label(), &session.workspace, relative_path) {
            Ok(file) => Some(file.content),
            Err(crate::workspace::WorkspaceError::NotFound) => None,
            Err(_) => return Err(AgentError::WorkspaceDenied),
        }
    };
    if original
        .iter()
        .chain(&current)
        .any(|text| crate::workspace::ask::excluded_content(text))
    {
        return Ok(ReviewFile {
            original: None,
            current: None,
        });
    }
    Ok(ReviewFile { original, current })
}

fn check_checkpoint(snapshot: &Checkpoint, identity: &str) -> Result<(), AgentError> {
    if snapshot.belongs_to(identity) {
        Ok(())
    } else {
        Err(AgentError::TaskNotFound)
    }
}

#[tauri::command]
pub(crate) async fn agent_recovery(
    window: WebviewWindow,
    workspace_id: String,
    request: RecoveryRequest,
) -> Result<RecoveryReply, AgentError> {
    let resources = resource(&window)?;
    let data = app_data(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let owner = window.label();
        let identity = workspace_identity(&resources, owner, &workspace_id)?;
        let leases = window.state::<WorkspaceLeases>();
        let _lease = leases.claim(identity.clone())?;
        match request {
            RecoveryRequest::List => Ok(RecoveryReply::List {
                tasks: once_unattributed(
                    checkpoint::unfinished(&data, &identity),
                    &SHOWN_UNATTRIBUTED,
                ),
            }),
            RecoveryRequest::DeleteDamaged { task_id } => {
                let native = NativeApprover {
                    window: window.clone(),
                    working_directory: None,
                };
                delete_damaged(&data, task_id, &identity, |task_id, unrevocable| {
                    native.delete_damaged_checkpoint(task_id, unrevocable)
                })?;
                Ok(RecoveryReply::Resolved { report: None })
            }
            RecoveryRequest::Resolve { task_id, decision } => {
                let mut snapshot =
                    Checkpoint::open(&data, task_id).map_err(|_| AgentError::TaskNotFound)?;
                check_checkpoint(&snapshot, &identity)?;
                let report = if decision == ReviewDecision::RollBack {
                    crate::execution::sandbox::revoke_grants(task_id, snapshot.acl_grants())
                        .map_err(|_| AgentError::CheckpointIo)?;
                    let native = NativeApprover {
                        window: window.clone(),
                        working_directory: None,
                    };
                    let lock = || {
                        let registry = resources.workspace.registry().ok()?;
                        registry.language_root(owner, &workspace_id).ok()?;
                        Some(registry)
                    };
                    Some(snapshot.rollback(&lock, owner, &workspace_id, &mut |path| {
                        native.overwrite_after_agent(path)
                    }))
                } else {
                    None
                };
                if report.as_ref().is_none_or(|report| report.complete) {
                    snapshot.discard().map_err(|_| AgentError::CheckpointIo)?;
                }
                Ok(RecoveryReply::Resolved { report })
            }
        }
    })
    .await
    .map_err(|_| AgentError::CheckpointIo)?
}

/// Damaged checkpoints whose workspace is unknown that a recovery list already showed.
static SHOWN_UNATTRIBUTED: Mutex<BTreeSet<Uuid>> = Mutex::new(BTreeSet::new());

/// A damaged checkpoint that cannot name its workspace matches every folder, so it is listed
/// once per launch rather than in every folder opened.
fn once_unattributed(tasks: Vec<Recovery>, shown: &Mutex<BTreeSet<Uuid>>) -> Vec<Recovery> {
    let Ok(mut shown) = shown.lock() else {
        return tasks;
    };
    tasks
        .into_iter()
        .filter(|task| match task {
            Recovery::Corrupt {
                task_id,
                workspace_known: false,
                ..
            } => shown.insert(*task_id),
            _ => true,
        })
        .collect()
}

/// Deletes a damaged checkpoint the recovery list offers for `identity`, once the developer
/// confirms. Logged sandbox grants are revoked first; workspace files are never touched.
fn delete_damaged(
    data: &std::path::Path,
    task_id: Uuid,
    identity: &str,
    confirm: impl FnOnce(Uuid, bool) -> bool,
) -> Result<(), AgentError> {
    if checkpoint::damaged(data, task_id, identity).is_none() {
        return Err(AgentError::TaskNotFound);
    }
    // Only Windows logs grants; an unreadable log leaves ACEs that cannot be found to revoke.
    let unrevocable = cfg!(windows) && checkpoint::raw_grant_log(data, task_id).is_none();
    if !confirm(task_id, unrevocable) {
        return Err(AgentError::Cancelled);
    }
    checkpoint::discard_unreadable(data, task_id).map_err(|_| AgentError::CheckpointIo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_model_accepts_every_cloud_model() {
        crate::ask::cloud::TEST_KEY.with(|k| *k.borrow_mut() = Some("test-key".into()));
        for m in &crate::ask::cloud::MODELS {
            let (endpoint, scope) = select_model(m.id, "127.0.0.1:8080", None).unwrap();
            let scope = scope.unwrap();
            assert!(endpoint.is_cloud());
            assert_eq!(scope.model, m.api_model);
            assert_eq!(scope.provider, m.provider.name());
            assert_eq!(scope.notice, m.notice());
        }
        crate::ask::cloud::TEST_KEY.with(|k| *k.borrow_mut() = None);
    }

    fn damaged_fixture() -> (tempfile::TempDir, tempfile::TempDir, Uuid) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("a.txt"), "agent").unwrap();
        let task = Uuid::new_v4();
        let mut checkpoint = Checkpoint::create(data.path(), task, "A".into(), "A".into()).unwrap();
        checkpoint.record("a.txt", Some((b"a", "v"))).unwrap();
        let dir = data.path().join("agent-checkpoints").join(task.to_string());
        std::fs::write(dir.join("manifest.json"), "{not json").unwrap();
        (data, folder, task)
    }

    #[test]
    fn a_damaged_checkpoint_with_an_unknown_workspace_is_listed_once_and_deletable() {
        let (data, folder, task) = damaged_fixture();
        let dir = data.path().join("agent-checkpoints").join(task.to_string());
        let shown = Mutex::default();
        let listed = once_unattributed(checkpoint::unfinished(data.path(), "B"), &shown);
        assert!(matches!(
            listed.as_slice(),
            [Recovery::Corrupt { task_id, workspace_known: false, .. }] if *task_id == task
        ));
        // Another folder opened later does not list it again.
        assert!(once_unattributed(checkpoint::unfinished(data.path(), "C"), &shown).is_empty());

        // Declining the native confirmation keeps it.
        assert_eq!(
            delete_damaged(data.path(), task, "B", |_, _| false),
            Err(AgentError::Cancelled)
        );
        assert!(dir.exists());
        let mut asked = None;
        delete_damaged(data.path(), task, "B", |id, unrevocable| {
            asked = Some((id, unrevocable));
            true
        })
        .unwrap();
        // On Windows the garbage manifest hid the grant log, and the dialog says ACEs may remain.
        assert_eq!(asked, Some((task, cfg!(windows))));
        assert!(!dir.exists());
        assert!(checkpoint::retired(data.path(), task));
        // Workspace files are left as they are.
        assert_eq!(
            std::fs::read_to_string(folder.path().join("a.txt")).unwrap(),
            "agent"
        );
        assert_eq!(
            delete_damaged(data.path(), task, "B", |_, _| true),
            Err(AgentError::TaskNotFound)
        );
    }

    #[test]
    fn only_damaged_checkpoints_of_this_workspace_can_be_deleted() {
        let data = tempfile::tempdir().unwrap();
        let task = Uuid::new_v4();
        let mut checkpoint = Checkpoint::create(data.path(), task, "A".into(), "A".into()).unwrap();
        checkpoint.record("a.txt", Some((b"a", "v"))).unwrap();
        // A readable checkpoint is resolved with Keep or Roll back, never deleted as damaged.
        assert_eq!(
            delete_damaged(data.path(), task, "A", |_, _| panic!("asked")),
            Err(AgentError::TaskNotFound)
        );
        let blob = std::fs::read_dir(
            data.path()
                .join("agent-checkpoints")
                .join(task.to_string())
                .join("blobs"),
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
        std::fs::write(blob, "tampered").unwrap();
        // The manifest names workspace A, so B cannot delete it.
        assert_eq!(
            delete_damaged(data.path(), task, "B", |_, _| panic!("asked")),
            Err(AgentError::TaskNotFound)
        );
        delete_damaged(data.path(), task, "A", |_, _| true).unwrap();
    }

    #[test]
    fn commands_are_bound_to_the_calling_window_and_task() {
        let service = AgentService::default();
        let id = Uuid::new_v4();
        let job = service.begin("main", "workspace".into(), id).unwrap();
        assert!(matches!(
            service.owned("other", id),
            Err(AgentError::TaskNotFound)
        ));
        assert!(matches!(
            service.owned("main", Uuid::new_v4()),
            Err(AgentError::TaskNotFound)
        ));
        assert!(matches!(
            service.begin("main", "workspace".into(), id),
            Err(AgentError::Busy)
        ));
        assert_eq!(
            job.session.submit_review(ReviewDecision::Keep, None),
            Err(AgentError::InvalidRequest)
        );
        service.detach();
        assert_eq!(
            job.session.submit_plan(PlanAdjustments {
                additional_verification: vec![],
                verification: None,
                allow_network: false
            }),
            Err(AgentError::Cancelled)
        );
        drop(job);
        assert!(service.begin("main", "workspace".into(), id).is_ok());
    }

    #[test]
    fn dirty_report_is_normalised() {
        let service = AgentService::default();
        let job = service
            .begin("main", "workspace".into(), Uuid::new_v4())
            .unwrap();
        job.session
            .dirty(vec!["SRC\\a.rs".into(), "../x".into()])
            .unwrap();
        assert_eq!(
            job.session.lock().unwrap().dirty,
            HashSet::from(["src/a.rs".into()])
        );
    }

    #[test]
    fn a_workspace_lease_blocks_concurrent_recovery_in_other_windows() {
        let leases = WorkspaceLeases::default();
        let lease = leases.claim("workspace".into()).unwrap();
        assert!(matches!(
            leases.claim("workspace".into()),
            Err(AgentError::Busy)
        ));
        assert!(leases.claim("another".into()).is_ok());
        drop(lease);
        assert!(leases.claim("workspace".into()).is_ok());
    }
}
