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

    /// `imported` holds the import's review warnings, `None` for a server added by hand.
    pub(crate) fn save(
        &self,
        def: &ServerDefinition,
        imported: Option<&[String]>,
        workspace: &str,
    ) -> bool {
        let mut text = Self::definition_summary(def, workspace);
        for warning in imported.unwrap_or_default() {
            text.push_str("\n\nWarning: ");
            text.push_str(warning);
        }
        self.confirm(
            if imported.is_some() {
                "Import this MCP server?"
            } else {
                "Save this MCP server?"
            },
            &text,
            if imported.is_some() {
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
            UNSANDBOXED_START_TITLE,
            &unsandboxed_start_text(def, reason),
            UNSANDBOXED_START_ACTION,
        )
    }
}

pub(crate) const UNSANDBOXED_START_TITLE: &str = "Start this MCP server without a sandbox?";
pub(crate) const UNSANDBOXED_START_ACTION: &str = "Start unsandboxed";

/// Longest command an unsandboxed-start dialog shows before cutting it with a marker.
const DIALOG_TARGET_CHARS: usize = 4000;

/// The one unsandboxed-start dialog text, from the server panel and the agent alike, escaped
/// for the native dialog: `reason`, the server, its full command, and the Ask cap.
pub(crate) fn unsandboxed_start_text(def: &ServerDefinition, reason: &str) -> String {
    let target = def.target();
    let mut command: String = target.chars().take(DIALOG_TARGET_CHARS).collect();
    let more = target.chars().count().saturating_sub(DIALOG_TARGET_CHARS);
    if more > 0 {
        command.push_str(&format!("…({more} more characters)"));
    }
    crate::ask::cloud::dialog_text(&format!(
        "{reason}\n\nThis server would run with your account's file and network access. Turing will mark it unsandboxed and cap its tools at Ask, so each tool call will require approval.\n\nServer: {}\nCommand: {command}",
        def.name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::store::{CwdMode, Transport, WorkspaceAccess};

    fn server(name: &str, args: Vec<String>) -> ServerDefinition {
        ServerDefinition {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            transport: Transport::Stdio {
                program: "node".into(),
                args,
                cwd: CwdMode::DataDir,
            },
            secrets: Vec::new(),
            workspace_access: WorkspaceAccess::None,
        }
    }

    #[test]
    fn the_unsandboxed_start_text_names_reason_server_full_command_and_cap() {
        let reason = crate::execution::sandbox::SANDBOX_FAILED;
        let text = unsandboxed_start_text(&server("Demo\u{202e}x", vec!["a".repeat(700)]), reason);
        assert!(text.starts_with(reason));
        assert!(text.contains("Server: Demo\\u{202e}x\n"), "{text}");
        assert!(text.contains(&format!("Command: node {}", "a".repeat(700))));
        assert!(text.contains("unsandboxed") && text.contains("cap its tools at Ask"));
        assert!(!text.contains("more characters"));

        let long = unsandboxed_start_text(&server("Demo", vec!["b".repeat(5000)]), reason);
        let shown = format!("node {}", "b".repeat(5000))
            .chars()
            .take(DIALOG_TARGET_CHARS)
            .collect::<String>();
        assert!(long.ends_with(&format!("Command: {shown}…(1005 more characters)")));
    }
}
