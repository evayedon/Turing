import type {
  AgentRequest,
  MeasureCandidate,
  MeasureProgress,
  MeasureReport,
  ReportHeader,
} from "@turing/contracts";
import { useEffect, useId, useRef, useState } from "react";
import { loadLocalServer } from "../ask/ask-history";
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
const kinds = (task: MeasureReport["tasks"][number]) =>
  [...new Set([...task.on, ...task.off].map((run) => run.matched))].join(
    ", ",
  ) || "—";

export function MemoryMeasure({ workspaceId }: { workspaceId: string }) {
  const id = useId();
  const [candidates, setCandidates] = useState<MeasureCandidate[]>([]);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [reports, setReports] = useState<ReportHeader[]>([]);
  const [open, setOpen] = useState<MeasureReport>();
  const [progress, setProgress] = useState<MeasureProgress>();
  const [running, setRunning] = useState(false);
  const [model, setModel] = useState<AgentRequest["modelId"]>(
    "openrouter-qwen3-coder",
  );
  const [status, setStatus] = useState("");
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const refreshReports = () =>
    memory.reports(workspaceId).then(
      (list) => mounted.current && setReports(list),
      () => mounted.current && setStatus("Couldn't load reports."),
    );

  useEffect(() => {
    void memory.measureCandidates(workspaceId).then(
      (list) => {
        if (!mounted.current) return;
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
      (error: unknown) =>
        mounted.current && setStatus(memoryErrorMessage(error) ?? ""),
    );
    void refreshReports();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- refresh is stable per workspace
  }, [workspaceId]);

  async function start() {
    const server = loadLocalServer();
    setRunning(true);
    setStatus("");
    setProgress(undefined);
    try {
      await memory.measureStart(
        workspaceId,
        candidates.filter((item) => selected.has(item.id)).map((i) => i.id),
        model,
        `http://${server.address}`,
        server.model || null,
        (event) => {
          if (event.kind === "progress" && mounted.current) setProgress(event);
        },
      );
    } catch (error) {
      // A declined consent is a choice; other failures may still have saved a partial report.
      if (mounted.current) setStatus(memoryErrorMessage(error) ?? "");
    } finally {
      if (mounted.current) {
        setRunning(false);
        setProgress(undefined);
      }
      void refreshReports();
    }
  }

  async function show(header: ReportHeader) {
    try {
      const report = await memory.report(workspaceId, header.id);
      if (mounted.current) setOpen(report);
    } catch (error) {
      setStatus(memoryErrorMessage(error) ?? "");
    }
  }

  const count = selected.size;
  return (
    <div className="memory-list">
      <section className="memory-card" aria-label="Tasks to measure">
        <p className="memory-muted">
          Replays kept Agent tasks with project memory on and off.
        </p>
        <ul className="memory-list">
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
                <small className="memory-muted"> {item.reason}</small>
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
            onChange={(event) =>
              setModel(
                event.currentTarget.value === "llama.cpp"
                  ? "llama.cpp"
                  : "openrouter-qwen3-coder",
              )
            }
          >
            <option value="openrouter-qwen3-coder">
              Qwen3-Coder via OpenRouter
            </option>
            <option value="llama.cpp">llama.cpp</option>
          </select>
          {running ? (
            <button
              className="quiet-button"
              type="button"
              onClick={() =>
                void memory
                  .measureStop(workspaceId)
                  .catch((error: unknown) =>
                    setStatus(memoryErrorMessage(error) ?? ""),
                  )
              }
            >
              Stop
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
        {running && (
          <div className="measure-progress">
            <div
              role="progressbar"
              aria-label={`Run ${progress?.done ?? 0} of ${progress?.total ?? 0}`}
              aria-valuemin={0}
              aria-valuemax={progress?.total ?? 0}
              aria-valuenow={progress?.done ?? 0}
            >
              <span
                style={{
                  width: `${progress?.total ? (progress.done / progress.total) * 100 : 0}%`,
                }}
              />
            </div>
            <small>{`Run ${progress?.done ?? 0} of ${progress?.total ?? 0}`}</small>
          </div>
        )}
        {status && <p role="status">{status}</p>}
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
        <li>{`Model: ${report.model} · verification sandboxed: ${report.sandboxed}`}</li>
        <li>{s.cost === null ? s.costNote : `Cost: ${s.cost}`}</li>
        <li>{report.network}</li>
      </ul>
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
      <table className="measure-table">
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
