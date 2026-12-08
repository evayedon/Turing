//! MCP tool calls: every one goes through the policy gate and is logged in the timeline.
//! Results reach the model as untrusted data and never touch the workspace.

use super::super::McpCallView;
use super::*;
use crate::mcp::{
    tools::{canonical_json, ToolRule},
    McpError, DIALOG_ARGUMENT_CHARS, MAX_ARGUMENT_BYTES, TIMELINE_ARGUMENT_CHARS,
};
use serde_json::Map;

/// Result text kept in a timeline entry.
const SUMMARY_CHARS: usize = 2000;

impl Task<'_> {
    pub(super) async fn call_mcp(
        &mut self,
        phase: Phase,
        call: &ToolCall,
        view: McpToolView,
    ) -> Result<Value, ToolRefusal> {
        let Some(arguments) = (call.arguments.len() <= MAX_ARGUMENT_BYTES)
            .then(|| serde_json::from_str::<Map<String, Value>>(&call.arguments).ok())
            .flatten()
        else {
            let refused = ToolRefusal::InvalidArguments;
            let failed = McpCallView::Failed {
                code: refused.reason_code(),
            };
            self.log_mcp(&view, view.rule, &call.arguments, 0, failed)?;
            return Err(refused);
        };
        let canonical = canonical_json(&Value::Object(arguments.clone()));
        let interrupted = |task: &Self, view: &McpToolView| {
            let _ = task.log_mcp(view, view.rule, &canonical, 0, McpCallView::Interrupted);
            ToolRefusal::Interrupted
        };
        let mcp = self.ctx.mcp;
        // An Off tool is denied without starting its server; a change never loosens Off.
        if view.rule != ToolRule::Off {
            // Starting the server honours cancellation and the task's time limit.
            match ask::interruptible(mcp.changed(view.server_id), &|| self.check()).await {
                Err(_) => return Err(interrupted(self, &view)),
                Ok(Err(error)) => {
                    let refused = refusal(error);
                    if refused == ToolRefusal::Interrupted {
                        return Err(interrupted(self, &view));
                    }
                    let failed = McpCallView::Failed {
                        code: refused.reason_code(),
                    };
                    self.log_mcp(&view, view.rule, &canonical, 0, failed)?;
                    return Err(refused);
                }
                Ok(Ok(Some(current))) => self.apply_mcp_changes(view.server_id, &current)?,
                Ok(Ok(None)) => {}
            }
        }
        let view = self.mcp.lookup(&view.function).cloned().unwrap_or(view);
        if self.mcp_gone.contains(&view.function) {
            let code = ToolRefusal::McpUnavailable.reason_code();
            let failed = McpCallView::Failed { code };
            self.log_mcp(&view, view.rule, &canonical, 0, failed)?;
            return Err(ToolRefusal::McpUnavailable);
        }
        // B1 from the live session, not the snapshot: an unsandboxed local server asks.
        let mut rule = view.rule;
        if rule == ToolRule::Allow {
            match ask::interruptible(mcp.local_unsandboxed(view.server_id), &|| self.check()).await
            {
                Err(_) => return Err(interrupted(self, &view)),
                Ok(true) => rule = ToolRule::Ask,
                Ok(false) => {}
            }
        }
        let action = Action::McpCall {
            server: &view.server,
            tool: &view.tool,
            identity: &view.identity,
            arguments: &canonical,
            rule,
        };
        if let Err(refused) = self.authorize(phase, &action, || dialog_summary(&view, &arguments)) {
            let outcome = match refused {
                ToolRefusal::Interrupted => McpCallView::Interrupted,
                ToolRefusal::Policy(_) => McpCallView::Denied,
                ToolRefusal::ApprovalDeclined => McpCallView::Declined,
                _ => McpCallView::Failed {
                    code: refused.reason_code(),
                },
            };
            self.log_mcp(&view, rule, &canonical, 0, outcome)?;
            return Err(refused);
        }
        let (host, workspace, owner, id) = (
            self.ctx.host,
            self.ctx.workspace,
            self.ctx.owner,
            self.ctx.workspace_id,
        );
        let deadline = self.started + Duration::from_secs(self.limits.wall_clock_secs);
        let stop = move || {
            host.cancelled()
                || Instant::now() >= deadline
                || workspace
                    .registry()
                    .map_or(true, |registry| registry.language_root(owner, id).is_err())
        };
        let timeout = Duration::from_secs(self.limits.mcp_call_secs);
        // The host re-checks the tool's identity right before sending: an approval (or Allow)
        // never covers a version that appeared after the decision.
        let called = ask::interruptible(
            mcp.call(
                view.server_id,
                &view.tool,
                &view.identity,
                arguments,
                timeout,
                &stop,
            ),
            &|| self.check(),
        )
        .await;
        let sent = canonical.len();
        let outcome = match called {
            // Cancelled, out of time or the workspace closed: the loop ends the task.
            Err(_) | Ok(Err(McpError::Cancelled)) => {
                self.log_mcp(&view, rule, &canonical, sent, McpCallView::Interrupted)?;
                return Err(ToolRefusal::Interrupted);
            }
            Ok(Err(error)) => {
                let refused = refusal(error);
                let code = refused.reason_code();
                let failed = McpCallView::Failed { code };
                self.log_mcp(&view, rule, &canonical, sent_before(error, sent), failed)?;
                return Err(refused);
            }
            Ok(Ok(outcome)) => outcome,
        };
        // Bounded as raw text before JSON escaping, so a large result is cut, never refused.
        let (text, truncated) = if outcome.truncated {
            (outcome.text, true)
        } else {
            crate::mcp::client::bound(outcome.text)
        };
        let ok = McpCallView::Ok {
            result_bytes: outcome.result_bytes,
            truncated,
            is_error: outcome.is_error,
            summary: text.chars().take(SUMMARY_CHARS).collect(),
        };
        self.log_mcp(&view, rule, &canonical, sent, ok)?;
        Ok(json!({"untrustedMcpResult": text, "isError": outcome.is_error}))
    }

    /// Applies a server's current tool list: a changed tool asks for the rest of the task, a
    /// removed one is unavailable. Each is reported once.
    fn apply_mcp_changes(
        &mut self,
        server: Uuid,
        current: &[(String, String)],
    ) -> Result<(), ToolRefusal> {
        let mut changed = Vec::new();
        for view in self
            .mcp
            .tools
            .iter_mut()
            .filter(|view| view.server_id == server)
        {
            if self.mcp_gone.contains(&view.function) {
                continue;
            }
            match current.iter().find(|(tool, _)| *tool == view.tool) {
                Some((_, identity)) if *identity == view.identity => continue,
                Some((_, identity)) => {
                    view.identity.clone_from(identity);
                    if view.rule == ToolRule::Allow {
                        view.rule = ToolRule::Ask;
                    }
                }
                None => {
                    self.mcp_gone.insert(view.function.clone());
                }
            }
            changed.push((view.server.clone(), view.tool.clone(), view.rule));
        }
        for (server, tool, rule) in changed {
            self.emit(AgentEvent::McpToolChanged { server, tool, rule })
                .map_err(|_| ToolRefusal::WorkspaceError)?;
        }
        Ok(())
    }

    fn log_mcp(
        &self,
        view: &McpToolView,
        rule: ToolRule,
        arguments: &str,
        sent_bytes: usize,
        outcome: McpCallView,
    ) -> Result<(), ToolRefusal> {
        self.emit(AgentEvent::McpCall {
            server: view.server.clone(),
            tool: view.tool.clone(),
            rule,
            arguments: clip(arguments, TIMELINE_ARGUMENT_CHARS, "…"),
            sent_bytes,
            outcome,
        })
        .map_err(|_| ToolRefusal::WorkspaceError)
    }
}

/// The one mapping from MCP errors to what the model is told.
fn refusal(error: McpError) -> ToolRefusal {
    use McpError::*;
    match error {
        CallTimeout => ToolRefusal::McpTimeout,
        ToolChanged => ToolRefusal::McpToolChanged,
        ServerFailed | StartFailed | InitTimeout | UnsandboxedDeclined | SecretMissing
        | CredentialStore | NotFound => ToolRefusal::McpUnavailable,
        Cancelled => ToolRefusal::Interrupted,
        _ => ToolRefusal::McpError,
    }
}

/// What reached the server before `error`: nothing when it could not be started or the tool
/// changed, otherwise the arguments.
fn sent_before(error: McpError, sent: usize) -> usize {
    use McpError::*;
    match error {
        CallTimeout | ServerFailed | ProtocolError | Cancelled => sent,
        _ => 0,
    }
}

fn clip(text: &str, chars: usize, marker: &str) -> String {
    let mut rest = text.chars();
    let mut shown: String = rest.by_ref().take(chars).collect();
    if rest.next().is_some() {
        shown.push_str(marker);
    }
    shown
}

/// The approval dialog's text: server, tool and the pretty arguments, bounded.
fn dialog_summary(view: &McpToolView, arguments: &Map<String, Value>) -> String {
    let pretty = serde_json::to_string_pretty(arguments).unwrap_or_default();
    format!(
        "Server: {}\nTool: {}\nArguments:\n{}",
        view.server,
        view.tool,
        clip(
            &pretty,
            DIALOG_ARGUMENT_CHARS,
            "\n…the approval covers the full arguments"
        )
    )
}
