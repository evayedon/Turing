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
}: {
  view: MemoryView;
  workspaceId: string;
  act: Act;
}) {
  const id = useId();
  const [drafts, setDrafts] = useState<Partial<Record<BriefSection, string>>>(
    {},
  );
  return (
    <div className="memory-list">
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
