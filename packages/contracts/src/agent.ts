import type { AskSource } from "./ask";
import type { WorkspaceDescriptor } from "./workspace";

export interface AgentRequest {
  workspaceId: WorkspaceDescriptor["id"];
  modelId: "openrouter-qwen3-coder" | "llama.cpp";
  task: string;
  localServer: string;
  localModel?: string;
}

export interface AgentPlan {
  summary: string;
  steps: string[];
  files: string[];
}

export interface AgentPlanAdjustments {
  verification: string[] | null;
  allowNetwork: boolean;
}

export interface AgentLimits {
  modelCalls: number;
  totalTokens: number;
  toolCalls: number;
  wallClockSecs: number;
  commandSecs: number;
}

export interface AgentCloudScope {
  model: string;
  provider: string;
  maxCalls: number;
  maxTokens: number;
}

export interface AgentSandbox {
  sandboxed: boolean;
  label: string;
}

export type AgentApprovalReason =
  "buildConfigEdit" | "rename" | "delete" | "unsandboxedTests" | "command";

interface AgentChangePath {
  relativePath: string;
  change: "modified" | "created" | "deleted";
}

export interface AgentChangedFile extends AgentChangePath {
  before: string | null;
  after: string | null;
}

export interface AgentReviewFile {
  original: string | null;
  current: string | null;
}

export interface AgentCommandOutcome {
  exitCode: number | null;
  timedOut: boolean;
  cancelled: boolean;
  truncated: boolean;
  stdout: string;
  stderr: string;
  sandboxed: boolean;
}

export type AgentVerification =
  | { status: "passed" }
  | { status: "failed"; exitCode: number | null; timedOut: boolean }
  | { status: "notRun" }
  | { status: "noCommand" };

export type AgentReviewReason =
  | { kind: "finished" }
  | { kind: "cancelled" }
  | { kind: "gaveUp" }
  | {
      kind: "limit";
      limit: "modelCalls" | "tokens" | "toolCalls" | "wallClock";
    }
  | { kind: "failed"; code: AgentError };

export interface AgentReview {
  reason: AgentReviewReason;
  files: AgentChangedFile[];
  untrackedChanges: string[];
  /** Git or hook files a sandboxed test created; review them before running git. */
  gitWarnings: string[];
  verification: AgentVerification;
  sandboxed: boolean | null;
  summary: string | null;
}

export type AgentReviewDecision = "keep" | "rollBack";

export interface AgentRollbackReport {
  complete: boolean;
  files: {
    relativePath: string;
    outcome: "restored" | "removed" | "skipped" | "failed";
  }[];
}

export type AgentEvent =
  | { kind: "planning" }
  | { kind: "verifying" }
  | {
      kind: "plan";
      plan: AgentPlan;
      verification: string[] | null;
      limits: AgentLimits;
      cloud: AgentCloudScope | null;
    }
  | { kind: "executing"; network: boolean; sandbox: AgentSandbox }
  | {
      kind: "approval";
      reason: AgentApprovalReason;
      summary: string;
      granted: boolean;
    }
  | { kind: "read"; relativePath: string; startLine: number; endLine: number }
  | ({ kind: "edit" } & AgentChangedFile)
  | {
      kind: "command";
      argv: string[];
      tests: boolean;
      outcome: AgentCommandOutcome;
      network: boolean;
    }
  | {
      kind: "modelCall";
      number: number;
      sources: AskSource[];
      inputTokens: number | null;
      outputTokens: number | null;
    }
  | { kind: "refused"; tool: string; reason: AgentRefusalCode }
  | { kind: "gitWarning"; relativePath: string }
  | { kind: "error"; code: AgentError }
  | ({ kind: "review" } & AgentReview)
  | {
      kind: "finished";
      outcome: AgentReviewDecision;
      report: AgentRollbackReport | null;
    };

export type AgentRecovery =
  | { kind: "unfinished"; taskId: string; files: AgentChangePath[] }
  | {
      kind: "corrupt";
      taskId: string;
      reason: string;
      /** False when the damaged manifest cannot say which workspace the task ran in. */
      workspaceKnown: boolean;
      /** Milliseconds since the Unix epoch. */
      modifiedAt: number | null;
    };

export type AgentRecoveryRequest =
  | { action: "list" }
  | { action: "resolve"; taskId: string; decision: AgentReviewDecision }
  /** Rust asks for native confirmation before deleting. */
  | { action: "deleteDamaged"; taskId: string };

export type AgentRecoveryReply =
  | { kind: "list"; tasks: AgentRecovery[] }
  | { kind: "resolved"; report: AgentRollbackReport | null };

export type AgentError =
  | "WORKSPACE_DENIED"
  | "BUSY"
  | "INVALID_REQUEST"
  | "MODEL_UNAVAILABLE"
  | "MODEL_CANNOT_CALL_TOOLS"
  | "INFERENCE_FAILED"
  | "CLOUD_CONSENT_DECLINED"
  | "CLOUD_KEY_REQUIRED"
  | "CREDENTIAL_STORE"
  | "PROVIDER_UNAUTHORIZED"
  | "PROVIDER_RATE_LIMITED"
  | "PROVIDER_UNAVAILABLE"
  | "PROVIDER_NO_PRIVATE_ROUTE"
  | "PLAN_DECLINED"
  | "TASK_NOT_FOUND"
  | "CHECKPOINT_IO"
  | "ROLLBACK_INCOMPLETE"
  | "CANCELLED";

export type AgentRefusalCode =
  | "INVALID_ARGUMENTS"
  | "SECRET_FILE"
  | "GIT_DIRECTORY"
  | "DIRTY_IN_EDITOR"
  | "NOT_IN_PHASE"
  | "DENIED_GIT"
  | "SHELL_INTERPRETER"
  | "UNKNOWN_GIT_SUBCOMMAND"
  | "EMPTY_ARGV"
  | "TESTS_NOT_APPROVED"
  | "SHORT_NAME"
  | "VERIFICATION_NOT_ORDINARY"
  | "OUTSIDE_WORKSPACE"
  | "NOT_FOUND"
  | "NOT_TEXT"
  | "FILE_CONFLICT"
  | "OLD_TEXT_NOT_FOUND"
  | "OLD_TEXT_NOT_UNIQUE"
  | "APPROVAL_DECLINED"
  | "WORKSPACE_ERROR"
  | "INTERRUPTED";
