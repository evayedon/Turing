//! Declarative extension manifests. Contributions are data validated by the native host.

mod install;
mod manifest;
mod theme;

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExtensionError {
    InvalidManifest,
    UnsupportedVersion,
    UnknownCommand,
    UnknownToken,
    ContrastTooLow,
    InvalidSource,
    UnsafeEntry,
    TooLarge,
    NotFound,
    ApprovalDeclined,
    Io,
}

use crate::{
    agent::checkpoint::{atomic_write, read_limited},
    drafts::private_dir,
};
use manifest::{CommandContribution, Manifest, SnippetContribution, ThemeContribution};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ExtensionError>;
const STATE: &str = "installed.json";
const STATE_LIMIT: u64 = 16 * 1024 * 1024;
static STATE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Installed {
    manifest: Manifest,
    enabled: bool,
}

type State = BTreeMap<String, Installed>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledView {
    id: String,
    version: String,
    display_name: String,
    enabled: bool,
    capabilities: Vec<String>,
}

impl From<&Installed> for InstalledView {
    fn from(entry: &Installed) -> Self {
        let manifest = &entry.manifest;
        Self {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            display_name: manifest.display_name.clone(),
            enabled: entry.enabled,
            capabilities: capabilities(manifest),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallPreview {
    preview_id: Uuid,
    manifest: Manifest,
    update_of: Option<String>,
    changed: Vec<String>,
}

#[derive(Default, Serialize)]
pub(crate) struct Contributions {
    commands: Vec<(String, CommandContribution)>,
    themes: Vec<(String, ThemeContribution)>,
    snippets: Vec<SnippetContribution>,
}

struct Pending {
    preview: InstallPreview,
    prior: Option<Installed>,
    staged: tempfile::TempDir,
}

#[derive(Default)]
pub(crate) struct ExtensionService {
    pending: Mutex<Option<Pending>>,
}

fn capabilities(manifest: &Manifest) -> Vec<String> {
    let caps = &manifest.capabilities;
    [
        ("Commands", caps.commands.as_ref().map_or(0, Vec::len)),
        ("Themes", caps.themes.as_ref().map_or(0, Vec::len)),
        ("Snippets", caps.snippets.as_ref().map_or(0, Vec::len)),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(kind, count)| format!("{kind} ({count})"))
    .collect()
}

fn load(root: &Path) -> Result<State> {
    let bytes = match read_limited(&root.join(STATE), STATE_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(State::new()),
        Err(_) => return Err(ExtensionError::Io),
    };
    let entries: State =
        serde_json::from_slice(&bytes).map_err(|_| ExtensionError::InvalidManifest)?;
    for (id, entry) in &entries {
        if id != &entry.manifest.id {
            return Err(ExtensionError::InvalidManifest);
        }
        manifest::parse(&serde_json::to_vec(&entry.manifest).map_err(|_| ExtensionError::Io)?)?;
    }
    Ok(entries)
}

fn save(root: &Path, entries: &State) -> Result<()> {
    let bytes = serde_json::to_vec(entries).map_err(|_| ExtensionError::Io)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(ExtensionError::TooLarge);
    }
    atomic_write(root, STATE, &bytes).map_err(|_| ExtensionError::Io)
}

impl ExtensionService {
    pub(crate) fn clear_preview(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.take();
        }
    }

    fn pick(&self, root: &Path, source: &Path) -> Result<InstallPreview> {
        let staging = root.join("staging");
        private_dir(&staging).map_err(|_| ExtensionError::Io)?;
        let staged = tempfile::tempdir_in(staging).map_err(|_| ExtensionError::Io)?;
        let manifest = install::stage(source, staged.path())?;
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        let prior = load(root)?.remove(&manifest.id);
        let caps = &manifest.capabilities;
        let changed = prior.as_ref().map_or_else(Vec::new, |prior| {
            let old = &prior.manifest.capabilities;
            [
                ("Commands", old.commands != caps.commands),
                ("Themes", old.themes != caps.themes),
                ("Snippets", old.snippets != caps.snippets),
            ]
            .into_iter()
            .filter(|(_, changed)| *changed)
            .map(|(name, _)| name.into())
            .collect()
        });
        let preview_id = Uuid::new_v4();
        let pending = Pending {
            preview: InstallPreview {
                preview_id,
                manifest: manifest.clone(),
                update_of: prior.as_ref().map(|entry| entry.manifest.version.clone()),
                changed: changed.clone(),
            },
            prior,
            staged,
        };
        let update_of = pending.preview.update_of.clone();
        *self.pending.lock().map_err(|_| ExtensionError::Io)? = Some(pending);
        Ok(InstallPreview {
            preview_id,
            manifest,
            update_of,
            changed,
        })
    }

    fn install(
        &self,
        root: &Path,
        id: Uuid,
        approve: impl FnOnce(&InstallPreview) -> bool,
    ) -> Result<InstalledView> {
        let pending = {
            let mut slot = self.pending.lock().map_err(|_| ExtensionError::Io)?;
            if !slot
                .as_ref()
                .is_some_and(|pending| pending.preview.preview_id == id)
            {
                return Err(ExtensionError::NotFound);
            }
            slot.take().ok_or(ExtensionError::NotFound)?
        };
        if !approve(&pending.preview) {
            return Err(ExtensionError::ApprovalDeclined);
        }
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        let mut entries = load(root)?;
        let manifest = pending.preview.manifest;
        if entries.get(&manifest.id) != pending.prior.as_ref() {
            return Err(ExtensionError::InvalidManifest);
        }
        let extension = root.join(&manifest.id);
        private_dir(&extension).map_err(|_| ExtensionError::Io)?;
        let destination = extension.join(&manifest.version);
        let registered = pending
            .prior
            .as_ref()
            .is_some_and(|prior| prior.manifest.version == manifest.version);
        install::clear_orphan(root, &manifest.id, &manifest.version, registered)?;
        fs::rename(pending.staged.path(), &destination).map_err(|_| ExtensionError::Io)?;
        let entry = Installed {
            manifest,
            enabled: pending.prior.as_ref().is_none_or(|prior| prior.enabled),
        };
        let view = InstalledView::from(&entry);
        entries.insert(entry.manifest.id.clone(), entry);
        if let Err(error) = save(root, &entries) {
            // A directory sync can fail after the state was replaced. Keep files if state now owns them.
            if load(root).ok().is_some_and(|state| {
                state
                    .get(&view.id)
                    .is_none_or(|entry| entry.manifest.version != view.version)
            }) {
                let _ = fs::remove_dir_all(destination);
            }
            return Err(error);
        }
        Ok(view)
    }

    fn remove(root: &Path, id: &str, approve: impl FnOnce(&Installed) -> bool) -> Result<()> {
        let expected = {
            let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
            load(root)?.remove(id).ok_or(ExtensionError::NotFound)?
        };
        if !approve(&expected) {
            return Err(ExtensionError::ApprovalDeclined);
        }
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        let mut entries = load(root)?;
        if entries.get(id) != Some(&expected) {
            return Err(ExtensionError::NotFound);
        }
        entries.remove(id);
        save(root, &entries)?;
        match fs::remove_dir_all(root.join(id)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(ExtensionError::Io),
        }
    }
}

fn root(window: &WebviewWindow) -> Result<PathBuf> {
    let root = window
        .path()
        .app_local_data_dir()
        .map_err(|_| ExtensionError::Io)?;
    fs::create_dir_all(&root).map_err(|_| ExtensionError::Io)?;
    let root = root.join("extensions");
    private_dir(&root).map_err(|_| ExtensionError::Io)?;
    Ok(root)
}

async fn command<T: Send + 'static>(
    window: WebviewWindow,
    run: impl FnOnce(WebviewWindow, PathBuf, &ExtensionService) -> Result<T> + Send + 'static,
) -> Result<T> {
    let resources =
        crate::windows::workbench(&window).map_err(|_| ExtensionError::InvalidSource)?;
    tauri::async_runtime::spawn_blocking(move || {
        let root = root(&window)?;
        run(window, root, &resources.extensions)
    })
    .await
    .map_err(|_| ExtensionError::Io)?
}

fn confirm(window: &WebviewWindow, title: &str, message: &str, action: &str) -> bool {
    window
        .dialog()
        .message(crate::ask::cloud::dialog_text(message))
        .title(title)
        .kind(MessageDialogKind::Warning)
        .parent(window)
        .buttons(MessageDialogButtons::OkCancelCustom(
            action.into(),
            "Cancel".into(),
        ))
        .blocking_show()
}

#[tauri::command]
pub(crate) async fn extensions_pick(window: WebviewWindow) -> Result<Option<InstallPreview>> {
    command(window, |window, root, service| {
        let selected = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Choose Extension Folder")
            .blocking_pick_folder();
        selected
            .map(|selection| {
                let source = selection
                    .into_path()
                    .map_err(|_| ExtensionError::InvalidSource)?;
                service.pick(&root, &source)
            })
            .transpose()
    })
    .await
}

#[tauri::command]
pub(crate) async fn extensions_install(
    window: WebviewWindow,
    preview_id: Uuid,
) -> Result<InstalledView> {
    command(window, move |window, root, service| {
        service.install(&root, preview_id, |preview| {
            let manifest = &preview.manifest;
            let granted = capabilities(manifest);
            let granted = if granted.is_empty() {
                "None".into()
            } else {
                granted.join(", ")
            };
            let update = preview.update_of.as_ref().map_or_else(String::new, |old| {
                format!(
                    "\nInstalled version: {old}\nChanged capabilities: {}",
                    if preview.changed.is_empty() {
                        "None".into()
                    } else {
                        preview.changed.join(", ")
                    }
                )
            });
            confirm(
                &window,
                "Install extension?",
                &format!(
                    "{} ({})\nVersion {}{update}\nDeclared capabilities: {granted}",
                    manifest.display_name, manifest.id, manifest.version
                ),
                "Install",
            )
        })
    })
    .await
}

#[tauri::command]
pub(crate) async fn extensions_list(window: WebviewWindow) -> Result<Vec<InstalledView>> {
    command(window, |_, root, _| {
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        Ok(load(&root)?.values().map(InstalledView::from).collect())
    })
    .await
}

#[tauri::command]
pub(crate) async fn extensions_set_enabled(
    window: WebviewWindow,
    id: String,
    enabled: bool,
) -> Result<()> {
    command(window, move |_, root, _| {
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        let mut entries = load(&root)?;
        entries
            .get_mut(&id)
            .ok_or(ExtensionError::NotFound)?
            .enabled = enabled;
        save(&root, &entries)
    })
    .await
}

#[tauri::command]
pub(crate) async fn extensions_remove(window: WebviewWindow, id: String) -> Result<()> {
    command(window, move |window, root, _| {
        ExtensionService::remove(&root, &id, |entry| {
            confirm(
                &window,
                "Remove extension?",
                &format!(
                    "Remove {} ({}) and its installed files?",
                    entry.manifest.display_name, entry.manifest.id
                ),
                "Remove",
            )
        })
    })
    .await
}

#[tauri::command]
pub(crate) async fn extensions_contributions(window: WebviewWindow) -> Result<Contributions> {
    command(window, |_, root, _| {
        let _state = STATE_LOCK.lock().map_err(|_| ExtensionError::Io)?;
        let mut out = Contributions::default();
        for Installed { manifest, enabled } in
            load(&root)?.into_values().filter(|entry| entry.enabled)
        {
            debug_assert!(enabled);
            let display_name = manifest.display_name;
            let caps = manifest.capabilities;
            out.commands.extend(
                caps.commands
                    .into_iter()
                    .flatten()
                    .map(|command| (display_name.clone(), command)),
            );
            let id = manifest.id;
            out.themes.extend(
                caps.themes
                    .into_iter()
                    .flatten()
                    .map(|theme| (id.clone(), theme)),
            );
            out.snippets.extend(caps.snippets.into_iter().flatten());
        }
        Ok(out)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str, version: &str, capabilities: serde_json::Value) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        let manifest = serde_json::json!({
            "manifestVersion": 1, "id": "demo.tools", "version": version,
            "displayName": name, "capabilities": capabilities,
        });
        fs::write(
            folder.path().join("turing-extension.json"),
            manifest.to_string(),
        )
        .unwrap();
        folder
    }

    #[test]
    fn retries_an_orphaned_install() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let destination = path.join("demo.tools/1.0.0");
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("orphan"), b"old contents").unwrap();
        assert!(load(path).unwrap().is_empty());

        let service = ExtensionService::default();
        let source = source("Demo", "1.0.0", serde_json::json!({}));
        let preview = service.pick(path, source.path()).unwrap();
        service.install(path, preview.preview_id, |_| true).unwrap();

        assert_eq!(load(path).unwrap()["demo.tools"].manifest.version, "1.0.0");
        assert!(destination.join("turing-extension.json").is_file());
        assert!(!destination.join("orphan").exists());
    }

    #[test]
    fn refuses_to_replace_a_registered_version() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let service = ExtensionService::default();
        let original = source("Original", "1.0.0", serde_json::json!({}));
        let preview = service.pick(path, original.path()).unwrap();
        service.install(path, preview.preview_id, |_| true).unwrap();

        let registry = fs::read(path.join(STATE)).unwrap();
        let manifest = path.join("demo.tools/1.0.0/turing-extension.json");
        let installed = fs::read(&manifest).unwrap();
        let replacement = source("Replacement", "1.0.0", serde_json::json!({}));
        let preview = service.pick(path, replacement.path()).unwrap();
        assert!(matches!(
            service.install(path, preview.preview_id, |_| true),
            Err(ExtensionError::InvalidSource)
        ));
        assert_eq!(fs::read(path.join(STATE)).unwrap(), registry);
        assert_eq!(fs::read(manifest).unwrap(), installed);
    }

    #[test]
    fn extension_permissions_match_workbench_commands() {
        crate::permission_tests::assert_workbench_only_permission(
            include_str!("../permissions/extensions.toml"),
            "allow-extensions",
            "extensions::",
            6,
        );
    }

    #[test]
    fn shared_contract_matches_the_native_allowlists_and_errors() {
        use crate::contract_fixtures::at;
        use ExtensionError::*;
        assert_eq!(
            serde_json::json!([
                InvalidManifest,
                UnsupportedVersion,
                UnknownCommand,
                UnknownToken,
                ContrastTooLow,
                InvalidSource,
                UnsafeEntry,
                TooLarge,
                NotFound,
                ApprovalDeclined,
                Io
            ]),
            *at("/extensions/errors"),
        );
        assert_eq!(
            serde_json::json!(manifest::TURING_COMMANDS),
            *at("/extensions/commands")
        );
        assert_eq!(
            serde_json::json!(manifest::SNIPPET_LANGUAGES),
            *at("/extensions/languages")
        );
    }

    #[test]
    fn install_update_and_remove_require_approval() {
        let root = tempfile::tempdir().unwrap();
        let service = ExtensionService::default();
        let first = source("Demo", "1.0.0", serde_json::json!({}));
        let update = source(
            "Demo",
            "2.0.0",
            serde_json::json!({"commands":[{"title":"Find","command":"find"}]}),
        );
        let path = root.path();
        let preview = service.pick(path, first.path()).unwrap();
        assert!(matches!(
            service.install(path, preview.preview_id, |_| false),
            Err(ExtensionError::ApprovalDeclined)
        ));
        assert!(load(path).unwrap().is_empty());
        assert!(!path.join("demo.tools").exists());
        let preview = service.pick(path, first.path()).unwrap();
        let view = service.install(path, preview.preview_id, |_| true).unwrap();
        assert_eq!(view.version, "1.0.0");
        assert!(path
            .join("demo.tools/1.0.0/turing-extension.json")
            .is_file());

        let preview = service.pick(path, update.path()).unwrap();
        assert_eq!(preview.changed, ["Commands"]);
        assert!(matches!(
            service.install(path, preview.preview_id, |_| false),
            Err(ExtensionError::ApprovalDeclined)
        ));
        assert_eq!(load(path).unwrap()["demo.tools"].manifest.version, "1.0.0");

        let preview = service.pick(path, update.path()).unwrap();
        assert_eq!(
            service
                .install(path, preview.preview_id, |_| true)
                .unwrap()
                .version,
            "2.0.0"
        );
        assert_eq!(
            ExtensionService::remove(path, "demo.tools", |_| false),
            Err(ExtensionError::ApprovalDeclined)
        );
        assert!(path.join("demo.tools/2.0.0").is_dir());
        ExtensionService::remove(path, "demo.tools", |_| true).unwrap();
        assert!(load(path).unwrap().is_empty());
        assert!(!path.join("demo.tools").exists());
    }
}
