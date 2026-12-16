import { useEffect, useState } from "react";
import type { AgentTaskState } from "./use-agent-task";

interface Entry {
  id: string;
  title: string;
  time: number;
  outcome: string;
  files: string[];
  checks: string[];
  verification: string;
}

function bounded(lines: string[]) {
  return lines.length > 20
    ? [...lines.slice(0, 20), `… and ${lines.length - 20} more`]
    : lines;
}
function clip(value: string) {
  return value.length > 180 ? value.slice(0, 179) + "…" : value;
}

function snapshot(state: AgentTaskState, prompt: string, id: string): Entry {
  const finished = state.entries.find((e) => e.kind === "finished");
  const report = finished?.report;
  const review = state.review;
  const edits = new Map<string, string>();
  const commands: string[] = [];
  for (const event of state.entries) {
    if (event.kind === "edit") edits.set(event.relativePath, event.change);
    if (event.kind === "command") {
      const { cancelled, timedOut, exitCode } = event.outcome;
      const result = cancelled
        ? "Cancelled"
        : timedOut
          ? "Timed out"
          : exitCode === 0
            ? "Passed"
            : exitCode === null
              ? "No exit code"
              : `Exit ${exitCode}`;
      // Only persist known test invocations. Arbitrary arguments can contain credentials.
      const command = event.argv.join(" ");
      const name =
        /^(?:(?:npm|pnpm|yarn|bun|cargo) test|go test \.\/\.\.\.|pytest)$/.test(
          command,
        )
          ? command
          : event.tests
            ? "Test command"
            : "Shell command";
      commands.push(`${name} · ${result}`);
    }
  }
  const files = review
    ? review.files.map((f) => [f.relativePath, f.change] as const)
    : [...edits];
  const rollback = new Map(
    report?.files.map((f) => [f.relativePath, f.outcome]),
  );
  const outcome = !finished
    ? state.error === "CANCELLED"
      ? "Stopped"
      : "Failed"
    : finished.outcome === "keep"
      ? files.length
        ? "Kept"
        : "No changes"
      : report?.complete === false
        ? "Rollback incomplete"
        : "Rolled back";
  const verification = review?.verification;
  return {
    id,
    title: clip(prompt),
    time: Date.now(),
    outcome,
    files: bounded(
      files.map(
        ([path, change]) =>
          clip(`${change} · ${path}`) +
          (rollback.has(path) ? ` · ${rollback.get(path)}` : ""),
      ),
    ),
    checks: bounded(commands),
    verification: !verification
      ? "Verification unavailable"
      : verification.status === "noCommand"
        ? "No verification configured"
        : verification.status === "notRun"
          ? "Verification skipped"
          : verification.status === "failed" && verification.timedOut
            ? "Verification timed out"
            : `Verification ${verification.status}`,
  };
}

function strings(value: unknown) {
  return (
    Array.isArray(value) &&
    value.length <= 21 &&
    value.every((item) => typeof item === "string")
  );
}
function valid(value: unknown): value is Entry {
  return (
    typeof value === "object" &&
    value !== null &&
    "id" in value &&
    typeof value.id === "string" &&
    "title" in value &&
    typeof value.title === "string" &&
    "time" in value &&
    typeof value.time === "number" &&
    Number.isFinite(new Date(value.time).getTime()) &&
    "outcome" in value &&
    typeof value.outcome === "string" &&
    "verification" in value &&
    typeof value.verification === "string" &&
    "files" in value &&
    strings(value.files) &&
    "checks" in value &&
    strings(value.checks)
  );
}
function read(key: string | undefined): Entry[] {
  if (!key) return [];
  try {
    const data: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    return Array.isArray(data) ? data.filter(valid).slice(0, 20) : [];
  } catch {
    return [];
  }
}

export function TaskHistory({
  path,
  state,
  prompt,
}: {
  path: string | undefined;
  state: AgentTaskState;
  prompt: string;
}) {
  const key = path ? `turing:agent-history:v1:${path}` : undefined;
  const [entries, setEntries] = useState(() => read(key));
  const [warning, setWarning] = useState("");
  const [confirm, setConfirm] = useState(false);
  const [last, setLast] = useState<string>();
  const { taskId, phase } = state;
  if (
    taskId &&
    taskId !== last &&
    (phase === "failed" ||
      (phase === "finished" &&
        state.entries.some((e) => e.kind === "finished")))
  ) {
    setLast(taskId);
    setEntries(
      [
        snapshot(state, prompt, taskId),
        ...entries.filter((e) => e.id !== taskId),
      ].slice(0, 20),
    );
  }
  useEffect(() => {
    if (!key || !last || !entries.length) return;
    try {
      localStorage.setItem(key, JSON.stringify(entries));
    } catch {
      queueMicrotask(() =>
        setWarning("New history is available only in this session."),
      );
    }
  }, [key, last, entries]);
  function clear() {
    try {
      if (key) localStorage.removeItem(key);
      setEntries([]);
      setWarning("");
      setConfirm(false);
    } catch {
      setWarning("Could not clear saved history.");
    }
  }
  if (!entries.length) return null;
  return (
    <details
      className="task-history"
      onToggle={(e) => {
        if (!e.currentTarget.open) setConfirm(false);
      }}
    >
      <summary>
        Task history <span>{entries.length}</span>
      </summary>
      <div className="task-records">
        <div className="history-tools">
          <span>
            {key && !warning ? "Last 20 · On this device" : "This session"}
          </span>
          {confirm ? (
            <>
              <button type="button" onClick={clear}>
                Confirm clear
              </button>
              <button type="button" onClick={() => setConfirm(false)}>
                Cancel
              </button>
            </>
          ) : (
            <button type="button" onClick={() => setConfirm(true)}>
              Clear history
            </button>
          )}
        </div>
        {warning && <p role="alert">{warning}</p>}
        {entries.map((entry) => (
          <details className="task-record" key={entry.id}>
            <summary>
              <strong>{entry.title}</strong>
              <span className="history-meta">
                <b data-outcome={entry.outcome}>{entry.outcome}</b>
                <time dateTime={new Date(entry.time).toISOString()}>
                  {new Date(entry.time).toLocaleString(undefined, {
                    month: "short",
                    day: "numeric",
                    hour: "numeric",
                    minute: "2-digit",
                  })}
                </time>
              </span>
            </summary>
            <div className="history-evidence">
              <strong>{entry.verification}</strong>
              {entry.checks.map((check, i) => (
                <code key={i}>{check}</code>
              ))}
              {entry.files.length > 0 && <strong>File changes</strong>}
              {entry.files.map((file, i) => (
                <code key={i}>{file}</code>
              ))}
            </div>
          </details>
        ))}
      </div>
    </details>
  );
}
