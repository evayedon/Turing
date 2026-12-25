import type {
  AgentRequest,
  MeasureCandidate,
  MeasureProgress,
  MeasureReport,
  ReportHeader,
} from "@turing/contracts";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { loadLocalServer } from "../ask/ask-history";
import { cloudModels, isCloudModel, providerNameOf } from "../ask/ask-ipc";
import { memoryErrorMessage } from "./memory-errors";
import { memory } from "./memory-ipc";

const REPEATS = 6;
const PRESELECTED = 10;
const pct = (value: number | null) =>
  value === null ? "—" : `${Math.round(value * 100)}%`;
const spread = (value: [number, number] | null) =>
  value ? ` (spread ${pct(value[0])}–${pct(value[1])})` : "";
const passes = (runs: MeasureReport["tasks"][number]["on"]) =>
  `${runs.filter((run) => run.verification.status === "passed").length}/${runs.length}`;
const sandboxNote = {
  all: "Verification ran sandboxed in all runs.",
  some: "Verification ran sandboxed in some runs, unsandboxed in others.",
  none: "Verification ran sandboxed in no runs (unsandboxed).",
  notRun: "Verification did not run in any run.",
} as const;
const kinds = (task: MeasureReport["tasks"][number]) =>
  [...new Set([...task.on, ...task.off].map((run) => run.matched))].join(
    ", ",
  ) || "—";

// Mirrors Limits::MAX.total_tokens in the native approval text.
const TOKEN_CAP = 400000;

/** Keyed by workspace, so nothing of another folder's candidates, reports or run survives. */
export function MemoryMeasure({ workspaceId }: { workspaceId: string }) {
  return <Measure key={workspaceId} workspaceId={workspaceId} />;
}

function Measure({ workspaceId }: { workspaceId: string }) {
  const id = useId();
  const [candidates, setCandidates] = useState<MeasureCandidate[]>([]);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [reports, setReports] = useState<ReportHeader[]>([]);
  const [open, setOpen] = useState<MeasureReport>();
  const [progress, setProgress] = useState<MeasureProgress>();
  const [running, setRunning] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [model, setModel] = useState<AgentRequest["modelId"]>(
    "openrouter-qwen3-coder",
  );
  const [status, setStatus] = useState("");
  // The workspace this component currently shows; late results for another are dropped.
  const current = useRef(workspaceId);

  const refreshReports = useCallback(
    (forWorkspace: string) =>
      memory.reports(forWorkspace).then(
        (list) => {
          if (current.current === forWorkspace) setReports(list);
        },
        () => {
          if (current.current === forWorkspace)
            setStatus("Couldn't load reports.");
        },
      ),
    [],
  );

  useEffect(() => {
    current.current = workspaceId;
    let cancelled = false;
    void memory.measureCandidates(workspaceId).then(
      (list) => {
        if (cancelled) return;
        const newest = [...list].sort((a, b) => b.at - a.at);
        setCandidates(newest);
        setSelected(
          new Set(
            newest
              .filter((item) => item.replayable)
              .slice(0, PRESELECTED)
              .map((item) => item.id),
          ),
        );
      },
      (error: unknown) => {
        if (!cancelled) setStatus(memoryErrorMessage(error) ?? "");
      },
    );
    void refreshReports(workspaceId);
    return () => {
      cancelled = true;
      current.current = "";
    };
  }, [workspaceId, refreshReports]);

  async function start() {
    const from = workspaceId;
    const server = loadLocalServer();
    setRunning(true);
    setStatus("");
    setProgress(undefined);
    try {
      await memory.measureStart(
        from,
        candidates.filter((item) => selected.has(item.id)).map((i) => i.id),
        model,
        `http://${server.address}`,
        server.model || null,
        (event) => {
          if (event.kind === "progress" && current.current === from)
            setProgress(event);
        },
      );
    } catch (error) {
      // A declined consent is a choice; other failures may still have saved a partial report.
      if (current.current === from) setStatus(memoryErrorMessage(error) ?? "");
    } finally {
      if (current.current === from) {
        setRunning(false);
        setStopping(false);
        setProgress(undefined);
      }
      void refreshReports(from);
    }
  }

  function stop() {
    setStopping(true);
    void memory.measureStop(workspaceId).catch((error: unknown) => {
      setStopping(false);
      setStatus(memoryErrorMessage(error) ?? "");
    });
  }

  async function show(header: ReportHeader) {
    const from = workspaceId;
    try {
      const report = await memory.report(from, header.id);
      if (current.current === from) setOpen(report);
    } catch (error) {
      if (current.current === from) setStatus(memoryErrorMessage(error) ?? "");
    }
  }

  const count = selected.size;
  const runs = count * REPEATS;
  const done = progress?.done ?? 0;
  const total = progress?.total ?? 0;
  return (
    <div className="memory-list">
      <section className="memory-card" aria-label="Tasks to measure">
        <p className="memory-muted">
          Replays kept Agent tasks with project memory on and off.
        </p>
        <ul className="memory-list measure-candidates">
          {candidates.length === 0 && (
            <li className="memory-muted">No kept Agent tasks yet.</li>
          )}
          {candidates.map((item) => (
            <li key={item.id}>
              <label>
                <input
                  type="checkbox"
                  checked={selected.has(item.id)}
                  disabled={!item.replayable || running}
                  aria-describedby={
                    item.replayable ? undefined : `${id}-${item.id}-reason`
                  }
                  onChange={(event) => {
                    const on = event.currentTarget.checked;
                    setSelected((now) => {
                      const next = new Set(now);
                      if (on) next.add(item.id);
                      else next.delete(item.id);
                      return next;
                    });
                  }}
                />{" "}
                {item.request}
              </label>
              {!item.replayable && (
                <small id={`${id}-${item.id}-reason`} className="memory-muted">
                  {" "}
                  {item.reason}
                </small>
              )}
            </li>
          ))}
        </ul>
        <p>{`${count} selected · ${count} × ${REPEATS} runs`}</p>
        <div className="memory-actions">
          <label htmlFor={`${id}-model`}>Model</label>
          <select
            id={`${id}-model`}
            value={model}
            disabled={running}
            onChange={(event) => {
              const next = event.currentTarget.value;
              setModel(isCloudModel(next) ? next : "llama.cpp");
            }}
          >
            {cloudModels.map((option) => (
              <option key={option.id} value={option.id}>
                {option.label}
              </option>
            ))}
            <option value="llama.cpp">llama.cpp</option>
          </select>
          {running ? (
            <button
              className="quiet-button"
              type="button"
              disabled={stopping}
              onClick={stop}
            >
              {stopping ? "Stopping…" : "Stop"}
            </button>
          ) : (
            <button
              className="quiet-button"
              type="button"
              disabled={count === 0}
              onClick={() => void start()}
            >
              Measure
            </button>
          )}
        </div>
        <p className="memory-muted" role="note">
          {`${runs} runs run unattended in disposable copies of this folder, at most ${TOKEN_CAP} tokens each. `}
          {isCloudModel(model)
            ? `Cloud runs send task content and project memory to ${providerNameOf(model)}. `
            : "Local runs stay on this machine. "}
          Turing has no price table, so cost is not estimated. Network blocking
          is environment-level only. Turing asks for approval once before
          running.
        </p>
        {running && (
          <div className="measure-progress">
            <div
              role="progressbar"
              aria-label="Measurement progress"
              aria-valuemin={0}
              aria-valuemax={total}
              aria-valuenow={done}
              aria-valuetext={`Run ${done} of ${total}`}
            >
              <span style={{ width: `${total ? (done / total) * 100 : 0}%` }} />
            </div>
            <small>{`Run ${done} of ${total}`}</small>
          </div>
        )}
        <p role="status">{status}</p>
      </section>
      <section className="memory-card" aria-label="Reports">
        {reports.length === 0 && <p className="memory-muted">No reports.</p>}
        <ul className="memory-list">
          {reports.map((header) => (
            <li key={header.id}>
              <button
                className="quiet-button"
                type="button"
                onClick={() => void show(header)}
              >
                {`${new Date(header.at * 1000).toLocaleString()} · ${header.model} · on ${pct(header.onMean)} / off ${pct(header.offMean)}${header.stopped ? " · stopped" : ""}`}
              </button>
            </li>
          ))}
        </ul>
      </section>
      {open && <ReportView report={open} />}
    </div>
  );
}

function ReportView({ report }: { report: MeasureReport }) {
  const s = report.summary;
  return (
    <section className="memory-card" aria-label="Report">
      <ul className="memory-list">
        <li>{`Memory on: ${pct(s.onMean)}${spread(s.onSpread)}`}</li>
        <li>{`Memory off: ${pct(s.offMean)}${spread(s.offSpread)}`}</li>
        <li>{`${s.counted} tasks counted · ${s.correctionsAvoided} corrections avoided`}</li>
        <li>{`Tokens on: ${s.onTokens.input} in / ${s.onTokens.output} out · off: ${s.offTokens.input} in / ${s.offTokens.output} out`}</li>
        <li>{`Model: ${report.model}`}</li>
        <li>{sandboxNote[report.sandboxed]}</li>
        <li>{s.cost === null ? s.costNote : `Cost: ${s.cost}`}</li>
        <li>{report.network}</li>
      </ul>
      {s.meetsMinimum && (
        <p className="memory-muted">
          Meets the 10-task minimum for a conclusive comparison.
        </p>
      )}
      {!s.meetsMinimum && (
        <p className="memory-warning" role="note">
          Results are below the 10-task minimum and are not conclusive.
        </p>
      )}
      {report.stopped && <p className="memory-muted">Stopped early.</p>}
      {report.runsDropped && (
        <p className="memory-muted">
          Per-run detail was dropped to save space.
        </p>
      )}
      <table className="measure-table" aria-label="Per-task results">
        <thead>
          <tr>
            <th scope="col">Request</th>
            <th scope="col">Memory on</th>
            <th scope="col">Memory off</th>
            <th scope="col">Matched</th>
            <th scope="col">Inconclusive</th>
          </tr>
        </thead>
        <tbody>
          {report.tasks.map((task) => (
            <tr key={task.id}>
              <th scope="row">{task.request}</th>
              <td>{passes(task.on)}</td>
              <td>{passes(task.off)}</td>
              <td>{kinds(task)}</td>
              <td>{task.inconclusive ?? "—"}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}
