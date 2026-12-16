import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AgentEvent,
  AgentRequest,
  AgentPlanAdjustments,
  AgentReviewDecision,
  AgentReviewFile,
  AgentRecoveryRequest,
  AgentRecoveryReply,
} from "@turing/contracts";

export function startAgent(
  taskId: string,
  request: AgentRequest,
  onEvent: (event: AgentEvent) => void,
) {
  return invoke<void>("agent_start", {
    taskId,
    request,
    events: new Channel<AgentEvent>(onEvent),
  });
}
export function submitAgentPlan(
  taskId: string,
  adjustments: AgentPlanAdjustments,
) {
  return invoke<void>("agent_submit_plan", { taskId, adjustments });
}
export function stopAgent(taskId: string) {
  return invoke<void>("agent_stop", { taskId });
}
export function reportDirtyFiles(taskId: string, paths: string[]) {
  return invoke<void>("agent_dirty_files", { taskId, paths });
}
export function reviewAgent(
  taskId: string,
  decision: AgentReviewDecision,
  teaching?: string,
) {
  return invoke<void>("agent_review", { taskId, decision, teaching });
}
export function agentReviewFile(taskId: string, relativePath: string) {
  return invoke<AgentReviewFile>("agent_review_file", { taskId, relativePath });
}
export function agentRecovery(
  workspaceId: string,
  request: AgentRecoveryRequest,
) {
  return invoke<AgentRecoveryReply>("agent_recovery", { workspaceId, request });
}
