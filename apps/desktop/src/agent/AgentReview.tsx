import { lazy, Suspense, useState } from "react";
import type {
  AgentChangedFile,
  AgentReview as Review,
  AgentReviewDecision,
  AgentReviewFile,
  AgentRollbackReport,
  AgentVerification,
} from "@turing/contracts";
import { agentReviewFile } from "./agent-ipc";
import { UsedMemory } from "../memory/UsedMemory";

const AgentDiff = lazy(() => import("./AgentDiff"));

function verificationText(result: AgentVerification) {
  switch (result.status) {
    case "passed":
      return "Tests passed";
    case "notRun":
      return "Tests not run";
    case "noCommand":
      return "No verification command";
    case "failed":
      return result.timedOut
        ? "Tests timed out"
        : result.exitCode === null
          ? "Tests failed"
          : `Tests failed (exit ${result.exitCode})`;
  }
}

function reasonText(reason: Review["reason"]) {
  switch (reason.kind) {
    case "finished":
      return "Agent finished";
    case "cancelled":
      return "Agent stopped";
    case "limit":
      return `Limit reached: ${reason.limit}`;
    case "gaveUp":
      return "The agent ended the task early";
    case "failed":
      return `Agent error: ${reason.code}`;
  }
}

export function RollbackIssues({
  report,
}: {
  report: AgentRollbackReport | null;
}) {
  if (!report || report.complete) return null;
  const files = report.files.filter(
    (file) => file.outcome === "failed" || file.outcome === "skipped",
  );
  return (
    <div role="alert">
      <p>Some files were not rolled back</p>
      <ul>
        {files.map((file) => (
          <li key={file.relativePath}>{file.relativePath}</li>
        ))}
      </ul>
    </div>
  );
}

export function AgentReview({
  taskId,
  workspaceId,
  review,
  openLesson,
  onDecide,
}: {
  taskId: string;
  workspaceId: string;
  review: Review;
  openLesson?: (id: string) => void;
  onDecide: (decision: AgentReviewDecision, teaching?: string) => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [teach, setTeach] = useState(false);
  const [note, setNote] = useState("");
  async function decide(decision: AgentReviewDecision) {
    setBusy(true);
    setError(false);
    try {
      if (teach) await onDecide(decision, note.trim());
      else await onDecide(decision);
    } catch {
      setError(true);
      setBusy(false);
    }
  }
  return (
    <section
      className="agent-plan agent-review"
      aria-label="Review agent changes"
    >
      <h3>Review agent changes</h3>
      <p>{reasonText(review.reason)}</p>
      {review.summary && <p>{review.summary}</p>}
      <UsedMemory
        workspaceId={workspaceId}
        used={review.memory}
        openLesson={openLesson}
      />
      <p>
        <strong>{verificationText(review.verification)}</strong>
      </p>
      {review.memory && (
        <div className="teach-review">
          <button
            type="button"
            className="quiet-button"
            aria-expanded={teach}
            disabled={busy}
            onClick={() => setTeach(!teach)}
          >
            Teach Turing
          </button>
          {teach && (
            <label>
              What should change next time?
              <textarea
                rows={3}
                maxLength={512}
                value={note}
                onChange={(event) => setNote(event.target.value)}
                placeholder="Explain a rejected step or correction (optional)"
                disabled={busy}
              />
              <small>
                After Keep or Roll back, Turing can draft a lesson if learning
                is on. You review it before it takes effect.
              </small>
            </label>
          )}
        </div>
      )}
      {review.sandboxed !== null && (
        <p>
          {review.sandboxed ? "Tests ran sandboxed" : "Tests ran unsandboxed"}
        </p>
      )}
      {review.files.length > 0 ? (
        <ul className="agent-review-files">
          {review.files.map((file) => (
            <ReviewEntry key={file.relativePath} taskId={taskId} file={file} />
          ))}
        </ul>
      ) : (
        <p>No agent file changes.</p>
      )}
      {review.gitWarnings.length > 0 && (
        <div role="alert">
          <h4>Created by a test: review before running git</h4>
          <ul>
            {review.gitWarnings.map((path) => (
              <li key={path}>{path}</li>
            ))}
          </ul>
        </div>
      )}
      {review.untrackedChanges.length > 0 && (
        <div>
          <h4>Not covered by rollback</h4>
          <ul>
            {review.untrackedChanges.map((path) => (
              <li key={path}>{path}</li>
            ))}
          </ul>
        </div>
      )}
      <small>Ignored folders such as target/ are not checked.</small>
      {error && (
        <p role="alert">Couldn't send the review decision. Try again.</p>
      )}
      <div className="agent-controls">
        <button
          type="button"
          disabled={busy}
          onClick={() => void decide("keep")}
        >
          Keep
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void decide("rollBack")}
        >
          Roll back
        </button>
      </div>
    </section>
  );
}

function ReviewEntry({
  taskId,
  file,
}: {
  taskId: string;
  file: AgentChangedFile;
}) {
  const [open, setOpen] = useState(false);
  const [diff, setDiff] = useState<AgentReviewFile>();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(false);
  function load() {
    if (loading || diff) return;
    setLoading(true);
    setError(false);
    void agentReviewFile(taskId, file.relativePath)
      .then(setDiff, () => setError(true))
      .finally(() => setLoading(false));
  }
  return (
    <li>
      <details
        onToggle={(event) => {
          const expanded = event.currentTarget.open;
          setOpen(expanded);
          if (expanded) load();
        }}
      >
        <summary>
          <code>{file.relativePath}</code> · {file.change}
        </summary>
        {open &&
          (loading ? (
            <p>Loading diff…</p>
          ) : error ? (
            <div role="alert">
              Couldn't load the diff.{" "}
              <button type="button" onClick={load}>
                Try again
              </button>
            </div>
          ) : diff ? (
            diff.original === null && diff.current === null ? (
              <p>Diff unavailable.</p>
            ) : (
              <Suspense fallback={<p>Loading diff editor…</p>}>
                <AgentDiff
                  original={diff.original}
                  current={diff.current}
                  path={file.relativePath}
                />
              </Suspense>
            )
          ) : null)}
      </details>
    </li>
  );
}
