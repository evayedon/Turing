use super::{
    approval::NativeMcpApprover,
    secrets::{self, Keyring},
    store::{CwdMode, McpStore, SecretName, ServerDefinition, Transport, WorkspaceAccess},
    tools::{self, ToolInfo, ToolRule},
    workspace_grant_support, McpError, McpService, ServerState, StartContext, INIT_TIMEOUT,
};
use crate::windows::{workbench, Resources};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

type Result<T> = std::result::Result<T, McpError>;
static DEFINITION_CHANGES: Mutex<()> = Mutex::new(());

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServerView {
    id: Uuid,
    name: String,
    transport: Transport,
    workspace_access: WorkspaceAccess,
    workspace_access_unavailable: Option<&'static str>,
    enabled: bool,
    status: &'static str,
    sandboxed: Option<bool>,
    sandbox_label: Option<String>,
    error: Option<McpError>,
    stderr: Vec<String>,
    secrets: Vec<SecretView>,
    tools: Vec<ToolView>,
}

#[derive(Serialize)]
struct SecretView {
    #[serde(flatten)]
    name: SecretName,
    set: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolView {
    #[serde(flatten)]
    info: ToolInfo,
    rule: ToolRule,
    suggested_rule: ToolRule,
    changed: bool,
    allow_available: bool,
}

struct Context {
    window: WebviewWindow,
    resources: Arc<Resources>,
    store: McpStore,
}

struct Workspace<'a> {
    context: &'a Context,
    id: &'a str,
    key: String,
    display_path: String,
}

impl Context {
    fn workspace<'a>(&'a self, id: &'a str) -> Result<Workspace<'a>> {
        let registry = self
            .resources
            .workspace
            .registry()
            .map_err(|_| McpError::WorkspaceDenied)?;
        registry
            .language_root(self.window.label(), id)
            .map_err(|_| McpError::WorkspaceDenied)?;
        let (key, display_path) = crate::drafts::approved(&registry, self.window.label(), id)
            .map_err(|_| McpError::WorkspaceDenied)?;
        Ok(Workspace {
            context: self,
            id,
            key,
            display_path,
        })
    }

    fn definition(&self, id: Uuid) -> Result<ServerDefinition> {
        self.store
            .definitions()?
            .into_iter()
            .find(|def| def.id == id)
            .ok_or(McpError::NotFound)
    }
}

impl Workspace<'_> {
    fn service(&self) -> &McpService {
        &self.context.resources.mcp
    }

    fn view(&self, definition: ServerDefinition) -> Result<ServerView> {
        let store = &self.context.store;
        let id = definition.id;
        let cache = tools::cached(store, id);
        let allow_available = !tools::local_unsandboxed(&definition, &cache);
        let rules = store
            .workspace(&self.key)?
            .servers
            .remove(&id)
            .unwrap_or_default();
        let secrets = definition
            .secrets
            .into_iter()
            .map(|name| {
                let set = secrets::is_set(&Keyring, id, &name)?;
                Ok(SecretView { name, set })
            })
            .collect::<Result<_>>()?;
        let tools = cache
            .tools
            .into_iter()
            .map(|info| {
                let entry = rules.tools.get(&info.name);
                let rule = tools::effective_rule(entry, &info, !allow_available);
                let changed =
                    entry.is_some_and(|entry| entry.changed || entry.identity != info.identity);
                ToolView {
                    suggested_rule: tools::suggested_rule(info.annotations.as_ref()),
                    rule,
                    changed,
                    allow_available,
                    info,
                }
            })
            .collect();
        let (status, error, stderr) = match self.service().state(self.id, id) {
            ServerState::Stopped => ("stopped", None, Vec::new()),
            ServerState::Starting => ("starting", None, Vec::new()),
            ServerState::Ready => ("ready", None, Vec::new()),
            ServerState::Failed { error, stderr } => ("failed", Some(error), stderr),
        };
        Ok(ServerView {
            id,
            name: definition.name,
            transport: definition.transport,
            workspace_access: definition.workspace_access,
            workspace_access_unavailable: workspace_grant_support().err(),
            enabled: rules.enabled,
            status,
            sandboxed: cache.sandboxed,
            sandbox_label: cache.sandbox_label,
            error,
            stderr,
            secrets,
            tools,
        })
    }

    fn discover(&self, def: &ServerDefinition) -> Result<()> {
        let approver = NativeMcpApprover(&self.context.window);
        let start = StartContext {
            store: &self.context.store,
            owner: self.context.window.label(),
            workspace_id: self.id,
            registry: &self.context.resources.workspace,
            approver: &approver,
            init_timeout: INIT_TIMEOUT,
        };
        tauri::async_runtime::block_on(self.service().discover(&start, def)).map(|_| ())
    }
}

async fn command<T: Send + 'static>(
    window: WebviewWindow,
    operation: impl FnOnce(Context) -> Result<T> + Send + 'static,
) -> Result<T> {
    let resources = workbench(&window).map_err(|_| McpError::WorkspaceDenied)?;
    tauri::async_runtime::spawn_blocking(move || {
        let local = window
            .path()
            .app_local_data_dir()
            .map_err(|_| McpError::Io)?;
        let store = McpStore::open(&local)?;
        operation(Context {
            window,
            resources,
            store,
        })
    })
    .await
    .map_err(|_| McpError::Io)?
}

#[tauri::command]
pub(crate) async fn mcp_servers(
    window: WebviewWindow,
    workspace_id: String,
) -> Result<Vec<ServerView>> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        workspace.service().recover_grants_once(&context.store);
        context
            .store
            .definitions()?
            .into_iter()
            .map(|def| workspace.view(def))
            .collect()
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct DefinitionInput {
    id: Option<Uuid>,
    name: String,
    transport: Transport,
    secrets: Vec<SecretName>,
    workspace_access: WorkspaceAccess,
}

fn validate_grant(access: WorkspaceAccess) -> Result<()> {
    if access == WorkspaceAccess::None || workspace_grant_support().is_ok() {
        Ok(())
    } else {
        Err(McpError::GrantUnavailable)
    }
}

#[tauri::command]
pub(crate) async fn mcp_server_save(
    window: WebviewWindow,
    workspace_id: String,
    input: DefinitionInput,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        validate_grant(input.workspace_access)?;
        let previous = input.id.map(|id| context.definition(id)).transpose()?;
        let transport = match input.transport {
            Transport::Http { url } => Transport::Http {
                url: super::url::validate_remote_url(&url)?.to_string(),
            },
            stdio => stdio,
        };
        let replace = previous
            .as_ref()
            .is_some_and(|def| def.transport != transport);
        let def = ServerDefinition {
            id: if replace {
                Uuid::new_v4()
            } else {
                input.id.unwrap_or_else(Uuid::new_v4)
            },
            name: input.name,
            transport,
            secrets: input.secrets,
            workspace_access: input.workspace_access,
        };
        def.validate()?;
        if !NativeMcpApprover(&context.window).save(&def, None, &workspace.display_path) {
            return Err(McpError::ApprovalDeclined);
        }
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        let workspace = context.workspace(&workspace_id)?;
        if let Some(previous) = previous {
            if context.definition(previous.id)? != previous {
                return Err(McpError::InvalidDefinition);
            }
            if replace {
                context
                    .store
                    .replace_definition(&Keyring, &previous, &def)?;
            } else if def.workspace_access > previous.workspace_access {
                context.store.save_raised_definition(&def, &workspace.key)?;
            } else {
                context.store.save_definition(&def)?;
            }
            crate::windows::stop_mcp_server(&context.window, previous.id);
            if replace {
                context.store.cleanup_removed(&Keyring, &previous)?;
            } else {
                for secret in previous
                    .secrets
                    .iter()
                    .filter(|secret| !def.secrets.contains(secret))
                {
                    secrets::remove(&Keyring, previous.id, secret)?;
                }
            }
        } else {
            context.store.save_definition(&def)?;
        }
        workspace.view(def)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_server_enable(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
    enabled: bool,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        let prior = context.definition(id)?;
        let was_enabled = context
            .store
            .workspace(&workspace.key)?
            .servers
            .get(&id)
            .is_some_and(|server| server.enabled);
        if enabled && !was_enabled && prior.workspace_access != WorkspaceAccess::None {
            validate_grant(prior.workspace_access)?;
            if !NativeMcpApprover(&context.window).grant(&prior, &workspace.display_path) {
                return Err(McpError::ApprovalDeclined);
            }
        }
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        let workspace = context.workspace(&workspace_id)?;
        let def = context.definition(id)?;
        if def != prior {
            return Err(McpError::InvalidDefinition);
        }
        context.store.update_workspace(&workspace.key, |settings| {
            settings.servers.entry(id).or_default().enabled = enabled;
            Ok(())
        })?;
        if !enabled {
            workspace.service().stop(workspace.id, id);
        }
        workspace.view(def)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_server_remove(window: WebviewWindow, id: Uuid) -> Result<()> {
    command(window, move |context| {
        let def = context.definition(id)?;
        if !NativeMcpApprover(&context.window).confirm(
            "Remove MCP server?",
            &format!("Remove {} and its stored credentials?", def.name),
            "Remove server",
        ) {
            return Err(McpError::ApprovalDeclined);
        }
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        if context.definition(id)? != def {
            return Err(McpError::InvalidDefinition);
        }
        crate::windows::stop_mcp_server(&context.window, id);
        let removed = context.store.remove_definition(id);
        let secrets = secrets::remove_all(&Keyring, &def);
        removed.and(secrets)
    })
    .await
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum SecretAction {
    Status,
    Save { value: String },
    Remove,
}

#[tauri::command]
pub(crate) async fn mcp_secret(
    window: WebviewWindow,
    id: Uuid,
    name: SecretName,
    action: SecretAction,
) -> Result<bool> {
    command(window, move |context| {
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        let def = context.definition(id)?;
        if !def.secrets.contains(&name) {
            return Err(McpError::InvalidSecretName);
        }
        match &action {
            SecretAction::Status => return secrets::is_set(&Keyring, id, &name),
            SecretAction::Save { value } => {
                if !valid_secret(value) {
                    return Err(McpError::InvalidDefinition);
                }
                secrets::set(&Keyring, id, &name, value)?;
            }
            SecretAction::Remove => secrets::remove(&Keyring, id, &name)?,
        }
        crate::windows::stop_mcp_server(&context.window, id);
        Ok(matches!(action, SecretAction::Save { .. }))
    })
    .await
}

fn valid_secret(value: &str) -> bool {
    value.len() >= super::redact::MIN_SECRET_LEN
        && value.len() <= 8192
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

#[tauri::command]
pub(crate) async fn mcp_tools(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        let def = context.definition(id)?;
        let view = workspace.view(def.clone())?;
        if view.enabled {
            workspace.discover(&def)?;
        }
        workspace.view(def)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_tool_rule(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
    tool: String,
    identity: String,
    rule: ToolRule,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        let def = context.definition(id)?;
        workspace.service().set_rule(
            &context.store,
            &workspace.key,
            id,
            &tool,
            &identity,
            rule,
            &|| {
                NativeMcpApprover(&context.window).confirm(
                    "Allow this MCP tool?",
                    &format!(
                        "Allow {} to call {tool} without asking each time in this workspace?",
                        def.name
                    ),
                    "Allow tool",
                ) && context.workspace(&workspace_id).is_ok()
            },
        )?;
        context.workspace(&workspace_id)?.view(def)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_server_access(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
    access: WorkspaceAccess,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        validate_grant(access)?;
        let prior = context.definition(id)?;
        let mut def = prior.clone();
        def.workspace_access = access;
        if access == WorkspaceAccess::None {
            if let Transport::Stdio { cwd, .. } = &mut def.transport {
                *cwd = CwdMode::DataDir;
            }
        }
        def.validate()?;
        let raised = access > prior.workspace_access;
        if raised && !NativeMcpApprover(&context.window).grant(&def, &workspace.display_path) {
            return Err(McpError::ApprovalDeclined);
        }
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        let workspace = context.workspace(&workspace_id)?;
        if context.definition(id)? != prior {
            return Err(McpError::InvalidDefinition);
        }
        if raised {
            context.store.save_raised_definition(&def, &workspace.key)?;
            crate::windows::stop_mcp_server(&context.window, id);
        } else if def != prior {
            context.store.save_definition(&def)?;
            crate::windows::stop_mcp_server(&context.window, id);
        }
        workspace.view(def)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_server_restart(
    window: WebviewWindow,
    workspace_id: String,
    id: Uuid,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        let def = context.definition(id)?;
        workspace.service().stop(workspace.id, id);
        if workspace.view(def.clone())?.enabled {
            workspace.discover(&def)?;
        }
        workspace.view(def)
    })
    .await
}

fn read_import(
    source: super::import::ImportSource,
    path: &std::path::Path,
) -> Result<Vec<super::import::Proposal>> {
    let bytes =
        crate::agent::checkpoint::read_limited(path, super::import::MAX_IMPORT_BYTES as u64)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    McpError::NotFound
                } else {
                    McpError::ImportInvalid
                }
            })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| McpError::ImportInvalid)?;
    super::import::parse(source, text)
}

fn hold_imports(
    context: &Context,
    proposals: Vec<super::import::Proposal>,
) -> Result<Vec<super::import::ProposalView>> {
    let views = proposals
        .iter()
        .map(super::import::Proposal::view)
        .collect();
    *context
        .resources
        .mcp_imports
        .lock()
        .map_err(|_| McpError::Io)? = proposals;
    Ok(views)
}

#[tauri::command]
pub(crate) async fn mcp_import_scan(
    window: WebviewWindow,
) -> Result<Vec<super::import::ProposalView>> {
    command(window, |context| {
        let home = context.window.path().home_dir().map_err(|_| McpError::Io)?;
        let config = context
            .window
            .path()
            .config_dir()
            .map_err(|_| McpError::Io)?;
        let mut proposals = Vec::new();
        for (source, path) in super::import::candidate_files(&home, &config) {
            match read_import(source, &path) {
                Ok(entries) => proposals.extend(entries),
                Err(McpError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        hold_imports(&context, proposals)
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_import_pick(
    window: WebviewWindow,
) -> Result<Vec<super::import::ProposalView>> {
    use tauri_plugin_dialog::DialogExt;
    command(window, |context| {
        let selected = context
            .window
            .dialog()
            .file()
            .set_parent(&context.window)
            .set_title("Choose MCP Configuration")
            .add_filter("JSON", &["json"])
            .blocking_pick_file();
        let Some(selected) = selected else {
            return Ok(Vec::new());
        };
        let path = selected.into_path().map_err(|_| McpError::ImportInvalid)?;
        hold_imports(
            &context,
            read_import(super::import::ImportSource::Picked, &path)?,
        )
    })
    .await
}

#[tauri::command]
pub(crate) async fn mcp_import_approve(
    window: WebviewWindow,
    workspace_id: String,
    proposal_id: Uuid,
    move_secrets: bool,
) -> Result<ServerView> {
    command(window, move |context| {
        let workspace = context.workspace(&workspace_id)?;
        let proposal = {
            let mut imports = context
                .resources
                .mcp_imports
                .lock()
                .map_err(|_| McpError::Io)?;
            let index = imports
                .iter()
                .position(|proposal| proposal.id == proposal_id)
                .ok_or(McpError::NotFound)?;
            imports.remove(index)
        };
        if !proposal.problems.is_empty()
            || (move_secrets
                && proposal
                    .literal
                    .iter()
                    .any(|(_, value)| !valid_secret(value)))
        {
            return Err(McpError::ImportInvalid);
        }
        let def = proposal.definition;
        def.validate()?;
        if !NativeMcpApprover(&context.window).save(
            &def,
            Some(&proposal.warnings),
            &workspace.display_path,
        ) {
            return Err(McpError::ApprovalDeclined);
        }
        let _changes = DEFINITION_CHANGES.lock().map_err(|_| McpError::Io)?;
        let workspace = context.workspace(&workspace_id)?;
        let saved = (|| {
            if move_secrets {
                for (name, value) in &proposal.literal {
                    secrets::set(&Keyring, def.id, name, value)?;
                }
            }
            context.store.save_definition(&def)
        })();
        if saved.is_err() && matches!(context.definition(def.id), Err(McpError::NotFound)) {
            let _ = secrets::remove_all(&Keyring, &def);
        }
        saved?;
        workspace.view(def)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_permissions_match_workbench_commands() {
        crate::permission_tests::assert_workbench_only_permission(
            include_str!("../../permissions/mcp.toml"),
            "allow-mcp",
            "mcp::commands::",
            12,
        );
    }

    #[test]
    fn mcp_views_and_errors_match_the_shared_contract() {
        use crate::contract_fixtures::at;
        use McpError::*;
        let mut proposal = super::super::import::parse(
            super::super::import::ImportSource::Picked,
            r#"{"mcpServers":{"Demo":{"command":"node","args":["server.js"],"env":{"TOKEN":"opaque-value"}}}}"#,
        ).unwrap().remove(0);
        proposal.id = Uuid::from_u128(1);
        proposal.definition.id = proposal.id;
        assert_eq!(
            serde_json::to_value(proposal.view()).unwrap(),
            *at("/mcp/proposalView")
        );
        let def = proposal.definition;
        let view = ServerView {
            id: def.id,
            name: def.name,
            transport: def.transport,
            workspace_access: def.workspace_access,
            workspace_access_unavailable: None,
            enabled: false,
            status: "stopped",
            sandboxed: None,
            sandbox_label: None,
            error: None,
            stderr: Vec::new(),
            secrets: def
                .secrets
                .into_iter()
                .map(|name| SecretView { name, set: false })
                .collect(),
            tools: Vec::new(),
        };
        assert_eq!(serde_json::to_value(view).unwrap(), *at("/mcp/serverView"));
        assert_eq!(
            serde_json::json!([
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
                AllowUnavailable,
                GrantUnavailable,
                ImportInvalid,
                Io,
                ToolChanged,
            ]),
            *at("/mcp/errors")
        );
    }

    #[test]
    fn secret_input_rejects_controls_unicode_and_excessive_length() {
        assert!(valid_secret("Bearer abc-123"));
        for invalid in ["", "abc", "abc\n", "abc\t", "é", &"a".repeat(8193)] {
            assert!(!valid_secret(invalid));
        }
    }

    #[test]
    fn picked_import_is_bounded_and_does_not_include_values() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("mcp.json");
        let text = r#"{"mcpServers":{"demo":{"command":"node","env":{"TOKEN":"opaque-value"}}}}"#;
        std::fs::write(&config, text).unwrap();
        let imported = read_import(super::super::import::ImportSource::Picked, &config).unwrap();
        assert_eq!(imported[0].literal[0].1, "opaque-value");
        let view = serde_json::to_string(&imported[0].view()).unwrap();
        assert!(view.contains("TOKEN"));
        assert!(!view.contains("opaque-value"));
    }
}
