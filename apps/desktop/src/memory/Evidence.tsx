import { useState } from "react";
import type { ComparisonTarget, LearningEvidence } from "@turing/contracts";
import { memory } from "./memory-ipc";

const missingTarget = {
  notKept: "The task had no kept outcome.",
  noChanges: "There were no file changes to compare.",
  incompleteDiff: "Some changes could not be captured.",
  incompleteRequest: "The saved request was shortened or redacted.",
  noVerification: "No verification command was approved.",
  incompleteCommand: "A saved command was shortened or redacted.",
};

function Comparison({ target }: { target: ComparisonTarget }) {
  if (target.status !== "recorded") {
    return <p>No comparison baseline. {missingTarget[target.status]}</p>;
  }
  return (
    <p>
      Comparison baseline · {target.fileCount}{" "}
      {target.fileCount === 1 ? "file" : "files"} ·{" "}
      <code title={target.diffSha256}>{target.diffSha256.slice(0, 12)}</code>
    </p>
  );
}

export function Evidence({
  workspaceId,
  id,
}: {
  workspaceId: string;
  id: string;
}) {
  const [record, setRecord] = useState<LearningEvidence>();
  const [failed, setFailed] = useState(false);
  return (
    <details
      className="learning-evidence"
      onToggle={(event) => {
        if (!event.currentTarget.open || record) return;
        setFailed(false);
        void memory
          .evidence(workspaceId, id)
          .then(setRecord, () => setFailed(true));
      }}
    >
      <summary>View evidence · {id.slice(0, 8)}</summary>
      {!record ? (
        <p role="status">
          {failed
            ? "Evidence unavailable. Reopen to retry."
            : "Loading evidence…"}
        </p>
      ) : (
        <>
          <p className="memory-muted">
            {record.outcome} · {new Date(record.at * 1000).toLocaleString()} ·{" "}
            {record.model || "Local model"}
          </p>
          <p>{record.request}</p>
          {record.plan && <p>{record.plan}</p>}
          {record.correction && record.correction !== record.outcome && (
            <blockquote>{record.correction}</blockquote>
          )}
          {record.verification && (
            <>
              <p>
                {record.verification.checks?.length
                  ? "Verification"
                  : record.verification.command || "Verification"}{" "}
                · {record.verification.result?.status ?? "No result"}
              </p>
              {record.verification.checks?.map((check, index) => (
                <p key={index}>
                  <code>{check.command}</code> ·{" "}
                  {check.cancelled
                    ? "Cancelled"
                    : check.timedOut
                      ? "Timed out"
                      : check.exitCode === 0
                        ? "Passed"
                        : check.exitCode === null
                          ? "Failed"
                          : `Exit ${check.exitCode}`}
                </p>
              ))}
              {record.verification.rejected.length > 0 && (
                <p>
                  Declined steps · {record.verification.rejected.join(", ")}
                </p>
              )}
              {record.verification.comparison && (
                <Comparison target={record.verification.comparison} />
              )}
              {record.verification.startHead && (
                <p>
                  Starting commit ·{" "}
                  <code>{record.verification.startHead.slice(0, 10)}</code>
                </p>
              )}
            </>
          )}
          {record.files.map((file) => (
            <details key={file.path}>
              <summary>
                {file.path} · {file.edited ? "edited before Keep" : file.change}
              </summary>
              {file.before && <pre aria-label="Before">{file.before}</pre>}
              {file.after && <pre aria-label="After">{file.after}</pre>}
              {!file.before && !file.after && <p>No excerpt saved.</p>}
            </details>
          ))}
        </>
      )}
    </details>
  );
}
