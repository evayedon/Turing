//! Memory commands: every call authorizes the workspace first, and the developer
//! confirms natively before a memory is attached to a folder or erased.

use super::draft;
use super::export;
use super::identity::{self, ProjectIdentity, Resolution};
use super::import;
use super::model::{normalize_scope_path, validate_brief, Brief, BriefSection, Lesson};
use super::store::{Actor, LogEntry, MemoryStore, Proposal, ProposedChange};
use super::MemoryError;
use crate::mcp::approval::NativeMcpApprover;
use crate::windows::workbench;
use crate::workspace::Registry;
use cap_std::fs::Dir;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

type Result<T> = std::result::Result<T, MemoryError>;

pub(crate) trait MemoryApprover {
    fn attach(&self, name: &str, lessons: usize, last_used: u64) -> bool;
    fn clear(&self, name: &str, lessons: usize) -> bool;
    fn export(&self, target: &str, replaces: bool) -> bool;
    /// A Markdown file chosen natively, anywhere on disk.
    fn pick_markdown(&self) -> Option<PathBuf>;
}

struct NativeMemoryApprover<'a>(NativeMcpApprover<'a>);

impl MemoryApprover for NativeMemoryApprover<'_> {
    fn attach(&self, name: &str, lessons: usize, last_used: u64) -> bool {
        self.0.confirm(
            "Use this project's memory?",
            &format!(
                "Use the memory from {name} ({lessons} lessons, last used {})?",
                utc_date(last_used)
            ),
            "Use memory",
        )
    }

    fn clear(&self, name: &str, lessons: usize) -> bool {
        self.0.confirm(
            "Clear this project's memory?",
            &format!(
                "Erase the memory of {name} ({lessons} lessons, its brief, proposals and history)? \
                 Every folder using it will start without memory. This cannot be undone."
            ),
            "Clear memory",
        )
    }

    fn export(&self, target: &str, replaces: bool) -> bool {
        self.0.confirm(
            "Write memory to AGENTS.md?",
            &format!(
                "{} the Turing memory block in {target}. Text outside the block is kept.",
                if replaces { "Replace" } else { "Add" }
            ),
            "Write memory",
        )
    }

    fn pick_markdown(&self) -> Option<PathBuf> {
        use tauri_plugin_dialog::DialogExt;
        self.0
             .0
            .dialog()
            .file()
            .set_parent(self.0 .0)
            .set_title("Choose Project Notes")
            .add_filter("Markdown", &["md", "mdc"])
            .blocking_pick_file()?
            .into_path()
            .ok()
    }
}

/// `YYYY-MM-DD` in UTC (days-to-civil, no date dependency).
fn utc_date(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OfferView {
    name: String,
    lessons: usize,
    last_used: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryView {
    status: &'static str,
    version: u64,
    brief: Brief,
    lessons: Vec<Lesson>,
    proposals: Vec<Proposal>,
    offer: Option<OfferView>,
    bound_folders: usize,
    /// The oldest version a restore can still return to.
    history_from: Option<u64>,
    #[serde(skip_serializing_if = "enabled")]
    learning: bool,
    /// New Agent outcomes are being dropped: the task history is full of cited records.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    task_history_full: bool,
}

impl MemoryView {
    fn empty(status: &'static str, offer: Option<OfferView>) -> Self {
        Self {
            status,
            version: 0,
            brief: Brief::default(),
            lessons: Vec::new(),
            proposals: Vec::new(),
            offer,
            bound_folders: 0,
            history_from: None,
            learning: true,
            task_history_full: false,
        }
    }
}

/// An authorized workspace: the verified key and root, never a caller-supplied path.
struct Workspace {
    local: PathBuf,
    key: String,
    name: String,
    identity: Option<ProjectIdentity>,
    /// The approved root handle: every workspace file is reached through it.
    dir: Dir,
    display: String,
}

fn authorize(registry: &Registry, label: &str, id: &str, local: &Path) -> Result<Workspace> {
    let root = registry
        .language_root(label, id)
        .map_err(|_| MemoryError::WorkspaceDenied)?;
    let (key, _) =
        crate::drafts::approved(registry, label, id).map_err(|_| MemoryError::WorkspaceDenied)?;
    let dir = registry
        .authorize(label, id)
        .map_err(|_| MemoryError::WorkspaceDenied)?
        .try_clone()
        .map_err(|_| MemoryError::Io)?;
    let display = registry
        .workspace_display_path(label, id)
        .map_err(|_| MemoryError::WorkspaceDenied)?
        .to_owned();
    let name = root
        .file_name()
        .map_or_else(|| "workspace".into(), |n| n.to_string_lossy().into_owned());
    let identity = crate::git::root_commit(root).map(|root_commit| ProjectIdentity {
        root_commit,
        name: name.clone(),
    });
    Ok(Workspace {
        local: local.to_owned(),
        key,
        name,
        identity,
        dir,
        display,
    })
}

impl Workspace {
    fn resolve(&self) -> Result<Resolution> {
        identity::resolve(&self.local, &self.key, self.identity.as_ref())
    }

    fn view(&self) -> Result<MemoryView> {
        if let Some((bound_folders, snap)) = identity::bound_snapshot(&self.local, &self.key)? {
            return Ok(MemoryView {
                status: "bound",
                version: snap.version,
                brief: snap.brief,
                lessons: snap.lessons,
                proposals: snap.proposals,
                offer: None,
                bound_folders,
                learning: snap.learning,
                task_history_full: snap.task_history_full,
                history_from: snap.history.last().map(|e| e.version - 1),
            });
        }
        match self.resolve()? {
            Resolution::Bound(_) => Err(MemoryError::Conflict),
            Resolution::Offer {
                name,
                lessons,
                last_used,
                ..
            } => Ok(MemoryView::empty(
                "offer",
                Some(OfferView {
                    name,
                    lessons,
                    last_used,
                }),
            )),
            Resolution::Unbound => Ok(MemoryView::empty("none", None)),
        }
    }

    /// The bound memory; an unbound workspace gets a new one, a pending offer is
    /// refused so the UI asks first.
    fn store_for_write(&self) -> Result<MemoryStore> {
        let id = match self.resolve()? {
            Resolution::Bound(id) => id,
            Resolution::Unbound => {
                identity::create(&self.local, &self.key, self.identity.clone(), None)?
            }
            Resolution::Offer { .. } => return Err(MemoryError::NotBound),
        };
        MemoryStore::open(&self.local, id)
    }

    fn bound_store(&self) -> Result<MemoryStore> {
        match self.resolve()? {
            Resolution::Bound(id) => MemoryStore::open(&self.local, id),
            _ => Err(MemoryError::NotBound),
        }
    }

    fn write(&self, change: impl FnOnce(&MemoryStore) -> Result<()>) -> Result<MemoryView> {
        change(&self.store_for_write()?)?;
        self.view()
    }

    fn attach(&self, approver: &dyn MemoryApprover, accept: bool) -> Result<MemoryView> {
        let Resolution::Offer {
            memory_id,
            name,
            lessons,
            last_used,
        } = self.resolve()?
        else {
            return Err(MemoryError::Conflict);
        };
        // An offer means the workspace is unbound, so the binding to replace is none.
        if accept && approver.attach(&name, lessons, last_used) {
            identity::bind(&self.local, &self.key, memory_id, None)?;
        } else {
            identity::create(&self.local, &self.key, self.identity.clone(), None)?;
        }
        self.view()
    }

    fn clear(&self, approver: &dyn MemoryApprover) -> Result<MemoryView> {
        let Resolution::Bound(id) = self.resolve()? else {
            return Err(MemoryError::NotBound);
        };
        let store = MemoryStore::open(&self.local, id)?;
        let name = self.identity.as_ref().map_or(&self.name, |i| &i.name);
        if !approver.clear(name, store.lessons()?.len()) {
            return Err(MemoryError::ApprovalDeclined);
        }
        // Retire the memory in one locked change, then erase; a failed erase is
        // finished by the next sweep.
        identity::unbind_memory(&self.local, id)?;
        drop(store);
        identity::erase(&self.local, id)?;
        self.view()
    }
}

/// Scope paths are normalized here because the store only accepts normalized ones.
fn normalized(mut lesson: Lesson) -> Result<Lesson> {
    lesson.scope.paths = lesson
        .scope
        .paths
        .iter()
        .map(|p| normalize_scope_path(p))
        .collect::<Result<_>>()?;
    Ok(lesson)
}

fn normalized_change(change: ProposedChange) -> Result<ProposedChange> {
    Ok(match change {
        ProposedChange::Lesson(lesson) => ProposedChange::Lesson(normalized(lesson)?),
        brief => brief,
    })
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

async fn command<T: Send + 'static>(
    window: WebviewWindow,
    workspace_id: String,
    operation: impl FnOnce(&Workspace, &dyn MemoryApprover) -> Result<T> + Send + 'static,
) -> Result<T> {
    let resources = workbench(&window).map_err(|_| MemoryError::WorkspaceDenied)?;
    tauri::async_runtime::spawn_blocking(move || {
        let local = window
            .path()
            .app_local_data_dir()
            .map_err(|_| MemoryError::Io)?;
        let workspace = {
            let registry = resources
                .workspace
                .registry()
                .map_err(|_| MemoryError::WorkspaceDenied)?;
            authorize(&registry, window.label(), &workspace_id, &local)?
        };
        operation(
            &workspace,
            &NativeMemoryApprover(NativeMcpApprover(&window)),
        )
    })
    .await
    .map_err(|_| MemoryError::Io)?
}

fn enabled(value: &bool) -> bool {
    *value
}

#[tauri::command]
pub(crate) async fn memory_evidence(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
) -> Result<super::store::learning::Evidence> {
    command(window, workspace_id, move |ws, _| {
        ws.bound_store()?.inspect_evidence(id)
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_learning(
    window: WebviewWindow,
    workspace_id: String,
    on: bool,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        ws.write(|s| s.set_learning(on))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_feedback(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
    vote: Option<bool>,
    note: String,
    local_server: String,
) -> Result<bool> {
    use super::learn;
    use crate::ask::{self, cloud};
    if note.len() > 4096 {
        return Err(MemoryError::TooLarge);
    }
    let (root, evidence) = command(window.clone(), workspace_id.clone(), move |ws, _| {
        let store = ws.bound_store()?;
        let evidence = store.feedback(id, vote, &note)?;
        Ok((store.root, evidence))
    })
    .await?;
    let Some(e) = evidence else { return Ok(false) };
    let payload = learn::payload(&e);
    let client = ask::inference_client(e.cloud).map_err(|_| MemoryError::Io)?;
    let request = if e.cloud {
        let resources = workbench(&window).map_err(|_| MemoryError::WorkspaceDenied)?;
        let check = || {
            resources
                .workspace
                .registry()
                .and_then(|r| r.language_root(window.label(), &workspace_id).map(drop))
                .map_err(|_| ask::Error::WorkspaceDenied)
        };
        let key = tauri::async_runtime::spawn_blocking(cloud::authorization)
            .await
            .map_err(|_| MemoryError::Io)?
            .map_err(|_| MemoryError::ApprovalDeclined)?;
        cloud::approve_review(
            &window,
            "Send this evidence once to OpenRouter for a lesson?",
            String::new(),
            format!("{}\n\n{}", cloud::MODEL, cloud::dialog_text(&payload)),
            &check,
        )
        .await
        .map_err(|_| MemoryError::ApprovalDeclined)?;
        client
            .post(cloud::ENDPOINT)
            .header(reqwest::header::AUTHORIZATION, key)
    } else {
        let base = ask::local_base(&local_server).map_err(|_| MemoryError::InvalidInput)?;
        client.post(format!("{base}/v1/chat/completions"))
    };
    let model = if e.cloud {
        Some(cloud::MODEL)
    } else {
        (!e.model.is_empty()).then_some(e.model.as_str())
    };
    let reply = draft::complete(
        request,
        e.cloud,
        model,
        vec![
            serde_json::json!({"role":"system","content":learn::SYSTEM}),
            serde_json::json!({"role":"user","content":payload}),
        ],
    )
    .await?;
    let batch = learn::parse(&e, &reply)?;
    command(window, workspace_id, move |ws, _| {
        let store = ws.bound_store()?;
        if store.root != root {
            return Err(MemoryError::Conflict);
        }
        store.finish_draft(&e, &batch)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_state(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<MemoryView> {
    command(window, workspace_id, |ws, _| {
        // Finishes any interrupted erase; failure must not block reading.
        let _ = identity::sweep(&ws.local);
        ws.view()
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_attach(
    window: WebviewWindow,
    workspace_id: String,
    accept: bool,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, approver| {
        ws.attach(approver, accept)
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_brief_save(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
    brief: Brief,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        validate_brief(&brief)?;
        ws.write(|s| s.save_brief(expected, &brief, Actor::Developer).map(drop))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_lesson_save(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
    lesson: Lesson,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        let lesson = normalized(lesson)?;
        ws.write(|s| s.save_lesson(expected, &lesson, Actor::Developer).map(drop))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_lesson_delete(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
    id: Uuid,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        ws.write(|s| s.delete_lesson(expected, id, Actor::Developer).map(drop))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_proposal_approve(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
    id: Uuid,
    edited: Option<ProposedChange>,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        let edited = edited.map(normalized_change).transpose()?;
        ws.write(|s| s.approve_proposal(expected, id, edited).map(drop))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_proposal_dismiss(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        ws.write(|s| s.dismiss_proposal(id))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_history(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<Vec<LogEntry>> {
    command(window, workspace_id, |ws, _| ws.bound_store()?.history()).await
}

#[tauri::command]
pub(crate) async fn memory_restore(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
    to: u64,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        ws.write(|s| s.restore(expected, to).map(drop))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_propose_conventions(
    window: WebviewWindow,
    workspace_id: String,
    text: String,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| {
        let proposal = Proposal {
            id: Uuid::new_v4(),
            change: ProposedChange::Brief {
                section: BriefSection::Conventions,
                text,
            },
            origin: "Ask conventions".into(),
            flags: Vec::new(),
            created: now(),
        };
        ws.write(|s| s.add_proposal(&proposal))
    })
    .await
}

impl Workspace {
    /// Adds proposals only, all or none: an import that would pass the cap adds nothing.
    fn propose(&self, proposals: Vec<Proposal>) -> Result<MemoryView> {
        if proposals.is_empty() {
            return self.view();
        }
        let store = self.store_for_write()?;
        store.add_proposals(&proposals)?;
        self.view()
    }

    /// Adds proposals only to the memory that was bound (or absent) when the work
    /// began; if it was cleared or bound meanwhile nothing is written or created.
    fn propose_from(&self, was: Option<Uuid>, proposals: Vec<Proposal>) -> Result<MemoryView> {
        let id = match (was, self.resolve()?) {
            (Some(was), Resolution::Bound(now)) if was == now => now,
            (None, Resolution::Unbound) if !proposals.is_empty() => {
                identity::create(&self.local, &self.key, self.identity.clone(), None)?
            }
            (None, Resolution::Unbound) => return self.view(),
            _ => return Err(MemoryError::Conflict),
        };
        MemoryStore::open(&self.local, id)?.add_proposals(&proposals)?;
        self.view()
    }

    fn import_file(&self, file: &str) -> Result<MemoryView> {
        if !import::listing(&self.dir).iter().any(|(c, _)| c == file) {
            return Err(MemoryError::NotFound);
        }
        let (text, _) = crate::workspace::read_text(&self.dir, file, import::MAX_IMPORT_BYTES)
            .map_err(export::denied)?;
        self.propose(import::parse(file, &text))
    }

    /// The path is read once and dropped: only the base name is kept, for labels.
    fn import_picked(&self, approver: &dyn MemoryApprover) -> Result<MemoryView> {
        let Some(path) = approver.pick_markdown() else {
            return self.view();
        };
        let text = import::read_bounded(std::fs::File::open(&path).map_err(|_| MemoryError::Io)?)?;
        let name: String = path
            .file_name()
            .map_or_else(
                || "Picked file".into(),
                |n| n.to_string_lossy().into_owned(),
            )
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        self.propose(import::parse(&name, &text))
    }

    fn export_block(&self) -> Result<(u64, String)> {
        let Some((_, snap)) = identity::bound_snapshot(&self.local, &self.key)? else {
            return Err(MemoryError::NotBound);
        };
        Ok((snap.version, export::block(&snap.brief, &snap.lessons)))
    }

    fn export(&self, approver: &dyn MemoryApprover, expected: u64) -> Result<MemoryView> {
        let (version, block) = self.export_block()?;
        if version != expected {
            return Err(MemoryError::Conflict);
        }
        let target = format!(
            "{}/{}",
            self.display.trim_end_matches(['/', '\\']),
            export::TARGET
        );
        export::write(&self.dir, &block, || approver.export(&target, true))?;
        self.view()
    }
}

#[tauri::command]
pub(crate) async fn memory_import_scan(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<Vec<String>> {
    command(window, workspace_id, |ws, _| {
        Ok(import::candidates(&ws.dir))
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_import(
    window: WebviewWindow,
    workspace_id: String,
    file: String,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, _| ws.import_file(&file)).await
}

#[tauri::command]
pub(crate) async fn memory_import_pick(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<MemoryView> {
    command(window, workspace_id, |ws, approver| {
        ws.import_picked(approver)
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_export_preview(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<String> {
    command(window, workspace_id, |ws, _| Ok(ws.export_block()?.1)).await
}

#[tauri::command]
pub(crate) async fn memory_export(
    window: WebviewWindow,
    workspace_id: String,
    expected: u64,
) -> Result<MemoryView> {
    command(window, workspace_id, move |ws, approver| {
        ws.export(approver, expected)
    })
    .await
}

/// Asks the model to draft the brief from workspace files. Nothing is saved: the
/// draft only becomes proposals. Cloud use needs consent that lists every file sent.
#[tauri::command]
pub(crate) async fn memory_draft_brief(
    window: WebviewWindow,
    workspace_id: String,
    model_id: String,
    local_server: String,
    local_model: Option<String>,
) -> Result<MemoryView> {
    use crate::ask::{self, cloud};
    let cloud = match model_id.as_str() {
        // Auto never reaches the cloud here: that needs an explicit choice.
        ask::MODEL | ask::AUTO => false,
        cloud::ID => true,
        _ => return Err(MemoryError::InvalidInput),
    };
    let base = ask::local_base(&local_server).map_err(|_| MemoryError::InvalidInput)?;
    let local_model = local_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    if local_model
        .as_deref()
        .is_some_and(|m| m.len() > 256 || m.chars().any(char::is_control))
    {
        return Err(MemoryError::InvalidInput);
    }
    let resources = workbench(&window).map_err(|_| MemoryError::WorkspaceDenied)?;
    let local = window
        .path()
        .app_local_data_dir()
        .map_err(|_| MemoryError::Io)?;
    let sources = {
        let (resources, window, id) = (resources.clone(), window.clone(), workspace_id.clone());
        tauri::async_runtime::spawn_blocking(move || {
            let mut registry = resources
                .workspace
                .registry()
                .map_err(|_| MemoryError::WorkspaceDenied)?;
            let ws = authorize(&registry, window.label(), &id, &local)?;
            // Ask before reading anything out: a pending offer must be answered first.
            let captured = match ws.resolve()? {
                Resolution::Offer { .. } => return Err(MemoryError::NotBound),
                Resolution::Bound(id) => Some(id),
                Resolution::Unbound => None,
            };
            let paths = registry
                .ask_index_state(window.label(), &id)
                .ok()
                .flatten()
                .map(|index| index.paths(400))
                .unwrap_or_default();
            Ok((draft::gather(&ws.dir, paths), captured))
        })
        .await
        .map_err(|_| MemoryError::Io)??
    };
    let (sources, captured) = sources;
    let model = if cloud {
        cloud::MODEL.to_owned()
    } else {
        local_model.clone().unwrap_or_else(|| ask::MODEL.to_owned())
    };
    let check = || {
        resources
            .workspace
            .registry()
            .and_then(|r| r.language_root(window.label(), &workspace_id).map(drop))
            .map_err(|_| ask::Error::WorkspaceDenied)
    };
    let authorization = if cloud {
        let key = tauri::async_runtime::spawn_blocking(cloud::authorization)
            .await
            .map_err(|_| MemoryError::Io)?
            .map_err(|_| MemoryError::ApprovalDeclined)?;
        cloud::approve_review(
            &window,
            "Send these project files to OpenRouter to draft a brief?",
            String::new(),
            draft::review(&model, &sources),
            &check,
        )
        .await
        .map_err(|_| MemoryError::ApprovalDeclined)?;
        Some(key)
    } else {
        None
    };
    let client = ask::inference_client(cloud).map_err(|_| MemoryError::Io)?;
    let mut request = client.post(if cloud {
        cloud::ENDPOINT.to_owned()
    } else {
        format!("{base}/v1/chat/completions")
    });
    if let Some(key) = authorization {
        request = request.header(reqwest::header::AUTHORIZATION, key);
    }
    let reply = draft::complete(
        request,
        cloud,
        cloud.then_some(cloud::MODEL).or(local_model.as_deref()),
        draft::messages(&sources),
    )
    .await?;
    command(window, workspace_id, move |ws, _| {
        ws.propose_from(captured, draft::parse(&model, &reply, now())?)
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_unbind(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<MemoryView> {
    command(window, workspace_id, |ws, _| {
        identity::unbind(&ws.local, &ws.key)?;
        ws.view()
    })
    .await
}

#[tauri::command]
pub(crate) async fn memory_clear(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<MemoryView> {
    command(window, workspace_id, |ws, approver| ws.clear(approver)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::model::{LessonKind, LessonSource, LessonStatus, Scope};
    use crate::workspace::WorkspaceService;
    use std::cell::Cell;

    struct Approver {
        answer: bool,
        asked: Cell<usize>,
        picked: Option<PathBuf>,
    }

    impl Approver {
        fn new(answer: bool) -> Self {
            Self {
                answer,
                asked: Cell::new(0),
                picked: None,
            }
        }
    }

    impl MemoryApprover for Approver {
        fn attach(&self, _: &str, _: usize, _: u64) -> bool {
            self.asked.set(self.asked.get() + 1);
            self.answer
        }
        fn clear(&self, _: &str, _: usize) -> bool {
            self.asked.set(self.asked.get() + 1);
            self.answer
        }
        fn export(&self, _: &str, _: bool) -> bool {
            self.asked.set(self.asked.get() + 1);
            self.answer
        }
        fn pick_markdown(&self) -> Option<PathBuf> {
            self.picked.clone()
        }
    }

    fn folder(local: &Path, key: &str, name: &str) -> Workspace {
        Workspace {
            local: local.to_owned(),
            key: key.into(),
            name: name.into(),
            identity: Some(ProjectIdentity {
                root_commit: "c1".into(),
                name: name.into(),
            }),
            dir: Dir::open_ambient_dir(local, cap_std::ambient_authority()).unwrap(),
            display: local.display().to_string(),
        }
    }

    fn lesson(text: &str, path: &str) -> Lesson {
        Lesson {
            command: None,
            id: Uuid::new_v4(),
            kind: LessonKind::Rule,
            text: text.into(),
            scope: Scope {
                paths: vec![path.into()],
                symbols: Vec::new(),
            },
            evidence: Vec::new(),
            weight: 0,
            status: LessonStatus::Active,
            source: LessonSource::Hand,
            created: 1,
            updated: 1,
        }
    }

    fn save(ws: &Workspace, l: &Lesson) -> Result<MemoryView> {
        let version = ws.view()?.version;
        ws.write(|s| {
            s.save_lesson(version, &normalized(l.clone())?, Actor::Developer)
                .map(drop)
        })
    }

    #[test]
    fn memory_permissions_match_workbench_commands() {
        crate::permission_tests::assert_workbench_only_permission(
            include_str!("../../permissions/memory.toml"),
            "allow-memory",
            "memory::commands::",
            21,
        );
    }

    #[test]
    fn memory_views_match_the_shared_contract() {
        let dir = tempfile::tempdir().unwrap();
        let ws = folder(dir.path(), "A", "turing");
        let mut l = lesson("Use pnpm", "src/a");
        l.id = Uuid::from_u128(1);
        save(&ws, &l).unwrap();
        let mut view = ws.view().unwrap();
        view.lessons[0].created = 1;
        view.brief
            .sections
            .insert(BriefSection::Purpose, "An IDE".into());
        view.proposals.push(Proposal {
            id: Uuid::from_u128(2),
            change: ProposedChange::Brief {
                section: BriefSection::Conventions,
                text: "Tabs".into(),
            },
            origin: "Ask conventions".into(),
            flags: Vec::new(),
            created: 3,
        });
        view.history_from = Some(0);
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            *crate::contract_fixtures::at("/memory/view")
        );
        let offer = MemoryView::empty(
            "offer",
            Some(OfferView {
                name: "turing".into(),
                lessons: 2,
                last_used: 5,
            }),
        );
        assert_eq!(
            serde_json::to_value(&offer).unwrap(),
            *crate::contract_fixtures::at("/memory/offerView")
        );
    }

    #[test]
    fn an_unauthorized_workspace_is_denied() {
        let service = WorkspaceService::for_window("main");
        let folder_dir = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let id = service
            .registry()
            .unwrap()
            .register("main", folder_dir.path())
            .unwrap()
            .id;
        let registry = service.registry().unwrap();
        assert!(authorize(&registry, "main", &id, local.path()).is_ok());
        for (label, id) in [("main", "nope"), ("other", id.as_str())] {
            assert!(matches!(
                authorize(&registry, label, id, local.path()),
                Err(MemoryError::WorkspaceDenied)
            ));
        }
        // Denial happens before any memory is touched.
        assert!(!local.path().join("memory").exists());
    }

    /// A workspace whose files live in `files`, apart from the memory in `local`.
    fn with_files(local: &Path, files: &Path) -> Workspace {
        Workspace {
            dir: Dir::open_ambient_dir(files, cap_std::ambient_authority()).unwrap(),
            display: files.display().to_string(),
            ..folder(local, "A", "turing")
        }
    }

    #[test]
    fn import_only_adds_proposals() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        std::fs::write(
            files.path().join("CLAUDE.md"),
            "# Purpose\nAn IDE\n# Tips\n- Use pnpm\n",
        )
        .unwrap();
        assert_eq!(import::candidates(&ws.dir), ["CLAUDE.md"]);
        let view = ws.import_file("CLAUDE.md").unwrap();
        assert_eq!(view.proposals.len(), 2);
        assert!(view.lessons.is_empty() && view.brief.sections.is_empty());
        assert_eq!(view.proposals[0].origin, "Import: CLAUDE.md");
        // Only listed files can be imported.
        std::fs::write(files.path().join("notes.md"), "- x\n").unwrap();
        assert!(matches!(
            ws.import_file("notes.md"),
            Err(MemoryError::NotFound)
        ));
        assert!(matches!(
            ws.import_file("../x.md"),
            Err(MemoryError::NotFound)
        ));
    }

    /// Runs the drafting path against a scripted local model; returns the outcome
    /// and the request body the model received.
    fn draft_with(ws: &Workspace, reply: &str) -> (Result<MemoryView>, String) {
        let sources = draft::gather(&ws.dir, vec!["src/lib.rs".into()]);
        let frame = serde_json::json!({"choices":[{"delta":{"content":reply}}]});
        let frames: &'static str = Box::leak(format!("data: {frame}\n\ndata: [DONE]\n\n").into());
        let (url, server) = crate::ask::fake_server::serve(frames);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let reply = tauri::async_runtime::block_on(draft::complete(
            client.post(url),
            false,
            Some("tiny"),
            draft::messages(&sources),
        ))
        .unwrap();
        let outcome = draft::parse("tiny", &reply, 1).and_then(|p| ws.propose(p));
        (outcome, server.join().unwrap())
    }

    #[test]
    fn a_draft_becomes_proposals_not_memory() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        std::fs::write(files.path().join("README.md"), "Turing is an IDE.").unwrap();
        let (view, body) = draft_with(
            &ws,
            "```json\n{\"purpose\":\"An IDE\",\"structure\":\"  \",\"conventions\":\"Use pnpm\"}\n```",
        );
        let view = view.unwrap();
        assert_eq!(view.proposals.len(), 2);
        assert!(view.brief.sections.is_empty() && view.lessons.is_empty());
        assert_eq!(view.proposals[0].origin, "Drafted by tiny");
        assert!(body.contains("=== FILE README.md ===") && body.contains("src/lib.rs"));
    }

    #[test]
    fn malformed_model_output_adds_nothing() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        let (outcome, _) = draft_with(&ws, "Sure! {\"purpose\":\"x\"}");
        assert!(matches!(outcome, Err(MemoryError::InvalidInput)));
        assert!(ws.view().unwrap().proposals.is_empty());
    }

    #[test]
    fn the_cloud_consent_lists_every_file_sent() {
        let files = tempfile::tempdir().unwrap();
        std::fs::create_dir(files.path().join("docs")).unwrap();
        std::fs::write(files.path().join("README.md"), "a").unwrap();
        std::fs::write(files.path().join("AGENTS.md"), "b").unwrap();
        std::fs::write(files.path().join("docs/design.md"), "c").unwrap();
        std::fs::write(files.path().join("docs/big.md"), "x".repeat(17 * 1024)).unwrap();
        let dir = Dir::open_ambient_dir(files.path(), cap_std::ambient_authority()).unwrap();
        let paths: Vec<String> = (0..450).map(|i| format!("src/f{i}.rs")).collect();
        let sources = draft::gather(&dir, paths);
        let review = draft::review("qwen/qwen3-coder", &sources);
        assert_eq!(sources.paths.len(), 400);
        assert_eq!(sources.files.len(), 3);
        for (path, _) in &sources.files {
            assert!(review.contains(path), "{path}");
        }
        assert!(review.contains("src/f399.rs") && !review.contains("src/f400.rs"));
        assert!(!review.contains("big.md"));
    }

    #[test]
    fn a_draft_cannot_recreate_cleared_memory() {
        let dir = tempfile::tempdir().unwrap();
        let ws = folder(dir.path(), "A", "turing");
        save(&ws, &lesson("Use pnpm", "src")).unwrap();
        let was = match ws.resolve().unwrap() {
            Resolution::Bound(id) => Some(id),
            other => panic!("{other:?}"),
        };
        ws.clear(&Approver::new(true)).unwrap();
        let proposals = draft::parse("m", "{\"purpose\":\"p\"}", 1).unwrap();
        assert!(matches!(
            ws.propose_from(was, proposals.clone()),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(ws.view().unwrap().status, "none");
        // Bound meanwhile: an unbound capture must not create a second memory.
        let other = folder(dir.path(), "B", "elsewhere");
        save(&other, &lesson("x", "src")).unwrap();
        assert!(matches!(
            other.propose_from(None, proposals.clone()),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(ws.propose_from(None, proposals).unwrap().proposals.len(), 1);
    }

    #[test]
    fn an_oversized_workspace_file_is_too_large_to_import() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        std::fs::write(files.path().join("AGENTS.md"), vec![b'x'; 257 * 1024]).unwrap();
        assert!(matches!(
            ws.import_file("AGENTS.md"),
            Err(MemoryError::TooLarge)
        ));
    }

    #[test]
    fn an_import_past_the_proposal_cap_adds_nothing() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        let rules: String = (0..201).map(|i| format!("- Rule {i}\n")).collect();
        std::fs::write(files.path().join("AGENTS.md"), format!("# Tips\n{rules}")).unwrap();
        assert!(matches!(
            ws.import_file("AGENTS.md"),
            Err(MemoryError::TooMany)
        ));
        assert!(ws.view().unwrap().proposals.is_empty());
    }

    #[test]
    fn a_picked_file_is_parsed_once_and_bounded() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        let big = files.path().join("big.md");
        std::fs::write(&big, vec![b'x'; 257 * 1024]).unwrap();
        let mut approver = Approver::new(true);
        approver.picked = Some(big);
        assert!(matches!(
            ws.import_picked(&approver),
            Err(MemoryError::TooLarge)
        ));
        let small = files.path().join("rules.md");
        std::fs::write(&small, "# Tips\n- Use pnpm\n").unwrap();
        approver.picked = Some(small.clone());
        let view = ws.import_picked(&approver).unwrap();
        assert_eq!(view.proposals[0].origin, "Import: rules.md");
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains(&small.display().to_string()));
        // Cancelling the picker changes nothing.
        approver.picked = None;
        assert_eq!(ws.import_picked(&approver).unwrap().proposals.len(), 1);
    }

    #[test]
    fn export_needs_the_viewed_version_and_a_confirmation() {
        let (local, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = with_files(local.path(), files.path());
        save(&ws, &lesson("Use pnpm", "src")).unwrap();
        let version = ws.view().unwrap().version;
        let no = Approver::new(false);
        assert!(matches!(
            ws.export(&no, version + 1),
            Err(MemoryError::Conflict)
        ));
        assert_eq!(no.asked.get(), 0);
        assert!(matches!(
            ws.export(&no, version),
            Err(MemoryError::ApprovalDeclined)
        ));
        assert!(!files.path().join("AGENTS.md").exists());
        ws.export(&Approver::new(true), version).unwrap();
        let written = std::fs::read_to_string(files.path().join("AGENTS.md")).unwrap();
        assert!(written.contains("- Use pnpm (paths: src)"));
        assert_eq!(ws.export_block().unwrap().1 + "\n", written);
    }

    #[test]
    fn dates_are_formatted_in_utc() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_781_136_000), "2026-06-11");
    }

    #[test]
    fn attach_binds_only_after_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let a = folder(p, "A", "turing");
        save(&a, &lesson("Use pnpm", "src")).unwrap();
        let b = folder(p, "B", "turing");
        assert_eq!(b.view().unwrap().status, "offer");
        // Viewing never binds.
        assert_eq!(b.view().unwrap().status, "offer");

        let no = Approver::new(false);
        let fresh = b.attach(&no, true).unwrap();
        assert_eq!(no.asked.get(), 1);
        assert_eq!((fresh.status, fresh.lessons.len()), ("bound", 0));

        let c = folder(p, "C", "turing");
        let yes = Approver::new(true);
        let joined = c.attach(&yes, true).unwrap();
        assert_eq!((joined.status, joined.lessons.len()), ("bound", 1));
        assert_eq!(joined.bound_folders, 2);

        let d = folder(p, "D", "turing");
        let never = Approver::new(true);
        assert_eq!(d.attach(&never, false).unwrap().lessons.len(), 0);
        assert_eq!(never.asked.get(), 0);
        assert!(matches!(d.attach(&yes, true), Err(MemoryError::Conflict)));
    }

    #[test]
    fn a_write_while_an_offer_is_pending_is_not_bound() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        save(&folder(p, "A", "turing"), &lesson("Use pnpm", "src")).unwrap();
        let b = folder(p, "B", "turing");
        assert!(matches!(
            save(&b, &lesson("Other", "src")),
            Err(MemoryError::NotBound)
        ));
        assert_eq!(b.view().unwrap().status, "offer");
        assert!(matches!(b.bound_store(), Err(MemoryError::NotBound)));
        // An unbound folder with no matching memory gets one on first write.
        let lone = folder(p, "L", "other");
        let lone = Workspace {
            identity: None,
            ..lone
        };
        assert_eq!(lone.view().unwrap().status, "none");
        assert_eq!(save(&lone, &lesson("Hi", "src")).unwrap().status, "bound");
    }

    #[test]
    fn scope_paths_are_normalized_and_bad_ones_refused() {
        let dir = tempfile::tempdir().unwrap();
        let ws = folder(dir.path(), "A", "turing");
        let view = save(&ws, &lesson("Use pnpm", ".\\src\\a")).unwrap();
        assert_eq!(view.lessons[0].scope.paths, ["src/a"]);
        assert!(matches!(
            save(&ws, &lesson("Escape", "../etc")),
            Err(MemoryError::InvalidInput)
        ));
    }

    #[test]
    fn clear_asks_first_and_removes_every_binding() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let a = folder(p, "A", "turing");
        save(&a, &lesson("Use pnpm", "src")).unwrap();
        let b = folder(p, "B", "turing");
        b.attach(&Approver::new(true), true).unwrap();
        let id = match a.resolve().unwrap() {
            Resolution::Bound(id) => id,
            other => panic!("{other:?}"),
        };

        let no = Approver::new(false);
        assert!(matches!(a.clear(&no), Err(MemoryError::ApprovalDeclined)));
        assert_eq!(no.asked.get(), 1);
        assert_eq!(a.view().unwrap().lessons.len(), 1);

        let yes = Approver::new(true);
        let cleared = a.clear(&yes).unwrap();
        assert_ne!(cleared.status, "bound");
        assert_eq!(identity::bound_folders(p, id).unwrap(), 0);
        assert!(!p.join("memory").join(id.to_string()).exists());
        assert_ne!(b.view().unwrap().status, "bound");
        assert!(matches!(a.clear(&yes), Err(MemoryError::NotBound)));
    }
}
