import { useRef } from "react";
import { minimumSizes } from "./pane-layout";
import type { Pane } from "./pane-layout";

export function Splitter({
  pane,
  value,
  max,
  expanded,
  onCancel,
  onChange,
  onCommit,
}: {
  pane: Pane;
  value: number;
  max: number;
  expanded: boolean;
  onCancel: () => void;
  onChange: (value: number) => void;
  onCommit: (value: number) => void;
}) {
  const drag = useRef<{
    id: number;
    start: number;
    size: number;
    latest: number;
  } | null>(null);
  const horizontal = pane === "terminal";
  const direction = pane === "sidebar" ? 1 : -1;
  const label = {
    sidebar: "Resize sidebar",
    assistant: "Resize AI panel",
    terminal: "Resize bottom panel",
  }[pane];

  function finish(pointerId: number, cancelled = false) {
    if (drag.current?.id !== pointerId) return;
    const next = drag.current.latest;
    drag.current = null;
    if (cancelled) onCancel();
    else onCommit(next);
  }

  return (
    <div
      className={`splitter splitter-${pane}`}
      role="separator"
      tabIndex={0}
      aria-label={label}
      aria-orientation={horizontal ? "horizontal" : "vertical"}
      aria-valuemin={0}
      aria-valuemax={Math.max(minimumSizes[pane], max)}
      aria-valuenow={expanded ? max : value}
      aria-valuetext={expanded ? "Expanded" : undefined}
      title={`${label} · Drag or use arrow keys · Home closes · End expands`}
      onKeyDown={(event) => {
        const keys = horizontal
          ? ["ArrowUp", "ArrowDown"]
          : ["ArrowLeft", "ArrowRight"];
        const step = event.shiftKey ? 32 : 8;
        const next =
          event.key === "Home"
            ? 0
            : event.key === "End"
              ? max
              : event.key === keys[0]
                ? (expanded ? max : value) - step * direction
                : event.key === keys[1]
                  ? (expanded ? max : value) + step * direction
                  : undefined;
        if (next === undefined) return;
        event.preventDefault();
        const shrinkingAtMinimum =
          value === minimumSizes[pane] && !expanded && next < value;
        onCommit(shrinkingAtMinimum ? 0 : Math.min(max, next));
      }}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        event.preventDefault();
        event.currentTarget.focus();
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = {
          id: event.pointerId,
          start: horizontal ? event.clientY : event.clientX,
          size: expanded ? max : value,
          latest: expanded ? max : value,
        };
      }}
      onPointerMove={(event) => {
        const current = drag.current;
        if (!current || current.id !== event.pointerId) return;
        current.latest = Math.min(
          max,
          current.size +
            ((horizontal ? event.clientY : event.clientX) - current.start) *
              direction,
        );
        onChange(current.latest);
      }}
      onPointerUp={(event) => finish(event.pointerId)}
      onPointerCancel={(event) => finish(event.pointerId, true)}
      onLostPointerCapture={(event) => finish(event.pointerId, true)}
    />
  );
}
