import type {
  BriefSection,
  MemoryView,
  SensitiveKind,
  SharePreview,
  ShareSelection,
} from "@turing/contracts";
import { useId, useRef, useState } from "react";
import { briefSections } from "./MemoryBrief";
import type { Act } from "./MemoryPanel";
import { memory } from "./memory-ipc";

const kindWords: Record<SensitiveKind, string> = {
  credential: "Credential",
  path: "Absolute path",
  email: "Email",
  host: "Hostname",
  ip: "IP address",
  privateTerm: "Private term",
};

/** Trimmed, non-empty lines: the list Save would send. */
const termList = (text: string) =>
  text
    .split("\n")
    .map((term) => term.trim())
    .filter(Boolean);

/** A flag's `section:<name>` or `lesson:<id>` item, as the developer knows it. */
function place(item: string, view: MemoryView): string {
  const at = item.indexOf(":");
  const name = item.slice(at + 1);
  if (item.slice(0, at) === "section")
    return briefSections.find(([s]) => s === name)?.[1] ?? name;
  const lesson = view.lessons.find((l) => l.id === name);
  if (!lesson) return "a lesson";
  const text =
    lesson.text.length > 60 ? `${lesson.text.slice(0, 60)}…` : lesson.text;
  const kind = lesson.kind.charAt(0).toUpperCase() + lesson.kind.slice(1);
  return `${kind} lesson "${text}"`;
}

/** Opt-in team sharing: choose items, review the exact file text and every flag, then share. */
export function MemoryShare({
  view,
  workspaceId,
  act,
  busy,
}: {
  view: MemoryView;
  workspaceId: string;
  act: Act;
  busy: boolean;
}) {
  const id = useId();
  // Undefined while the developer has not edited, so saved terms changed elsewhere show.
  const [draft, setDraft] = useState<string>();
  const saved = view.privateTerms.join("\n");
  const terms = draft ?? saved;
  const unsaved = termList(terms).join("\n") !== termList(saved).join("\n");
  const [sections, setSections] = useState<Set<BriefSection>>(new Set());
  const [lessons, setLessons] = useState<Set<string>>(new Set());
  const [shown, setShown] = useState<{
    preview: SharePreview;
    selection: ShareSelection;
  }>();
  const preview = shown?.preview;
  // Bumped on every reset, so a late preview response for an older selection is dropped.
  const request = useRef(0);
  const [kept, setKept] = useState<Set<string>>(new Set());
  const [note, setNote] = useState("");

  const choices = briefSections.filter(([s]) => view.brief.sections[s]?.trim());
  const active = view.lessons.filter((lesson) => lesson.status === "active");
  const selection = (): ShareSelection => ({
    sections: choices.map(([s]) => s).filter((s) => sections.has(s)),
    lessons: active.map((l) => l.id).filter((l) => lessons.has(l)),
  });
  const reset = () => {
    request.current += 1;
    setShown(undefined);
    setKept(new Set());
    setNote("");
  };
  const toggle = <T,>(set: Set<T>, value: T, on: boolean) => {
    const next = new Set(set);
    if (on) next.add(value);
    else next.delete(value);
    return next;
  };

  async function showPreview() {
    reset();
    const mine = request.current;
    const chosen = selection();
    try {
      const result = await memory.sharePreview(workspaceId, chosen);
      if (request.current === mine)
        setShown({ preview: result, selection: chosen });
    } catch (error) {
      if (request.current !== mine) return;
      setNote(
        error === "CONFLICT" || error === "NOT_FOUND"
          ? "Memory changed; preview again."
          : "Couldn't preview the shared file.",
      );
    }
  }

  async function share(current: {
    preview: SharePreview;
    selection: ShareSelection;
  }) {
    let failure: unknown;
    const ok = await act(
      current.preview.memoryId,
      () =>
        memory
          .share(workspaceId, current.preview, current.selection, [...kept])
          .catch((error: unknown) => {
            failure = error;
            throw error;
          }),
      "Shared with team.",
    );
    if (ok) return reset();
    if (failure === "APPROVAL_DECLINED") setNote("Share cancelled.");
    else if (failure === "CONFLICT" || failure === "NOT_FOUND") {
      reset();
      setNote("Memory changed; preview again.");
    }
  }

  return (
    <section className="memory-card" aria-label="Team sharing">
      <label className="learning-switch">
        <input
          type="checkbox"
          checked={view.sharing}
          disabled={busy}
          onChange={(event) => {
            const on = event.currentTarget.checked;
            reset();
            void act(
              view.memoryId,
              (expected) => memory.sharing(workspaceId, expected, on),
              on ? "Team sharing on." : "Team sharing off.",
            );
          }}
        />
        <span>
          Share with team
          <small>Off by default. Turing never commits the shared file.</small>
        </span>
      </label>
      {view.sharing && (
        <>
          <label htmlFor={`${id}-terms`}>Private terms (one per line)</label>
          <textarea
            id={`${id}-terms`}
            rows={3}
            value={terms}
            aria-describedby={unsaved ? `${id}-unsaved` : undefined}
            onChange={(event) => {
              reset();
              setDraft(event.currentTarget.value);
            }}
          />
          {unsaved && (
            <p id={`${id}-unsaved`} className="memory-muted">
              Save private terms before previewing.
            </p>
          )}
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() => {
                reset();
                const sent = terms;
                void act(
                  view.memoryId,
                  (expected) =>
                    memory.privateTerms(workspaceId, expected, termList(sent)),
                  "Private terms saved.",
                ).then((ok) => {
                  // Show the saved list, unless the developer kept typing.
                  if (ok) setDraft((now) => (now === sent ? undefined : now));
                });
              }}
            >
              Save private terms
            </button>
          </div>
          <fieldset>
            <legend>Choose what to share</legend>
            {choices.map(([section, label]) => (
              <label key={section}>
                <input
                  type="checkbox"
                  checked={sections.has(section)}
                  onChange={(event) => {
                    reset();
                    setSections(
                      toggle(sections, section, event.currentTarget.checked),
                    );
                  }}
                />{" "}
                {label}
              </label>
            ))}
            {active.map((lesson) => (
              <label key={lesson.id}>
                <input
                  type="checkbox"
                  checked={lessons.has(lesson.id)}
                  onChange={(event) => {
                    reset();
                    setLessons(
                      toggle(lessons, lesson.id, event.currentTarget.checked),
                    );
                  }}
                />{" "}
                {`Lesson: ${lesson.text}`}
              </label>
            ))}
          </fieldset>
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy || unsaved || sections.size + lessons.size === 0}
              onClick={() => void showPreview()}
            >
              Preview…
            </button>
          </div>
        </>
      )}
      {preview && (
        <>
          <pre
            className="memory-preview"
            tabIndex={0}
            aria-label="Exact file content"
          >
            {preview.text}
          </pre>
          {preview.flags.length > 0 && (
            <>
              <ul className="memory-list" aria-label="Flagged text">
                {preview.flags.map((flag) => (
                  <li key={flag.key}>
                    <label>
                      <input
                        type="checkbox"
                        checked={kept.has(flag.key)}
                        onChange={(event) =>
                          setKept(
                            toggle(kept, flag.key, event.currentTarget.checked),
                          )
                        }
                      />{" "}
                      {`Keep: ${kindWords[flag.kind]} "${flag.matched}" in ${place(flag.item, view)}`}
                    </label>
                  </li>
                ))}
              </ul>
              <p className="memory-muted">
                Keep each flag, or deselect or edit the item and preview again.
              </p>
            </>
          )}
          <div className="memory-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={
                busy ||
                unsaved ||
                preview.flags.some((flag) => !kept.has(flag.key))
              }
              onClick={() => void share(shown)}
            >
              Share…
            </button>
            <button className="quiet-button" type="button" onClick={reset}>
              Cancel share
            </button>
          </div>
        </>
      )}
      {note && <p role="status">{note}</p>}
    </section>
  );
}
