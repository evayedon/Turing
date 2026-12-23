import type {
  MemoryExpected,
  MemoryExportPreview,
  MemoryLogEntry,
  MemoryView,
} from "@turing/contracts";
import { FolderPlus } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { loadLocalServer, loadProjectAsk } from "../ask/ask-history";
import { MemoryBrief } from "./MemoryBrief";
import { MemoryHistory } from "./MemoryHistory";
import { MemoryLessons } from "./MemoryLessons";
import { MemoryMeasure } from "./MemoryMeasure";
import { MemoryProposals } from "./MemoryProposals";
import { MemoryShare } from "./MemoryShare";
import { memoryErrorMessage } from "./memory-errors";
import { memoryChanged } from "./memory-events";
import { memory } from "./memory-ipc";
import "./memory-panel.css";

function destination(focus?: LessonFocus): Tab {
  return focus?.id === "proposals" ? "Proposals" : focus ? "Lessons" : "Brief";
}
const tabs = ["Brief", "Lessons", "Proposals", "History", "Measure"] as const;
type Tab = (typeof tabs)[number];

/**
 * Runs a write against the viewed memory and version; reports whether it succeeded.
 * `from` is required: the memory the edit, list or button was rendered for. If the
 * folder now uses another memory, nothing is sent.
 */
export type Act = (
  from: string | null,
  call: (expected: MemoryExpected) => Promise<MemoryView>,
  done?: string,
) => Promise<boolean>;

const switched =
  "This folder now uses a different memory. Unsaved edits were discarded.";

/** A new nonce is a new request, so re-selecting the same lesson refocuses it. */
export type LessonFocus = { id: string; nonce: number };

export function MemoryPanel({
  workspaceId,
  workspacePath,
  native,
  openFolder,
  focusLesson,
}: {
  workspaceId?: string;
  workspacePath?: string;
  native: boolean;
  openFolder?: () => void;
  focusLesson?: LessonFocus;
}) {
  if (!native)
    return (
      <p className="panel-message">
        Open Turing Desktop to use project memory.
      </p>
    );
  if (!workspaceId)
    return (
      <div className="panel-message">
        <p>Open a folder to use project memory.</p>
        {openFolder && (
          <button className="quiet-button" type="button" onClick={openFolder}>
            <FolderPlus size={14} aria-hidden="true" /> Open Folder…
          </button>
        )}
      </div>
    );
  return (
    <BoundMemory
      key={workspaceId}
      workspaceId={workspaceId}
      workspacePath={workspacePath}
      focusLesson={focusLesson}
    />
  );
}

function BoundMemory({
  workspaceId,
  workspacePath,
  focusLesson,
}: {
  workspaceId: string;
  workspacePath?: string;
  focusLesson?: LessonFocus;
}) {
  const id = useId();
  const [view, setView] = useState<MemoryView>();
  const latest = useRef<MemoryView>(undefined);
  const [active, setActive] = useState<Tab>(destination(focusLesson));
  // Measure stays mounted once opened, so a running measurement keeps its progress and Stop.
  const [measureSeen, setMeasureSeen] = useState(false);
  if (active === "Measure" && !measureSeen) setMeasureSeen(true);
  const [shownNonce, setShownNonce] = useState(focusLesson?.nonce);
  if (focusLesson?.nonce !== shownNonce) {
    setShownNonce(focusLesson?.nonce);
    if (focusLesson) setActive(destination(focusLesson));
  }
  const [history, setHistory] = useState<{
    memoryId: string | null;
    entries: MemoryLogEntry[];
  }>({ memoryId: null, entries: [] });
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const [imports, setImports] = useState<string[]>();
  const [preview, setPreview] = useState<MemoryExportPreview>();

  const show = useCallback((next: MemoryView) => {
    const before = latest.current?.memoryId;
    latest.current = next;
    setView(next);
    // Editors remount per memory, so drafts from the old one are gone.
    if (before && before !== next.memoryId) setStatus(switched);
  }, []);

  const reload = useCallback(
    () => memory.state(workspaceId).then(show),
    [workspaceId, show],
  );

  useEffect(() => {
    void reload().catch((error: unknown) =>
      setStatus(memoryErrorMessage(error) ?? ""),
    );
  }, [reload]);

  const memoryId = view?.memoryId ?? null;
  useEffect(() => {
    if (active !== "History" || view?.status !== "bound" || !memoryId) return;
    let current = true;
    // Entries are tagged only with the memory the request named.
    void memory.history(workspaceId, memoryId).then(
      (entries) => current && setHistory({ memoryId, entries }),
      (error: unknown) => {
        if (!current) return;
        if (error === "CONFLICT") {
          setHistory({ memoryId: null, entries: [] });
          void reload().catch(() => undefined);
        }
        setStatus(memoryErrorMessage(error) ?? "Couldn't load history.");
      },
    );
    return () => {
      current = false;
    };
  }, [active, workspaceId, view?.status, view?.version, memoryId, reload]);

  useEffect(() => {
    const refresh = () =>
      void reload().catch(() => setStatus("Could not refresh memory."));
    window.addEventListener("turing:learned", refresh);
    return () => window.removeEventListener("turing:learned", refresh);
  }, [reload]);
  const act: Act = async (from, call, done) => {
    if (from !== (latest.current?.memoryId ?? null)) {
      setStatus(switched);
      return false;
    }
    setBusy(true);
    setStatus("");
    try {
      show(
        await call({
          memoryId: latest.current?.memoryId ?? null,
          version: latest.current?.version ?? 0,
        }),
      );
      window.dispatchEvent(new Event(memoryChanged));
      setStatus(done ?? "");
      return true;
    } catch (error) {
      setStatus(memoryErrorMessage(error) ?? "");
      if (error === "CONFLICT") await reload().catch(() => undefined);
      return false;
    } finally {
      setBusy(false);
    }
  };

  async function scanImports() {
    setBusy(true);
    setStatus("");
    try {
      const files = await memory.importScan(workspaceId);
      setImports(files);
    } catch (error) {
      setStatus(memoryErrorMessage(error) ?? "");
    } finally {
      setBusy(false);
    }
  }

  async function showExport() {
    setStatus("");
    try {
      setPreview(await memory.exportPreview(workspaceId));
    } catch (error) {
      setStatus(memoryErrorMessage(error) ?? "");
    }
  }

  if (!view)
    return (
      <div className="memory-panel">
        <div role="status">{status}</div>
      </div>
    );

  if (view.status === "offer" && view.offer)
    return (
      <div className="memory-panel" aria-busy={busy}>
        <section
          className="memory-card"
          aria-label="Memory from another folder"
        >
          <p>
            This project has memory from another folder ({view.offer.lessons}{" "}
            lessons, last used{" "}
            {new Date(view.offer.lastUsed * 1000).toLocaleDateString()}).
          </p>
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() =>
                void act(
                  view.memoryId,
                  () => memory.attach(workspaceId, true),
                  "Memory in use.",
                )
              }
            >
              Use it
            </button>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() =>
                void act(
                  view.memoryId,
                  () => memory.attach(workspaceId, false),
                  "Started fresh.",
                )
              }
            >
              Start fresh
            </button>
          </div>
        </section>
        <div role="status">{status}</div>
      </div>
    );

  function draft() {
    const server = loadLocalServer();
    return act(
      view?.memoryId ?? null,
      () =>
        memory.draftBrief(
          workspaceId,
          loadProjectAsk(workspacePath).preferences.modelId,
          `http://${server.address}`,
          server.model || null,
        ),
      "Brief proposals are ready to review.",
    );
  }

  return (
    <div className="memory-panel" aria-busy={busy}>
      {view.status === "bound" && (
        <label className="learning-switch">
          <input
            type="checkbox"
            checked={view.learning !== false}
            disabled={busy}
            onChange={(event) => {
              const on = event.currentTarget.checked;
              void act(
                view.memoryId,
                (expected) => memory.learning(workspaceId, expected, on),
                on ? "Learning enabled." : "Learning paused.",
              );
            }}
          />
          <span>
            Learn from outcomes
            <small>
              Adjust lesson weights and draft proposals for review. Task
              evidence stays on this device unless you approve sharing.
            </small>
          </span>
        </label>
      )}
      {view.status === "bound" && view.taskHistoryFull && (
        <p className="memory-warning" role="note">
          Task history is full. New Agent outcomes are not being recorded,
          because lessons or proposals cite every stored task. Delete or edit
          lessons that cite old tasks, or dismiss proposals, to make room.
        </p>
      )}
      <div className="extensions-tabs" role="tablist" aria-label="Memory">
        {tabs.map((tab, index) => (
          <button
            key={tab}
            type="button"
            role="tab"
            id={`${id}-tab-${index}`}
            aria-selected={active === tab}
            aria-controls={`${id}-panel-${index}`}
            tabIndex={active === tab ? 0 : -1}
            onClick={() => setActive(tab)}
            onKeyDown={(event) => {
              const next =
                event.key === "Home"
                  ? 0
                  : event.key === "End"
                    ? tabs.length - 1
                    : event.key === "ArrowLeft"
                      ? (index + tabs.length - 1) % tabs.length
                      : event.key === "ArrowRight"
                        ? (index + 1) % tabs.length
                        : undefined;
              if (next === undefined) return;
              event.preventDefault();
              setActive(tabs[next]);
              document.getElementById(`${id}-tab-${next}`)?.focus();
            }}
          >
            {tab}
            {tab === "Proposals" && view.proposals.length > 0
              ? ` (${view.proposals.length})`
              : ""}
          </button>
        ))}
      </div>
      {tabs.map((tab, index) => (
        <section
          key={`${tab}-${memoryId ?? "none"}`}
          role="tabpanel"
          id={`${id}-panel-${index}`}
          aria-labelledby={`${id}-tab-${index}`}
          hidden={active !== tab}
        >
          {(active === tab || (tab === "Measure" && measureSeen)) &&
            (tab === "Brief" ? (
              <MemoryBrief
                view={view}
                workspaceId={workspaceId}
                act={act}
                busy={busy}
                onDraft={() =>
                  void draft().then((ok) => ok && setActive("Proposals"))
                }
              />
            ) : tab === "Lessons" ? (
              <MemoryLessons
                view={view}
                workspaceId={workspaceId}
                act={act}
                focusLesson={focusLesson}
              />
            ) : tab === "Proposals" ? (
              <MemoryProposals
                view={view}
                workspaceId={workspaceId}
                act={act}
              />
            ) : tab === "Measure" ? (
              <MemoryMeasure workspaceId={workspaceId} />
            ) : (
              <MemoryHistory
                view={view}
                // Entries of another memory are never shown or restored from.
                entries={history.memoryId === memoryId ? history.entries : []}
                memoryId={history.memoryId}
                workspaceId={workspaceId}
                act={act}
              />
            ))}
        </section>
      ))}
      <div role="status">{status}</div>
      {preview !== undefined && (
        <section className="memory-card" aria-label="Export preview">
          <pre className="memory-preview">{preview.text}</pre>
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() =>
                void act(
                  preview.memoryId,
                  () =>
                    memory
                      .exportToAgents(workspaceId, preview)
                      .catch((error: unknown) => {
                        // Close at once; the reload that follows may fail.
                        if (error === "CONFLICT") setPreview(undefined);
                        throw error;
                      }),
                  "Exported to AGENTS.md.",
                ).then((ok) => {
                  // A conflict reloads the view; the preview is then stale.
                  if (ok || latest.current?.version !== preview.version)
                    setPreview(undefined);
                })
              }
            >
              Export
            </button>
            <button
              className="quiet-button"
              type="button"
              onClick={() => setPreview(undefined)}
            >
              Cancel export
            </button>
          </div>
        </section>
      )}
      {view.status === "bound" && (
        <MemoryShare
          key={memoryId ?? "none"}
          view={view}
          workspaceId={workspaceId}
          act={act}
          busy={busy}
        />
      )}
      {imports && (
        <section className="memory-card" aria-label="Import from">
          <ul className="memory-list">
            {imports.map((file) => (
              <li key={file}>
                <button
                  className="quiet-button"
                  type="button"
                  onClick={() => {
                    setImports(undefined);
                    void act(
                      view.memoryId,
                      (expected) =>
                        memory.importFile(workspaceId, expected, file),
                      "Import proposals are ready to review.",
                    );
                  }}
                >
                  {file}
                </button>
              </li>
            ))}
            <li>
              <button
                className="quiet-button"
                type="button"
                onClick={() => {
                  setImports(undefined);
                  void act(
                    view.memoryId,
                    (expected) => memory.importPick(workspaceId, expected),
                    "Import proposals are ready to review.",
                  );
                }}
              >
                Choose a file…
              </button>
            </li>
          </ul>
        </section>
      )}
      <div className="memory-actions memory-footer">
        {view.status === "bound" && (
          <>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() => void scanImports()}
            >
              Import…
            </button>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() => void showExport()}
            >
              Export to AGENTS.md…
            </button>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() => void draft()}
            >
              Draft brief with AI
            </button>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() =>
                void act(
                  view.memoryId,
                  () => memory.clear(workspaceId),
                  "Memory cleared.",
                )
              }
            >
              Clear all memory…
            </button>
          </>
        )}
      </div>
    </div>
  );
}
