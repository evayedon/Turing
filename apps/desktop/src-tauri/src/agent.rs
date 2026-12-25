//! Rust-owned supervised agent.

pub(crate) mod checkpoint;
pub(crate) mod git_warning;
pub(crate) mod mcp;
pub(crate) mod model;
pub(crate) mod policy;
pub(crate) mod tools;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AgentError {
    WorkspaceDenied,
    Busy,
    InvalidRequest,
    ModelUnavailable,
    ModelCannotCallTools,
    InferenceFailed,
    CloudConsentDeclined,
    CloudKeyRequired,
    CredentialStore,
    ProviderUnauthorized,
    ProviderRateLimited,
    ProviderUnavailable,
    ProviderNoPrivateRoute,
    ProviderRefused,
    PlanDeclined,
    TaskNotFound,
    CheckpointIo,
    RollbackIncomplete,
    Cancelled,
}

impl From<crate::ask::Error> for AgentError {
    fn from(error: crate::ask::Error) -> Self {
        use crate::ask::Error;
        match error {
            Error::InvalidLocalServer => Self::InvalidRequest,
            Error::ModelUnavailable => Self::ModelUnavailable,
            Error::CloudKeyRequired | Error::InvalidCloudKey => Self::CloudKeyRequired,
            Error::CredentialStore => Self::CredentialStore,
            Error::ProviderUnauthorized => Self::ProviderUnauthorized,
            Error::ProviderRateLimited => Self::ProviderRateLimited,
            Error::ProviderUnavailable => Self::ProviderUnavailable,
            Error::ProviderNoPrivateRoute => Self::ProviderNoPrivateRoute,
            Error::ProviderRefused => Self::ProviderRefused,
            _ => Self::InferenceFailed,
        }
    }
}

mod approval;
pub(crate) use approval::{
    confirm_git_warning, measure_text, MeasureConsent, MEASURE_ACTION, MEASURE_TITLE,
};
pub(crate) mod service;
pub(crate) mod task;

use checkpoint::{ChangeKind, RollbackReport};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Clone)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum AgentEvent {
    Planning,
    Plan {
        plan: PlanView,
        verification: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        lesson_checks: Vec<crate::memory::LessonCheck>,
        limits: Limits,
        cloud: Option<CloudScope>,
        mcp_tools: Vec<mcp::McpToolView>,
    },
    Executing {
        network: bool,
        sandbox: SandboxView,
    },
    Verifying,
    Approval {
        reason: &'static str,
        summary: String,
        granted: bool,
    },
    Read {
        relative_path: String,
        start_line: usize,
        end_line: usize,
    },
    Edit(ChangedFile),
    Command {
        argv: Vec<String>,
        tests: bool,
        outcome: crate::execution::argv::ArgvOutcome,
        network: bool,
    },
    ModelCall {
        number: u32,
        sources: Vec<crate::ask::Source>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
    },
    Refused {
        tool: String,
        reason: &'static str,
    },
    /// One MCP tool call, whatever its outcome. `arguments` is bounded for display; `sent_bytes`
    /// is the full size sent to the server (0 when nothing was sent).
    McpCall {
        server: String,
        tool: String,
        rule: crate::mcp::tools::ToolRule,
        arguments: String,
        sent_bytes: usize,
        outcome: McpCallView,
    },
    /// The server changed or removed this tool during the task: it asks (or is unavailable)
    /// for the rest of the task.
    McpToolChanged {
        server: String,
        tool: String,
        /// The tool's rule for the rest of the task: Off stays Off, Allow drops to Ask.
        rule: crate::mcp::tools::ToolRule,
    },
    /// A sandboxed test created Git or hook files the sandbox could not stop. Every later
    /// test run in the task needs the per-run unsandboxed approval.
    GitWarning {
        relative_path: String,
    },
    Error {
        code: AgentError,
    },
    Review(ReviewView),
    Finished {
        outcome: ReviewDecision,
        report: Option<RollbackReport>,
    },
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum McpCallView {
    Ok {
        result_bytes: usize,
        truncated: bool,
        is_error: bool,
        /// The first 2000 characters of the redacted result.
        summary: String,
    },
    Denied,
    Declined,
    Failed {
        code: &'static str,
    },
    /// The task was cancelled, ran out of time or lost its workspace around this call.
    Interrupted,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanView {
    pub summary: String,
    pub steps: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SandboxView {
    pub sandboxed: bool,
    pub label: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CloudScope {
    pub model: &'static str,
    pub provider: &'static str,
    pub notice: &'static str,
    pub max_calls: u32,
    pub max_tokens: u64,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Limits {
    pub model_calls: u32,
    pub total_tokens: u64,
    pub tool_calls: u32,
    pub wall_clock_secs: u64,
    pub command_secs: u64,
    pub mcp_call_secs: u64,
}

impl Limits {
    pub const MAX: Limits = Limits {
        model_calls: 30,
        total_tokens: 400_000,
        tool_calls: 60,
        wall_clock_secs: 1200,
        command_secs: 300,
        mcp_call_secs: crate::mcp::CALL_TIMEOUT.as_secs(),
    };

    pub fn within(self, requested: Option<&tools::LimitsRequest>) -> Limits {
        let Some(requested) = requested else {
            return self;
        };
        Limits {
            model_calls: requested
                .model_calls
                .unwrap_or(self.model_calls)
                .min(self.model_calls),
            total_tokens: requested
                .total_tokens
                .unwrap_or(self.total_tokens)
                .min(self.total_tokens),
            tool_calls: requested
                .tool_calls
                .unwrap_or(self.tool_calls)
                .min(self.tool_calls),
            wall_clock_secs: requested
                .wall_clock_secs
                .unwrap_or(self.wall_clock_secs)
                .min(self.wall_clock_secs),
            command_secs: self.command_secs,
            mcp_call_secs: self.mcp_call_secs,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangedFile {
    pub relative_path: String,
    pub change: ChangeKind,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewView {
    #[serde(skip)]
    pub incomplete_diff: bool,
    pub reason: ReviewReason,
    pub files: Vec<ChangedFile>,
    pub untracked_changes: Vec<String>,
    /// Git or hook files a sandboxed test created; review them before running git.
    pub git_warnings: Vec<String>,
    pub verification: Verification,
    pub sandboxed: Option<bool>,
    pub summary: Option<String>,
    /// The project memory the task used, if any.
    pub memory: Option<crate::memory::MemoryUse>,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ReviewReason {
    Finished,
    Cancelled,
    Limit { limit: &'static str },
    GaveUp,
    Failed { code: AgentError },
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Verification {
    Passed,
    Failed {
        exit_code: Option<i32>,
        timed_out: bool,
    },
    NotRun,
    NoCommand,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ReviewDecision {
    Keep,
    RollBack,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PlanAdjustments {
    pub verification: Option<Vec<String>>,
    #[serde(default)]
    pub additional_verification: Vec<Vec<String>>,
    pub allow_network: bool,
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::{contract_fixtures::*, execution::argv::ArgvOutcome};
    use checkpoint::{FileOutcome, Recovery, RecoverySummary, RestoreOutcome};
    use policy::Denial;
    use service::RecoveryReply;
    use tools::ToolRefusal;
    use uuid::Uuid;

    #[test]
    fn error_codes_match_contract() {
        use AgentError::*;
        assert_error_codes(
            "agent",
            &[
                WorkspaceDenied,
                Busy,
                InvalidRequest,
                ModelUnavailable,
                ModelCannotCallTools,
                InferenceFailed,
                CloudConsentDeclined,
                CloudKeyRequired,
                CredentialStore,
                ProviderUnauthorized,
                ProviderRateLimited,
                ProviderUnavailable,
                ProviderNoPrivateRoute,
                ProviderRefused,
                PlanDeclined,
                TaskNotFound,
                CheckpointIo,
                RollbackIncomplete,
                Cancelled,
            ],
        );
    }

    #[test]
    fn events_match_contract() {
        let path = "src/a.rs";
        let argv = vec!["cargo".into(), "test".into()];
        let mut events = vec![
            AgentEvent::Planning,
            AgentEvent::Plan {
                plan: PlanView {
                    summary: "Update a file".into(),
                    steps: vec!["Edit and test".into()],
                    files: vec![path.into()],
                },
                verification: Some(argv.clone()),
                lesson_checks: vec![crate::memory::LessonCheck {
                    lesson_id: uuid::Uuid::from_u128(1),
                    text: "Run the parser suite".into(),
                    command: vec!["cargo".into(), "test".into(), "parser".into()],
                }],
                limits: Limits::MAX,
                cloud: None,
                mcp_tools: vec![mcp::McpToolView {
                    function: "m0_search_issues".into(),
                    server_id: Uuid::nil(),
                    server: "Issues".into(),
                    tool: "search_issues".into(),
                    rule: crate::mcp::tools::ToolRule::Allow,
                    remote: false,
                    sandboxed: Some(true),
                    identity: "not serialized".into(),
                }],
            },
            AgentEvent::Executing {
                network: false,
                sandbox: SandboxView {
                    sandboxed: true,
                    label: "test fixture".into(),
                },
            },
            AgentEvent::Verifying,
            AgentEvent::Approval {
                reason: "unsandboxedTests",
                summary: "cargo test".into(),
                granted: false,
            },
            AgentEvent::Read {
                relative_path: path.into(),
                start_line: 1,
                end_line: 2,
            },
            AgentEvent::Edit(ChangedFile {
                relative_path: path.into(),
                change: ChangeKind::Modified,
                before: Some("old".into()),
                after: Some("new".into()),
            }),
            AgentEvent::Command {
                argv,
                tests: true,
                network: false,
                outcome: ArgvOutcome {
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    truncated: false,
                    stdout: "passed".into(),
                    stderr: String::new(),
                    sandboxed: true,
                },
            },
            AgentEvent::ModelCall {
                number: 2,
                sources: vec![crate::ask::Source {
                    relative_path: path.into(),
                    version: "v1".into(),
                    start_line: 1,
                    end_line: 2,
                }],
                input_tokens: Some(100),
                output_tokens: None,
            },
        ];
        events.extend(
            [
                ToolRefusal::InvalidArguments,
                Denial::SecretFile.into(),
                Denial::GitDirectory.into(),
                Denial::DirtyInEditor.into(),
                Denial::NotInPhase.into(),
                Denial::DeniedGit.into(),
                Denial::ShellInterpreter.into(),
                Denial::UnknownGitSubcommand.into(),
                Denial::EmptyArgv.into(),
                Denial::TestsNotApproved.into(),
                Denial::ShortName.into(),
                Denial::VerificationNotOrdinary.into(),
                ToolRefusal::OutsideWorkspace,
                ToolRefusal::NotFound,
                ToolRefusal::NotText,
                ToolRefusal::FileConflict,
                ToolRefusal::OldTextNotFound,
                ToolRefusal::OldTextNotUnique,
                ToolRefusal::ApprovalDeclined,
                ToolRefusal::WorkspaceError,
                ToolRefusal::Interrupted,
                Denial::McpToolOff.into(),
                ToolRefusal::McpUnavailable,
                ToolRefusal::McpTimeout,
                ToolRefusal::McpError,
                ToolRefusal::McpToolChanged,
            ]
            .map(|refusal| AgentEvent::Refused {
                tool: "write_file".into(),
                reason: refusal.reason_code(),
            }),
        );
        events.extend(
            [
                McpCallView::Ok {
                    result_bytes: 70_000,
                    truncated: true,
                    is_error: false,
                    summary: "[]".into(),
                },
                McpCallView::Denied,
                McpCallView::Declined,
                McpCallView::Failed {
                    code: "MCP_TIMEOUT",
                },
                McpCallView::Interrupted,
            ]
            .map(|outcome| AgentEvent::McpCall {
                server: "Issues".into(),
                tool: "search_issues".into(),
                rule: crate::mcp::tools::ToolRule::Ask,
                arguments: r#"{"query":"bug"}"#.into(),
                sent_bytes: 15,
                outcome,
            }),
        );
        events.extend([
            AgentEvent::McpToolChanged {
                server: "Issues".into(),
                tool: "search_issues".into(),
                rule: crate::mcp::tools::ToolRule::Ask,
            },
            AgentEvent::GitWarning {
                relative_path: ".git".into(),
            },
            AgentEvent::Error {
                code: AgentError::Cancelled,
            },
            AgentEvent::Review(ReviewView {
                incomplete_diff: false,
                reason: ReviewReason::Limit { limit: "toolCalls" },
                files: vec![],
                untracked_changes: vec!["generated.txt".into()],
                git_warnings: vec![".git".into()],
                verification: Verification::Failed {
                    exit_code: None,
                    timed_out: true,
                },
                sandboxed: Some(true),
                summary: None,
                memory: Some(crate::memory::MemoryUse {
                    brief_version: 3,
                    lesson_ids: vec![Uuid::nil()],
                }),
            }),
            AgentEvent::Finished {
                outcome: ReviewDecision::RollBack,
                report: Some(RollbackReport {
                    complete: true,
                    files: vec![FileOutcome {
                        relative_path: path.into(),
                        outcome: RestoreOutcome::Restored,
                    }],
                }),
            },
        ]);
        assert_case_count("AgentEvent", events.len());
        for (i, event) in events.into_iter().enumerate() {
            assert_payload("AgentEvent", i, &event);
        }
    }

    #[test]
    fn recovery_replies_match_contract() {
        let replies = [
            RecoveryReply::List {
                tasks: vec![
                    Recovery::Unfinished(RecoverySummary {
                        task_id: Uuid::nil(),
                        files: vec![checkpoint::ChangedFile {
                            relative_path: "src/a.rs".into(),
                            change: ChangeKind::Modified,
                        }],
                    }),
                    Recovery::Corrupt {
                        task_id: Uuid::from_u128(1),
                        reason: "invalid manifest".into(),
                        workspace_known: false,
                        modified_at: Some(1_700_000_000_000),
                    },
                ],
            },
            RecoveryReply::Resolved { report: None },
        ];
        assert_case_count("AgentRecoveryReply", replies.len());
        for (i, reply) in replies.into_iter().enumerate() {
            assert_payload("AgentRecoveryReply", i, &reply);
        }
    }

    #[test]
    fn agent_permission_is_workbench_only_and_matches_registered_commands() {
        crate::permission_tests::assert_workbench_only_permission(
            include_str!("../permissions/agent.toml"),
            "allow-agent",
            "agent::service::",
            7,
        );
    }
}
