import { useEffect, useState } from "react";
import type {
  AgentRecovery,
  AgentReviewDecision,
  AgentRollbackReport,
} from "@turing/contracts";
import { agentRecovery } from "./agent-ipc";
import { RollbackIssues } from "./AgentReview";

export function AgentRecoveryPrompt({ workspaceId }: { workspaceId: string }) {
  const [entries, setEntries] = useState<AgentRecovery[]>([]);
  const [busy, setBusy] = useState<string>();
  const [error, setError] = useState(false);
  const [report, setReport] = useState<AgentRollbackReport | null>(null);

  useEffect(() => {
    let current = true;
    void agentRecovery(workspaceId, { action: "list" }).then(
      (reply) => {
        if (current && reply?.kind === "list") setEntries(reply.tasks);
      },
      () => {
        if (current) setError(true);
      },
    );
    return () => {
      current = false;
    };
  }, [workspaceId]);

  async function resolve(taskId: string, decision: AgentReviewDecision) {
    setBusy(taskId);
    setError(false);
    setReport(null);
    try {
      const reply = await agentRecovery(workspaceId, {
        action: "resolve",
        taskId,
        decision,
      });
      if (reply.kind !== "resolved")
        throw new Error("Unexpected recovery reply");
      setReport(reply.report);
      if (reply.report?.complete !== false)
        setEntries((entries) =>
          entries.filter((entry) => entry.taskId !== taskId),
        );
    } catch {
      setError(true);
    } finally {
      setBusy(undefined);
    }
  }

  if (!entries.length && !error && report?.complete !== false) return null;
  return (
    <aside className="agent-recovery agent-panel" aria-label="Agent recovery">
      <div role="status">
        {entries.length > 0 && "Agent recovery available"}
      </div>
      {entries.map((entry) => (
        <section key={entry.taskId}>
          {entry.kind === "unfinished" ? (
            <p>
              An agent task was interrupted. {entry.files.length}{" "}
              {entry.files.length === 1 ? "file changed." : "files changed."}
            </p>
          ) : (
            <p>The interrupted agent task has an unreadable checkpoint.</p>
          )}
          <div className="agent-controls">
            {entry.kind === "unfinished" && (
              <button
                type="button"
                disabled={!!busy}
                onClick={() => void resolve(entry.taskId, "rollBack")}
              >
                Roll back
              </button>
            )}
            <button
              type="button"
              disabled={!!busy}
              onClick={() => void resolve(entry.taskId, "keep")}
            >
              Keep
            </button>
          </div>
        </section>
      ))}
      <RollbackIssues report={report} />
      {error && (
        <div role="alert">
          Couldn't check or resolve agent recovery.{" "}
          <button type="button" onClick={() => setError(false)}>
            Dismiss
          </button>
        </div>
      )}
    </aside>
  );
}
