import { CheckEditor } from "./CheckEditor";
import { Evidence } from "./Evidence";
import type {
  Lesson,
  LessonKind,
  LessonStatus,
  MemoryView,
} from "@turing/contracts";
import { useEffect, useId, useRef, useState } from "react";
import { memory } from "./memory-ipc";
import type { Act, LessonFocus } from "./MemoryPanel";

const kinds: LessonKind[] = ["rule", "fact", "correction", "check"];
const statuses: LessonStatus[] = ["active", "demoted", "archived"];
const list = (value: string) =>
  value
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);

export function MemoryLessons({
  view,
  workspaceId,
  act,
  focusLesson,
}: {
  view: MemoryView;
  workspaceId: string;
  act: Act;
  focusLesson?: LessonFocus;
}) {
  const [kind, setKind] = useState("");
  const [status, setStatus] = useState("");
  const [seen, setSeen] = useState(focusLesson?.nonce);
  if (focusLesson?.nonce !== seen) {
    setSeen(focusLesson?.nonce);
    // Filters must not hide the lesson being focused.
    setKind("");
    setStatus("");
  }
  const shown = view.lessons.filter(
    (lesson) =>
      (!kind || lesson.kind === kind) && (!status || lesson.status === status),
  );
  return (
    <div className="memory-list">
      <div className="memory-actions">
        <label>
          Kind
          <select
            value={kind}
            onChange={(event) => setKind(event.target.value)}
          >
            <option value="">All</option>
            {kinds.map((value) => (
              <option key={value}>{value}</option>
            ))}
          </select>
        </label>
        <label>
          Status
          <select
            value={status}
            onChange={(event) => setStatus(event.target.value)}
          >
            <option value="">All</option>
            {statuses.map((value) => (
              <option key={value}>{value}</option>
            ))}
          </select>
        </label>
      </div>
      {shown.length === 0 && <p className="memory-muted">No lessons.</p>}
      {shown.map((lesson) => (
        <LessonRow
          key={`${lesson.id}:${lesson.updated}`}
          lesson={lesson}
          workspaceId={workspaceId}
          memoryId={view.memoryId}
          act={act}
          focusNonce={
            lesson.id === focusLesson?.id ? focusLesson.nonce : undefined
          }
        />
      ))}
    </div>
  );
}

function LessonRow({
  lesson,
  workspaceId,
  memoryId,
  act,
  focusNonce,
}: {
  lesson: Lesson;
  workspaceId: string;
  /** The memory this row was rendered for; every write names it. */
  memoryId: string | null;
  act: Act;
  focusNonce?: number;
}) {
  const id = useId();
  const field = useRef<HTMLTextAreaElement>(null);
  const [command, setCommand] = useState(lesson.command?.join("\n") ?? "");
  const [check, setCheck] = useState(lesson.kind === "check");
  const [text, setText] = useState(lesson.text);
  const [paths, setPaths] = useState(lesson.scope.paths.join(", "));
  const [symbols, setSymbols] = useState(lesson.scope.symbols.join(", "));
  useEffect(() => {
    if (focusNonce !== undefined) field.current?.focus();
  }, [focusNonce]);
  const save = (next: Lesson, done: string) =>
    void act(
      memoryId,
      (expected) => memory.saveLesson(workspaceId, expected, next),
      done,
    );
  return (
    <div
      className="memory-card"
      aria-label={`Lesson ${lesson.kind}`}
      role="group"
    >
      <p className="memory-muted">
        {lesson.kind} · {lesson.status} · Weight {lesson.weight}
        {lesson.source === "shared" && <span> · Shared file</span>}
        {lesson.status === "demoted" && lesson.weight <= -2 && (
          <span> · Hidden after repeated corrections</span>
        )}
      </p>
      {lesson.status === "demoted" && (
        <button
          className="quiet-button"
          type="button"
          onClick={() =>
            save({ ...lesson, status: "active", weight: 0 }, "Lesson restored.")
          }
        >
          Restore lesson
        </button>
      )}
      {lesson.evidence.map((ref) => (
        <Evidence key={ref} workspaceId={workspaceId} id={ref} />
      ))}
      <label htmlFor={`${id}-text`}>Lesson text</label>
      <textarea
        id={`${id}-text`}
        ref={field}
        rows={2}
        value={text}
        onChange={(event) => setText(event.target.value)}
      />
      <label htmlFor={`${id}-paths`}>Paths (comma separated)</label>
      <input
        id={`${id}-paths`}
        value={paths}
        onChange={(event) => setPaths(event.target.value)}
      />
      <label htmlFor={`${id}-symbols`}>Symbols (comma separated)</label>
      <input
        id={`${id}-symbols`}
        value={symbols}
        onChange={(event) => setSymbols(event.target.value)}
      />
      <label>
        <input
          type="checkbox"
          checked={check}
          onChange={(e) => setCheck(e.currentTarget.checked)}
        />{" "}
        Suggest a verification check
      </label>
      {check && <CheckEditor value={command} onChange={setCommand} />}
      <div className="memory-actions">
        <button
          disabled={check && !command.trim()}
          className="quiet-button"
          type="button"
          onClick={() =>
            save(
              {
                ...lesson,
                kind: check
                  ? "check"
                  : lesson.kind === "check"
                    ? "rule"
                    : lesson.kind,
                command: check ? command.split("\n") : undefined,
                text,
                scope: { paths: list(paths), symbols: list(symbols) },
              },
              "Lesson saved.",
            )
          }
        >
          Save lesson
        </button>
        <button
          className="quiet-button"
          type="button"
          onClick={() =>
            save(
              {
                ...lesson,
                status: lesson.status === "archived" ? "active" : "archived",
              },
              lesson.status === "archived"
                ? "Lesson restored."
                : "Lesson archived.",
            )
          }
        >
          {lesson.status === "archived" ? "Restore" : "Archive"}
        </button>
        <button
          className="quiet-button"
          type="button"
          onClick={() =>
            void act(
              memoryId,
              (expected) =>
                memory.deleteLesson(workspaceId, expected, lesson.id),
              "Lesson deleted.",
            )
          }
        >
          Delete
        </button>
      </div>
    </div>
  );
}
