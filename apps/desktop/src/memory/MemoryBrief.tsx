import type { BriefSection, MemoryView } from "@turing/contracts";
import { useId, useState } from "react";
import { memory } from "./memory-ipc";
import type { Act } from "./MemoryPanel";

export const briefSections: [BriefSection, string][] = [
  ["purpose", "Purpose"],
  ["structure", "Structure"],
  ["decisions", "Decisions"],
  ["invariants", "Invariants"],
  ["conventions", "Conventions"],
];

export function MemoryBrief({
  view,
  workspaceId,
  act,
  onDraft,
  busy = false,
}: {
  view: MemoryView;
  workspaceId: string;
  act: Act;
  /** Asks the model for brief proposals; offered while the brief is empty. */
  onDraft?: () => void;
  busy?: boolean;
}) {
  const id = useId();
  const [drafts, setDrafts] = useState<Partial<Record<BriefSection, string>>>(
    {},
  );
  const empty = briefSections.every(
    ([section]) => !(view.brief.sections[section] ?? "").trim(),
  );
  return (
    <div className="memory-list">
      {empty && onDraft && (
        <div className="memory-card">
          <strong>Your brief is empty</strong>
          <p className="memory-muted">
            Turing can draft every section from your project files. Each draft
            arrives as a proposal you review before it is saved.
          </p>
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={onDraft}
            >
              Draft brief with AI
            </button>
          </div>
        </div>
      )}
      {briefSections.map(([section, label]) => {
        const saved = view.brief.sections[section] ?? "";
        const text = drafts[section] ?? saved;
        return (
          <div key={section} className="memory-card">
            <label htmlFor={`${id}-${section}`}>{label}</label>
            <textarea
              id={`${id}-${section}`}
              rows={3}
              value={text}
              onChange={(event) =>
                setDrafts({ ...drafts, [section]: event.target.value })
              }
            />
            <div className="memory-actions">
              <button
                className="quiet-button"
                type="button"
                disabled={text === saved}
                aria-label={`Save ${label}`}
                onClick={() =>
                  void act(
                    view.memoryId,
                    (expected) =>
                      memory.saveBrief(workspaceId, expected, {
                        sections: { ...view.brief.sections, [section]: text },
                      }),
                    `${label} saved.`,
                  ).then((ok) => {
                    if (ok)
                      setDrafts((current) => ({
                        ...current,
                        [section]: undefined,
                      }));
                  })
                }
              >
                Save
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
}
