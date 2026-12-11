import { useCallback, useEffect, useRef, useState } from "react";
import { memoryChanged } from "./memory-events";
import { memory } from "./memory-ipc";

type Used = { briefVersion: number; lessonIds: string[] };

/** Collapsed disclosure of the memory a task used; lesson texts load on open. */
export function UsedMemory({
  workspaceId,
  used,
  openLesson,
}: {
  workspaceId: string;
  used: Used | null | undefined;
  openLesson?: (id: string) => void;
}) {
  const [texts, setTexts] = useState<Map<string, string>>();
  const [failed, setFailed] = useState(false);
  const open = useRef(false);
  const generation = useRef(0);
  const load = useCallback(() => {
    const mine = ++generation.current;
    setFailed(false);
    memory.state(workspaceId).then(
      (view) => {
        if (mine === generation.current)
          setTexts(new Map(view.lessons.map((l) => [l.id, l.text])));
      },
      () => {
        if (mine === generation.current) setFailed(true);
      },
    );
  }, [workspaceId]);
  useEffect(() => {
    // A memory write makes cached text stale; drop it and refetch if shown.
    const changed = () => {
      generation.current++;
      setTexts(undefined);
      if (open.current) load();
    };
    window.addEventListener(memoryChanged, changed);
    return () => window.removeEventListener(memoryChanged, changed);
  }, [load]);
  if (!used) return null;
  const count = used.lessonIds.length;
  return (
    <details
      className="used-memory"
      onToggle={(event) => {
        open.current = event.currentTarget.open;
        if (open.current && !texts) load();
      }}
    >
      <summary>
        Used memory: {count} {count === 1 ? "lesson" : "lessons"} · brief v
        {used.briefVersion}
      </summary>
      {failed && <p role="alert">Couldn't load the lessons. Try again.</p>}
      <ul>
        {used.lessonIds.map((id) => {
          const text = texts?.get(id);
          if (!texts) return <li key={id}>Loading…</li>;
          return (
            <li key={id}>
              {text === undefined ? (
                "(lesson removed)"
              ) : (
                <button
                  type="button"
                  disabled={!openLesson}
                  onClick={() => openLesson?.(id)}
                >
                  {text}
                </button>
              )}
            </li>
          );
        })}
      </ul>
    </details>
  );
}
