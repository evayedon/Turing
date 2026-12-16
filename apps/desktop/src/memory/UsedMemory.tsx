import { useCallback, useEffect, useRef, useState } from "react";
import { memoryChanged } from "./memory-events";
import { memory } from "./memory-ipc";

type Used = { briefVersion: number; lessonIds: string[] };

/** Collapsed disclosure of the memory a task used; lesson texts load on open. */
type Props = {
  workspaceId: string;
  used: Used;
  openLesson?: (id: string) => void;
};

export function UsedMemory({
  used,
  ...props
}: Omit<Props, "used"> & { used?: Used | null | undefined }) {
  // A workspace switch must discard both cached lessons and pending lookups.
  return used ? (
    <LessonDisclosure key={props.workspaceId} used={used} {...props} />
  ) : null;
}

function LessonDisclosure({ workspaceId, used, openLesson }: Props) {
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
      setFailed(false);
      if (open.current && used.lessonIds.length) load();
    };
    window.addEventListener(memoryChanged, changed);
    return () => window.removeEventListener(memoryChanged, changed);
  }, [load, used.lessonIds.length]);
  const count = used.lessonIds.length;
  return (
    <details
      className="used-memory"
      onToggle={(event) => {
        open.current = event.currentTarget.open;
        if (open.current && count > 0 && !texts) load();
      }}
    >
      <summary>
        Used memory: {count} {count === 1 ? "lesson" : "lessons"} · brief v
        {used.briefVersion}
      </summary>
      {failed && (
        <p role="alert">
          Couldn't load the lessons.{" "}
          <button type="button" onClick={load}>
            Try again
          </button>
        </p>
      )}
      {!failed && (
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
      )}
    </details>
  );
}
