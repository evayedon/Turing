import { learnFrom } from "../memory/learn";
import { useEffect, useRef, useState } from "react";
import type {
  AgentEvent,
  AgentRequest,
  AgentPlanAdjustments,
  AgentReview,
  AgentReviewDecision,
} from "@turing/contracts";
import { loadLocalServer, recordCloudUsage } from "../ask/ask-history";
import { isCloudModel } from "../ask/ask-ipc";
import {
  reportDirtyFiles,
  reviewAgent,
  startAgent,
  stopAgent,
  submitAgentPlan,
} from "./agent-ipc";

export type AgentPhase =
  | "idle"
  | "planning"
  | "awaitingPlan"
  | "executing"
  | "review"
  | "finished"
  | "failed";
export interface AgentTaskState {
  phase: AgentPhase;
  entries: AgentEvent[];
  taskId?: string;
  plan?: Extract<AgentEvent, { kind: "plan" }>;
  review?: AgentReview;
  error?: string;
  tokens: number;
}

export const idleAgentTask: AgentTaskState = {
  phase: "idle",
  entries: [],
  tokens: 0,
};

export function agentReducer(
  state: AgentTaskState,
  event: AgentEvent,
): AgentTaskState {
  const next = { ...state, entries: [...state.entries, event] };
  switch (event.kind) {
    case "planning":
      return { ...next, phase: "planning" };
    case "plan":
      return { ...next, phase: "awaitingPlan", plan: event };
    case "executing":
      return { ...next, phase: "executing" };
    case "review":
      return { ...next, phase: "review", review: event };
    case "finished":
      return { ...next, phase: "finished" };
    case "error":
      return { ...next, phase: "failed", error: event.code };
    case "modelCall":
      return {
        ...next,
        tokens:
          state.tokens + (event.inputTokens ?? 0) + (event.outputTokens ?? 0),
      };
    default:
      return next;
  }
}

export function useAgentTask(
  workspaceId: string,
  dirtyPaths: string[],
  refreshFile?: (path: string, content: string) => void,
) {
  const [state, setState] = useState(idleAgentTask);
  const [stopping, setStopping] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [actionError, setActionError] = useState<string>();
  const [learning, setLearning] = useState("");
  const latestTask = useRef<string>(undefined);
  const active = useRef<string>(undefined);
  const dirty = useRef(dirtyPaths);
  useEffect(() => {
    const previous = dirty.current;
    if (
      previous.length === dirtyPaths.length &&
      previous.every((path, index) => path === dirtyPaths[index])
    )
      return;
    dirty.current = dirtyPaths;
    const taskId = active.current;
    if (taskId) void reportDirtyFiles(taskId, dirtyPaths).catch(() => {});
  }, [dirtyPaths]);
  useEffect(
    () => () => {
      const taskId = active.current;
      active.current = undefined;
      if (taskId) void stopAgent(taskId).catch(() => {});
    },
    [],
  );

  function start(task: string, modelId: AgentRequest["modelId"]) {
    if (active.current) return false;
    const taskId = crypto.randomUUID();
    active.current = taskId;
    latestTask.current = taskId;
    setLearning("");
    let usedMemory = false;
    setStopping(false);
    setSubmitting(false);
    setActionError(undefined);
    setState({ ...idleAgentTask, taskId, phase: "planning" });
    const original = new Map<string, string | null>();
    const local = loadLocalServer();
    void startAgent(
      taskId,
      {
        task,
        workspaceId,
        modelId,
        localServer: `http://${local.address}`,
        ...(local.model ? { localModel: local.model } : {}),
      },
      (event) => {
        if (active.current !== taskId) return;
        if (event.kind === "review") usedMemory = !!event.memory;
        if (event.kind === "finished" && usedMemory) {
          setLearning("Checking project memory…");
          void learnFrom(workspaceId, taskId, null, "").then((message) => {
            if (latestTask.current === taskId) setLearning(message);
          });
        }
        if (event.kind === "edit") {
          if (!original.has(event.relativePath))
            original.set(event.relativePath, event.before);
          if (event.after !== null)
            refreshFile?.(event.relativePath, event.after);
        }
        if (event.kind === "finished" && event.outcome === "rollBack") {
          for (const file of event.report?.files ?? []) {
            const content = original.get(file.relativePath);
            if (file.outcome === "restored" && typeof content === "string") {
              refreshFile?.(file.relativePath, content);
            }
          }
        }
        if (event.kind === "planning")
          void reportDirtyFiles(taskId, dirty.current).catch(() => {});
        if (event.kind === "executing" || event.kind === "review") {
          setSubmitting(false);
          setStopping(false);
        }
        if (
          event.kind === "modelCall" &&
          isCloudModel(modelId) &&
          event.inputTokens !== null &&
          event.outputTokens !== null
        ) {
          recordCloudUsage(event.inputTokens + event.outputTokens);
        }
        setState((state) => agentReducer(state, event));
      },
    )
      .catch((error: unknown) => {
        if (active.current !== taskId) return;
        setState((state) =>
          state.phase === "finished"
            ? state
            : {
                ...state,
                phase: "failed",
                error: typeof error === "string" ? error : "INFERENCE_FAILED",
              },
        );
      })
      .finally(() => {
        if (active.current !== taskId) return;
        active.current = undefined;
        setSubmitting(false);
        setStopping(false);
        setState((state) =>
          state.phase === "finished" || state.phase === "failed"
            ? state
            : { ...state, phase: "finished" },
        );
      });
    return true;
  }

  async function submitPlan(adjustments: AgentPlanAdjustments) {
    const taskId = active.current;
    if (!taskId || submitting) return;
    setSubmitting(true);
    setActionError(undefined);
    try {
      // Prevent the plan from opening until Rust has the latest editor snapshot.
      await reportDirtyFiles(taskId, dirty.current);
      await submitAgentPlan(taskId, adjustments);
    } catch {
      if (active.current === taskId) {
        setSubmitting(false);
        setActionError(
          "Couldn't submit the plan. Check that the verification command is an ordinary test command, then try again.",
        );
      }
    }
  }

  function stop() {
    const taskId = active.current;
    if (!taskId || stopping) return;
    setStopping(true);
    setActionError(undefined);
    void stopAgent(taskId).catch(() => {
      if (active.current === taskId) {
        setStopping(false);
        setActionError("Couldn't stop the agent. Try again.");
      }
    });
  }

  function review(decision: AgentReviewDecision, teaching?: string) {
    const taskId = active.current;
    if (!taskId) return Promise.reject(new Error("No active agent task"));
    return reviewAgent(taskId, decision, teaching);
  }

  return {
    state,
    start,
    submitPlan,
    stop,
    review,
    submitting,
    stopping,
    actionError,
    learning,
  };
}
