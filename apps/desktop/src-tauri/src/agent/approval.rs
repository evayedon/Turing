use super::{policy::AskReason, task::Approver, CloudScope, Limits, PlanView, SandboxView};
use crate::ask::cloud::dialog_text;
use tauri::WebviewWindow;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

pub(super) struct NativeApprover {
    pub(super) window: WebviewWindow,
    pub(super) working_directory: Option<String>,
}

impl NativeApprover {
    fn dialog(&self, title: &str, text: String, allow: &str, deny: &str) -> bool {
        self.window
            .dialog()
            .message(text)
            .title(title)
            .parent(&self.window)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                allow.into(),
                deny.into(),
            ))
            .blocking_show()
    }
}

impl NativeApprover {
    /// Destructive and not undoable, so Rust asks natively whatever the webview sent.
    pub(super) fn delete_damaged_checkpoint(&self, task_id: uuid::Uuid, unrevocable: bool) -> bool {
        self.dialog(
            "Delete damaged checkpoint?",
            delete_damaged_text(task_id, unrevocable),
            "Delete checkpoint",
            "Cancel",
        )
    }
}

/// The Git panel's confirmation before a hook-running operation in a flagged workspace.
pub(crate) fn confirm_git_warning(window: &WebviewWindow, paths: &[String]) -> bool {
    NativeApprover {
        window: window.clone(),
        working_directory: None,
    }
    .dialog(
        "Run Git in a repository an agent test changed?",
        git_warning_text(paths),
        "I reviewed these files",
        "Cancel",
    )
}

fn git_warning_text(paths: &[String]) -> String {
    let listed = paths
        .iter()
        .take(20)
        .map(|path| field(path))
        .collect::<Vec<_>>()
        .join("\n");
    let more = paths.len().saturating_sub(20);
    format!(
        "An agent test created Git or hook files that the sandbox could not stop. Git commits and branch switches can run programs these files name.\n\nReview them before continuing:\n{listed}{}",
        if more > 0 { format!("\n…and {more} more") } else { String::new() }
    )
}

fn delete_damaged_text(task_id: uuid::Uuid, unrevocable: bool) -> String {
    format!(
        "This interrupted agent task's checkpoint is damaged, so its changes can't be rolled back. Deleting it removes only the checkpoint: workspace files stay as they are. This can't be undone.{}\n\nTask: {task_id}",
        if unrevocable {
            " Its sandbox identity is removed too. Some folder permissions for the removed sandbox identity may remain; they grant no access."
        } else {
            ""
        }
    )
}

impl Approver for NativeApprover {
    fn cloud_scope(&self, scope: &CloudScope) -> bool {
        self.dialog(
            "Let this agent task use OpenRouter?",
            cloud_text(scope),
            "Allow for this task",
            "Cancel",
        )
    }

    fn plan(
        &self,
        plan: &PlanView,
        verification: Option<&[String]>,
        sandbox: &SandboxView,
        network: bool,
        limits: &Limits,
        cloud: Option<&CloudScope>,
    ) -> bool {
        self.dialog(
            "Approve this agent plan?",
            plan_text(plan, verification, sandbox, network, limits, cloud),
            "Approve",
            "Decline",
        )
    }

    fn action(&self, reason: AskReason, summary: &str) -> bool {
        let mut text = action_text(reason, summary);
        if matches!(reason, AskReason::Command(_) | AskReason::UnsandboxedTests) {
            if let Some(directory) = &self.working_directory {
                text.push_str("\n\nWorking directory: ");
                text.push_str(&field(directory));
            }
        }
        self.dialog("Allow this agent action?", text, "Allow once", "Deny")
    }

    fn overwrite_after_agent(&self, path: &str) -> bool {
        self.dialog("Overwrite your later change?", format!(
            "This file changed after the agent last wrote it. Restore its original contents?\n\n{}", field(path)
        ), "Restore original", "Keep my change")
    }
}

fn field(value: &str) -> String {
    let mut escaped = String::new();
    // Bound before escaping too, so a long model field cannot allocate excessive dialog text.
    for ch in value.chars().take(601) {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    let escaped = dialog_text(&escaped);
    let mut chars = escaped.chars();
    let mut visible: String = chars.by_ref().take(599).collect();
    if chars.next().is_some() {
        visible.push('…');
    }
    visible
}

fn cloud_text(scope: &CloudScope) -> String {
    format!(
        "Provider: {}\nModel: {}\nMaximum model calls: {}\nMaximum tokens: {}\n\nThis task may send non-secret workspace code to the provider.",
        field(scope.provider), field(scope.model), scope.max_calls, scope.max_tokens,
    )
}

/// Model-written plan text shown in the dialog, after the facts Approve binds.
const PLAN_PREVIEW_CHARS: usize = 2000;

fn plan_text(
    plan: &PlanView,
    verification: Option<&[String]>,
    sandbox: &SandboxView,
    network: bool,
    limits: &Limits,
    cloud: Option<&CloudScope>,
) -> String {
    let verification = verification.map_or_else(
        || "No verification command".to_owned(),
        |argv| {
            argv.iter()
                .enumerate()
                .map(|(index, arg)| format!("[{index}] {}", field(&format!("{arg:?}"))))
                .collect::<Vec<_>>()
                .join("\n")
        },
    );
    // Native dialogs do not scroll reliably, so what Approve binds comes before the plan.
    let mut text = format!(
        "Verification argv\n{verification}\n\nRunning tests runs code the agent wrote.\n{}\nNetwork: {}\nModel calls: {}\nTokens: {}\nTool calls: {}\nTask time (seconds): {}\nCommand time (seconds): {}",
        field(&sandbox.label), if network { "on" } else { "off" }, limits.model_calls,
        limits.total_tokens, limits.tool_calls, limits.wall_clock_secs, limits.command_secs,
    );
    if let Some(scope) = cloud {
        text.push_str("\n\n");
        text.push_str(&cloud_text(scope));
    }
    let lines = |items: &[String]| {
        items
            .iter()
            .map(|item| field(item))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let full = format!(
        "{}\n\nSteps\n{}\n\nExpected files\n{}",
        field(&plan.summary),
        lines(&plan.steps),
        lines(&plan.files),
    );
    let mut chars = full.chars();
    let shown: String = chars.by_ref().take(PLAN_PREVIEW_CHARS).collect();
    text.push_str("\n\nPlan\n");
    text.push_str(&shown);
    if chars.next().is_some() {
        text.push_str("\n…full plan in the Agent panel");
    }
    text
}

fn action_text(reason: AskReason, summary: &str) -> String {
    let explanation = match reason {
        AskReason::BuildConfigEdit => "Change a file that controls builds or tests?",
        AskReason::Rename => "Rename this workspace path?",
        AskReason::Delete => "Delete this workspace path?",
        AskReason::UnsandboxedTests => "Run these tests without OS isolation? Running tests runs code the agent wrote.",
        AskReason::Command(_) => "Run this command in the open workspace? Changes made by this command are not covered by rollback.",
    };
    // A build-config change carries its diff, one escaped line per line.
    let summary = if reason == AskReason::BuildConfigEdit {
        summary.lines().map(field).collect::<Vec<_>>().join("\n")
    } else {
        field(summary)
    };
    format!("{explanation}\n\n{summary}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_text_escapes_and_clips() {
        let text = action_text(
            AskReason::UnsandboxedTests,
            &format!("%\u{202e}\n{}", "a".repeat(10_000)),
        );
        let argument = text.lines().last().unwrap();
        assert_eq!(argument.chars().count(), 600);
        assert!(argument.starts_with(r"\u{25}\u{202e}\n"));
        assert!(!text.contains('\u{202e}'));
    }

    #[test]
    fn build_config_approval_shows_each_diff_line_escaped() {
        let text = action_text(
            AskReason::BuildConfigEdit,
            "\"package.json\"\n@@ -1,1 +1,1 @@\n-a\n+b\u{202e}\r",
        );
        assert!(text.ends_with("\n\n\"package.json\"\n@@ -1,1 +1,1 @@\n-a\n+b\\u{202e}\\r"));
    }

    #[test]
    fn plan_text_discloses_agent_code_and_sandbox_state() {
        let sandbox = SandboxView {
            sandboxed: false,
            label: "Tests run unsandboxed — each run will ask for approval (reason).".into(),
        };
        let plan = PlanView {
            summary: "Add tests".into(),
            steps: vec![],
            files: vec![],
        };
        let text = plan_text(
            &plan,
            Some(&["cargo".into(), "test".into()]),
            &sandbox,
            false,
            &Limits::MAX,
            None,
        );
        for expected in [
            "Running tests runs code the agent wrote.",
            "Tests run unsandboxed — each run will ask for approval (reason).",
            "Network: off",
            "[0] \"cargo\"",
            "30",
            "400000",
            "60",
            "1200",
            "300",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
    }

    #[test]
    fn plan_text_puts_the_approved_facts_first_and_caps_the_plan() {
        let plan = PlanView {
            summary: "s".repeat(4000),
            steps: vec!["step ".repeat(200); 30],
            files: vec!["f".repeat(600); 100],
        };
        let scope = CloudScope {
            model: "qwen/qwen3-coder",
            provider: "OpenRouter",
            max_calls: 30,
            max_tokens: 400_000,
        };
        let text = plan_text(
            &plan,
            Some(&["cargo".into(), "test".into()]),
            &SandboxView {
                sandboxed: true,
                label: "Tests run sandboxed (macOS sandbox-exec).".into(),
            },
            true,
            &Limits::MAX,
            Some(&scope),
        );
        assert!(text.starts_with("Verification argv\n[0] \"cargo\"\n[1] \"test\""));
        let order = [
            "Verification argv",
            "Tests run sandboxed (macOS sandbox-exec).",
            "Network: on",
            "Model calls: 30",
            "OpenRouter",
            "Plan\n",
        ]
        .map(|part| text.find(part).unwrap_or_else(|| panic!("{part}")));
        assert!(order.is_sorted(), "{order:?}");
        let shown = &text[order[5]..];
        assert!(shown.chars().count() < 2200, "{}", shown.len());
        assert!(shown.ends_with("…full plan in the Agent panel"));
    }

    #[test]
    fn git_warning_text_names_each_flagged_path_escaped() {
        let text = git_warning_text(&[".git/hooks".into(), "a\nb".into()]);
        assert!(text.contains("\n.git/hooks\n"));
        assert!(text.contains(r"a\nb"));
        assert!(text.contains("could not stop"));
    }

    #[test]
    fn delete_damaged_text_says_it_cannot_be_rolled_back() {
        assert!(!delete_damaged_text(uuid::Uuid::nil(), false).contains("may remain"));
        assert!(delete_damaged_text(uuid::Uuid::nil(), true).contains(
            "Some folder permissions for the removed sandbox identity may remain; they grant no access."
        ));
        let text = delete_damaged_text(uuid::Uuid::nil(), false);
        for expected in [
            "can't be rolled back",
            "workspace files stay as they are",
            "can't be undone",
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
    }

    #[test]
    fn cloud_text_states_model_provider_and_caps() {
        let text = cloud_text(&CloudScope {
            model: "qwen/qwen3-coder",
            provider: "OpenRouter",
            max_calls: 30,
            max_tokens: 400_000,
        });
        for expected in ["OpenRouter", "qwen/qwen3-coder", "30", "400000"] {
            assert!(text.contains(expected));
        }
    }
}
