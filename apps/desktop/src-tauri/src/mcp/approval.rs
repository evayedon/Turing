//! Native approvals for MCP server management and startup.

use super::store::ServerDefinition;

pub(crate) trait McpApprover: Send + Sync {
    /// Asked once per start of a local server that cannot run sandboxed; `reason` is one of the
    /// `execution::sandbox` constants (for example `SERVER_UNCONFIRMED`), so callers can tell a
    /// server the sandbox could not confirm from a platform without one.
    fn unsandboxed_start(&self, def: &ServerDefinition, reason: &str) -> bool;
}

pub(crate) struct NativeMcpApprover<'a>(pub &'a tauri::WebviewWindow);

impl NativeMcpApprover<'_> {
    pub(crate) fn confirm(&self, title: &str, text: &str, action: &str) -> bool {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
        self.0
            .dialog()
            .message(crate::ask::cloud::dialog_text(text))
            .title(title)
            .parent(self.0)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                action.into(),
                "Cancel".into(),
            ))
            .blocking_show()
    }

    pub(crate) fn save(&self, def: &ServerDefinition, imported: bool, workspace: &str) -> bool {
        self.confirm(
            if imported {
                "Import this MCP server?"
            } else {
                "Save this MCP server?"
            },
            &Self::definition_summary(def, workspace),
            if imported {
                "Import server"
            } else {
                "Save server"
            },
        )
    }

    pub(crate) fn grant(&self, def: &ServerDefinition, workspace: &str) -> bool {
        self.confirm(
            "Grant this MCP server workspace access?",
            &Self::definition_summary(def, workspace),
            "Grant access",
        )
    }

    fn definition_summary(def: &ServerDefinition, workspace: &str) -> String {
        let names = def
            .secrets
            .iter()
            .map(|name| name.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let access = match def.workspace_access {
            super::store::WorkspaceAccess::None => "None",
            super::store::WorkspaceAccess::Read => "Read",
            super::store::WorkspaceAccess::ReadWrite => "Read and write",
        };
        format!(
            "Server: {}\nTarget: {}\nSecret names: {}\nWorkspace: {:?}\nWorkspace access: {}{}",
            def.name,
            def.target(),
            if names.is_empty() { "None" } else { &names },
            workspace,
            access,
            if def.workspace_access == super::store::WorkspaceAccess::None {
                ""
            } else {
                "\n\nThe sandbox hides credential paths. It cannot identify secrets inside ordinary files. Server writes are outside Agent rollback."
            },
        )
    }
}

impl McpApprover for NativeMcpApprover<'_> {
    fn unsandboxed_start(&self, def: &ServerDefinition, reason: &str) -> bool {
        self.confirm(
            "Start this MCP server without a sandbox?",
            &format!("{reason}\n\nThis server would run with your account's file and network access. Each tool call will require approval.\n\nServer: {}\nTarget: {}", def.name, def.target()),
            "Start unsandboxed",
        )
    }
}
