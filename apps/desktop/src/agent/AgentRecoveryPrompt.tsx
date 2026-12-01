import { useEffect, useState } from "react";
import type {
  AgentRecovery,
  AgentRecoveryRequest,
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

  async function resolve(request: AgentRecoveryRequest & { taskId: string }) {
    const { taskId } = request;
    setBusy(taskId);
    setError(false);
    setReport(null);
    try {
      const reply = await agentRecovery(workspaceId, request);
      if (reply.kind !== "resolved")
        throw new Error("Unexpected recovery reply");
      setReport(reply.report);
      if (reply.report?.complete !== false)
        setEntries((entries) =>
          entries.filter((entry) => entry.taskId !== taskId),
        );
    } catch (failure) {
      // CANCELLED: the developer declined the native confirmation; nothing changed.
      if (failure !== "CANCELLED") setError(true);
    } finally {
      setBusy(undefined);
    }
  }
  const decide = (taskId: string, decision: AgentReviewDecision) =>
    void resolve({ action: "resolve", taskId, decision });

  if (!entries.length && !error && report?.complete !== false) return null;
  return (
    <aside className="agent-recovery agent-panel" aria-label="Agent recovery">
      <div role="status">
        {entries.length > 0 && "Agent recovery available"}
      </div>
      {entries.map((entry) => (
        <section key={entry.taskId}>
          {entry.kind === "unfinished" ? (
            <>
              <p>
                An agent task was interrupted. {entry.files.length}{" "}
                {entry.files.length === 1 ? "file changed." : "files changed."}
              </p>
              <div className="agent-controls">
                <button
                  type="button"
                  disabled={!!busy}
                  onClick={() => decide(entry.taskId, "rollBack")}
                >
                  Roll back
                </button>
                <button
                  type="button"
                  disabled={!!busy}
                  onClick={() => decide(entry.taskId, "keep")}
                >
                  Keep
                </button>
              </div>
            </>
          ) : (
            <>
              <p>
                An interrupted agent task left a damaged checkpoint, so its
                changes can't be rolled back.
              </p>
              <p>
                Task {entry.taskId}
                {entry.modifiedAt !== null &&
                  `, last changed ${new Date(entry.modifiedAt).toLocaleString()}`}
                . Reason: {entry.reason}
              </p>
              {!entry.workspaceKnown && (
                <p>
                  Its workspace is unknown: it may belong to a different folder.
                </p>
              )}
              <p>
                Deleting the checkpoint leaves all files as they are. This can't
                be undone.
              </p>
              <div className="agent-controls">
                <button
                  type="button"
                  disabled={!!busy}
                  onClick={() =>
                    void resolve({
                      action: "deleteDamaged",
                      taskId: entry.taskId,
                    })
                  }
                >
                  Delete damaged checkpoint
                </button>
              </div>
            </>
          )}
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
