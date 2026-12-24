use super::{
    mcp::{McpServerScope, McpToolView},
    policy::AskReason,
    task::Approver,
    CloudScope, Limits, PlanView, SandboxView,
};
use crate::{
    ask::cloud::dialog_text,
    mcp::{approval::McpApprover, store::ServerDefinition, tools::ToolRule},
    memory::{
        model::{Brief, Lesson, LessonStatus},
        MemorySection,
    },
};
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

impl McpApprover for NativeApprover {
    fn unsandboxed_start(&self, def: &ServerDefinition, reason: &str) -> bool {
        use crate::mcp::approval::{
            unsandboxed_start_text, UNSANDBOXED_START_ACTION, UNSANDBOXED_START_TITLE,
        };
        self.dialog(
            UNSANDBOXED_START_TITLE,
            unsandboxed_start_text(def, reason),
            UNSANDBOXED_START_ACTION,
            "Cancel",
        )
    }
}

impl Approver for NativeApprover {
    fn task_scope(
        &self,
        cloud: Option<&CloudScope>,
        mcp: &[McpServerScope],
        memory: Option<&MemorySection>,
    ) -> bool {
        let title = match (cloud.is_some(), mcp.is_empty()) {
            (true, true) => "Let this agent task use OpenRouter?",
            (true, false) => "Let this agent task use OpenRouter and MCP servers?",
            _ => "Let this agent task use MCP servers?",
        };
        self.dialog(
            title,
            scope_text(cloud, mcp, memory),
            "Allow for this task",
            "Cancel",
        )
    }

    fn plan(
        &self,
        plan: &PlanView,
        verification: &[Vec<String>],
        sandbox: &SandboxView,
        network: bool,
        limits: &Limits,
        cloud: Option<&CloudScope>,
        mcp: &[McpToolView],
    ) -> bool {
        self.dialog(
            "Approve this agent plan?",
            plan_text(plan, verification, sandbox, network, limits, cloud, mcp),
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
        "Provider: {}\nModel: {}\nMaximum model calls: {}\nMaximum tokens: {}\n\nThis task may send non-secret workspace code to the provider. {}",
        field(scope.provider), field(scope.model), scope.max_calls, scope.max_tokens, field(scope.notice),
    )
}

/// What one consent covers: every run of the measurement.
pub(crate) struct MeasureConsent<'a> {
    pub tasks: usize,
    pub runs: usize,
    pub model: &'a str,
    /// `Some` for a cloud model; `memory` is then what may be sent.
    pub cloud: Option<&'a CloudScope>,
    pub memory: Option<(&'a Brief, &'a [Lesson])>,
    /// Distinct recorded verification commands of every task.
    pub commands: &'a [Vec<String>],
    pub unsandboxed: bool,
}

pub(crate) const MEASURE_TITLE: &str = "Measure memory on past tasks?";
pub(crate) const MEASURE_ACTION: &str = "Start measurement";

pub(crate) fn measure_text(c: &MeasureConsent) -> String {
    let max_tokens = c.runs as u64 * Limits::MAX.total_tokens;
    let mut text = format!(
        "This replays {} past Agent tasks in disposable copies of this folder: {} runs in all, with and without memory. They run unattended; this is the only question.\n\nModel: {}\nTokens: at most {} per run, {} in all",
        c.tasks, c.runs, field(c.model), Limits::MAX.total_tokens, max_tokens,
    );
    if let Some(scope) = c.cloud {
        // The limits are per run, so the block shows what all the runs together may use.
        let all = CloudScope {
            max_calls: scope.max_calls.saturating_mul(c.runs as u32),
            max_tokens: scope.max_tokens.saturating_mul(c.runs as u64),
            ..scope.clone()
        };
        text.push_str(&format!(
            "\n\nLimits below are totals for all {} runs.\n",
            c.runs
        ));
        text.push_str(&cloud_text(&all));
        if let Some((brief, lessons)) = c.memory {
            let lessons: Vec<_> = lessons
                .iter()
                .filter(|l| l.status == LessonStatus::Active)
                .collect();
            // Listed in full, as for an Agent task; the lessons held out per task are a subset.
            let mut listed = String::new();
            for (section, body) in &brief.sections {
                listed.push_str(&format!("\n## {section:?}\n{body}"));
            }
            for l in &lessons {
                listed.push_str(&format!("\n- {}", l.text));
            }
            text.push_str(&format!(
                "\n\nProject memory that may be sent (brief and {} lessons): {}",
                lessons.len(),
                dialog_text(&listed)
            ));
        }
    }
    let commands = c
        .commands
        .iter()
        .map(|argv| field(&format!("{argv:?}")))
        .collect::<Vec<_>>()
        .join("\n");
    text.push_str(&format!(
        "\n\nRecorded verification commands\n{}\n\nReplays refuse every command the agent asks to run. Only the recorded verification commands run.",
        if commands.is_empty() { "None".to_owned() } else { commands },
    ));
    text.push_str(if c.unsandboxed {
        "\n\nNo sandbox is available for these commands. If you accept, they run unsandboxed and execute code the model wrote in the copy, such as edited tests or build scripts."
    } else {
        "\n\nThese commands run in the sandbox."
    });
    text.push_str("\n\nNetwork blocking is environment-level only.");
    text
}

/// Most servers or tools one dialog lists; the Agent panel shows the rest.
const MCP_LINES: usize = 40;

fn rule_text(rule: ToolRule) -> &'static str {
    match rule {
        ToolRule::Off => "off",
        ToolRule::Ask => "ask each time",
        ToolRule::Allow => "allowed",
    }
}

fn more(total: usize) -> String {
    if total > MCP_LINES {
        format!("\n…and {} more in the Agent panel", total - MCP_LINES)
    } else {
        String::new()
    }
}

fn scope_text(
    cloud: Option<&CloudScope>,
    mcp: &[McpServerScope],
    memory: Option<&MemorySection>,
) -> String {
    let mut parts = Vec::new();
    if let Some(scope) = cloud {
        let mut text = cloud_text(scope);
        if let Some(memory) = memory {
            // Listed in full, as cloud Ask does: the developer approves exactly what is sent.
            text.push_str(&format!(
                "\n\nProject memory (brief and {} lessons): {}",
                memory.lesson_ids.len(),
                dialog_text(&memory.text)
            ));
        }
        parts.push(text);
    }
    if !mcp.is_empty() {
        // Every server is named: consent comes before anything else can list them. There are
        // at most `mcp::MAX_SERVERS`.
        let servers = mcp
            .iter()
            .map(|server| {
                let kind = if server.remote { "remote" } else { "local" };
                format!(
                    "{} ({kind}): {}",
                    field(&server.name),
                    field(&server.target)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!(
            "MCP servers this task may call\n{servers}\n\nEvery MCP server has network access. Arguments the agent sends, which may include workspace code, go to that server."
        ));
    }
    parts.join("\n\n")
}

/// Model-written plan text shown in the dialog, after the facts Approve binds.
const PLAN_PREVIEW_CHARS: usize = 2000;

fn plan_text(
    plan: &PlanView,
    verification: &[Vec<String>],
    sandbox: &SandboxView,
    network: bool,
    limits: &Limits,
    cloud: Option<&CloudScope>,
    mcp: &[McpToolView],
) -> String {
    let verification = if verification.is_empty() {
        "No verification command".to_owned()
    } else {
        verification
            .iter()
            .enumerate()
            .map(|(number, argv)| {
                let args = argv
                    .iter()
                    .enumerate()
                    .map(|(index, arg)| format!("[{index}] {}", dialog_text(&format!("{arg:?}"))))
                    .collect::<Vec<_>>()
                    .join("\n");
                if verification.len() == 1 {
                    args
                } else {
                    format!("Check {} of {}\n{args}", number + 1, verification.len())
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    // Native dialogs do not scroll reliably, so what Approve binds comes before the plan.
    let mut text = format!(
        "Verification argv\n{verification}\n\nRunning tests runs code the agent wrote.\n{}\nNetwork: {}\nModel calls: {}\nTokens: {}\nTool calls: {}\nTask time (seconds): {}\nCommand time (seconds): {}",
        dialog_text(&sandbox.label), if network { "on" } else { "off" }, limits.model_calls,
        limits.total_tokens, limits.tool_calls, limits.wall_clock_secs, limits.command_secs,
    );
    if let Some(scope) = cloud {
        text.push_str("\n\n");
        text.push_str(&cloud_text(scope));
    }
    if !mcp.is_empty() {
        let tools = mcp
            .iter()
            .take(MCP_LINES)
            .map(|view| {
                format!(
                    "{} · {}: {}",
                    field(&view.server),
                    field(&view.tool),
                    rule_text(view.rule)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        text.push_str(&format!(
            "\n\nMCP tools (rules apply to every call)\n{tools}{}",
            more(mcp.len())
        ));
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
        AskReason::McpCall => "Call this MCP tool? The server receives these exact arguments.",
    };
    // A build-config diff and MCP arguments are shown one escaped line per line.
    let summary = if matches!(reason, AskReason::BuildConfigEdit | AskReason::McpCall) {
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

    fn consent<'a>(cloud: Option<&'a CloudScope>, unsandboxed: bool) -> MeasureConsent<'a> {
        MeasureConsent {
            tasks: 4,
            runs: 24,
            model: "qwen",
            cloud,
            memory: None,
            commands: &[],
            unsandboxed,
        }
    }

    #[test]
    fn measure_text_names_runs_model_commands_and_network_limit() {
        let commands = [vec!["cargo".to_owned(), "test".to_owned()]];
        let text = measure_text(&MeasureConsent {
            commands: &commands,
            ..consent(None, false)
        });
        for expected in [
            "24 runs",
            "Model: qwen",
            "at most 400000 per run, 9600000 in all",
            "[\"cargo\", \"test\"]",
            "Replays refuse every command the agent asks to run. Only the recorded verification commands run.",
            "Network blocking is environment-level only.",
            "run in the sandbox",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("unsandboxed"));
    }

    #[test]
    fn measure_text_says_unsandboxed_when_no_sandbox() {
        let text = measure_text(&consent(None, true));
        assert!(text.contains("run unsandboxed and execute code the model wrote in the copy"));
    }

    #[test]
    fn measure_text_lists_the_cloud_provider_and_every_memory_line() {
        let scope = CloudScope {
            model: "m",
            provider: "OpenRouter",
            notice: "n",
            max_calls: 30,
            max_tokens: 400_000,
        };
        let mut brief = Brief::default();
        brief
            .sections
            .insert(crate::memory::model::BriefSection::Purpose, "An IDE".into());
        let lesson = |text: &str, status| crate::memory::model::Lesson {
            id: uuid::Uuid::new_v4(),
            kind: crate::memory::model::LessonKind::Rule,
            command: None,
            text: text.into(),
            scope: Default::default(),
            evidence: vec![],
            weight: 0,
            status,
            source: crate::memory::model::LessonSource::Hand,
            created: 1,
            updated: 1,
        };
        let lessons = [
            lesson("Use pnpm", LessonStatus::Active),
            lesson("Never served", LessonStatus::Archived),
        ];
        let text = measure_text(&MeasureConsent {
            memory: Some((&brief, &lessons)),
            ..consent(Some(&scope), false)
        });
        for expected in [
            "Provider: OpenRouter",
            "An IDE",
            "- Use pnpm",
            "1 lessons",
            "Limits below are totals for all 24 runs.",
            "Maximum model calls: 720",
            "Maximum tokens: 9600000",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("Maximum tokens: 400000"));
        assert!(!text.contains("Never served"));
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
            &[vec!["cargo".into(), "test".into()]],
            &sandbox,
            false,
            &Limits::MAX,
            None,
            &[],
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
            notice: "n",
            max_calls: 30,
            max_tokens: 400_000,
        };
        let text = plan_text(
            &plan,
            &[vec!["cargo".into(), "test".into()]],
            &SandboxView {
                sandboxed: true,
                label: "Tests run sandboxed (macOS sandbox-exec).".into(),
            },
            true,
            &Limits::MAX,
            Some(&scope),
            &[],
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
    fn scope_and_plan_text_name_every_mcp_server_and_tool_rule() {
        let local = McpServerScope {
            name: "Issues".into(),
            remote: false,
            target: "node server.js".into(),
        };
        let remote = McpServerScope {
            name: "Docs\u{202e}".into(),
            remote: true,
            target: "https://mcp.example.com/mcp".into(),
        };
        let text = scope_text(None, &[local, remote], None);
        assert!(text.contains("Issues (local): node server.js"));
        assert!(text.contains("(remote): https://mcp.example.com/mcp"));
        assert!(text.contains("network access"));
        assert!(!text.contains('\u{202e}'));
        let view = |tool: &str, rule| McpToolView {
            function: "m0_x".into(),
            server_id: uuid::Uuid::nil(),
            server: "Issues".into(),
            tool: tool.into(),
            rule,
            remote: false,
            sandboxed: Some(true),
            identity: String::new(),
        };
        let plan = PlanView {
            summary: "s".into(),
            steps: vec![],
            files: vec![],
        };
        let mut tools = vec![
            view("search", ToolRule::Allow),
            view("create", ToolRule::Off),
        ];
        tools.extend((0..50).map(|i| view(&format!("t{i}"), ToolRule::Ask)));
        let sandbox = SandboxView {
            sandboxed: true,
            label: "l".into(),
        };
        let text = plan_text(&plan, &[], &sandbox, false, &Limits::MAX, None, &tools);
        assert!(text.contains(
            "Issues · search: allowed\nIssues · create: off\nIssues · t0: ask each time"
        ));
        assert!(text.contains("…and 12 more in the Agent panel"));
        assert!(text.find("MCP tools").unwrap() < text.find("Plan\n").unwrap());
    }

    #[test]
    fn mcp_call_approval_shows_each_argument_line_escaped() {
        let text = action_text(
            AskReason::McpCall,
            "Server: S\nTool: t\nArguments:\n{\n  \"a\": \"\u{202e}\"\n}",
        );
        assert!(text.ends_with("Server: S\nTool: t\nArguments:\n{\n  \"a\": \"\\u{202e}\"\n}"));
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
    fn the_cloud_consent_lists_the_memory_it_sends() {
        let scope = CloudScope {
            model: "m",
            provider: "p",
            notice: "n",
            max_calls: 1,
            max_tokens: 2,
        };
        let memory = MemorySection {
            binding: None,
            text: "Project memory approved.\n\n- Use 50% <tabs>.".into(),
            brief_version: 1,
            lesson_ids: vec![uuid::Uuid::nil()],
        };
        let text = scope_text(Some(&scope), &[], Some(&memory));
        assert!(text.contains("Project memory (brief and 1 lessons): Project memory approved."));
        assert!(text.contains(r"Use 50\u{25} \u{3c}tabs\u{3e}."));
        assert!(!scope_text(Some(&scope), &[], None).contains("Project memory"));
    }

    #[test]
    fn cloud_text_states_model_provider_and_caps() {
        assert_eq!(
            scope_text(
                Some(&CloudScope {
                    model: "m",
                    provider: "p",
                    notice: "n",
                    max_calls: 1,
                    max_tokens: 2,
                }),
                &[],
                None
            ),
            cloud_text(&CloudScope {
                model: "m",
                provider: "p",
                notice: "n",
                max_calls: 1,
                max_tokens: 2,
            })
        );
        let text = cloud_text(&CloudScope {
            model: "qwen/qwen3-coder",
            provider: "OpenRouter",
            notice: "n",
            max_calls: 30,
            max_tokens: 400_000,
        });
        for expected in ["OpenRouter", "qwen/qwen3-coder", "30", "400000"] {
            assert!(text.contains(expected));
        }
        let m = crate::ask::cloud::model("openai-gpt-6-3-astra").unwrap();
        assert!(cloud_text(&CloudScope {
            model: m.api_model,
            provider: m.provider.name(),
            notice: m.notice(),
            max_calls: 1,
            max_tokens: 2,
        })
        .contains(m.notice()));
    }
}
