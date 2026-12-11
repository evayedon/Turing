import type { MemoryLogEntry, MemoryView } from "@turing/contracts";
import { memory } from "./memory-ipc";
import type { Act } from "./MemoryPanel";

const date = (seconds: number) => new Date(seconds * 1000).toLocaleString();

export function MemoryHistory({
  view,
  entries,
  workspaceId,
  act,
}: {
  view: MemoryView;
  entries: MemoryLogEntry[];
  workspaceId: string;
  act: Act;
}) {
  const oldest = entries.reduce<MemoryLogEntry | undefined>(
    (first, entry) => (!first || entry.version < first.version ? entry : first),
    undefined,
  );
  const restore = (version: number) =>
    void act(
      (expected) => memory.restore(workspaceId, expected, version),
      `Restored version ${version}.`,
    );
  return (
    <div className="memory-list">
      {view.historyFrom !== null && oldest && (
        <p className="memory-muted">History kept since {date(oldest.at)}</p>
      )}
      {entries.length === 0 && <p className="memory-muted">No history yet.</p>}
      <ul className="memory-list" aria-label="History">
        {[...entries]
          .sort((a, b) => b.version - a.version)
          .map((entry) => (
            <li key={entry.version} className="memory-card">
              <strong>
                Version {entry.version} · {entry.actor}
              </strong>
              <p className="memory-muted">
                {typeof entry.target === "string" ? entry.target : "lesson"} ·{" "}
                {date(entry.at)}
              </p>
              <div className="memory-actions">
                <button
                  className="quiet-button"
                  type="button"
                  aria-label={`Restore version ${entry.version}`}
                  onClick={() =>
                    void act(
                      (expected) =>
                        memory.restore(workspaceId, expected, entry.version),
                      `Restored version ${entry.version}.`,
                    )
                  }
                >
                  Restore this version
                </button>
              </div>
            </li>
          ))}
        {view.historyFrom !== null && (
          <li className="memory-card">
            <strong>Version {view.historyFrom}</strong>
            <div className="memory-actions">
              <button
                className="quiet-button"
                type="button"
                onClick={() => restore(view.historyFrom as number)}
              >
                Restore version {view.historyFrom}
              </button>
            </div>
          </li>
        )}
      </ul>
    </div>
  );
}
