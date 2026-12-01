import { useEffect, useState } from "react";
import {
  clampSize,
  fitColumns,
  loadSizes,
  initialSizes,
  minimumSizes,
  resizeOvershoot,
  storeSizes,
} from "./pane-layout";
import type { Pane } from "./pane-layout";

function shouldClose(pane: Pane, value: number) {
  return value < minimumSizes[pane] - resizeOvershoot;
}

export function usePaneLayout(left: boolean, right: boolean, bottom: boolean) {
  const [expandedSide, setExpandedSide] = useState<Exclude<
    Pane,
    "terminal"
  > | null>(null);
  const [expandedDock, setExpandedDock] = useState(false);
  const [sizes, setSizes] = useState(loadSizes);
  const [preview, setPreview] = useState<{ pane: Pane; value: number } | null>(
    null,
  );
  const open = { sidebar: left, assistant: right, terminal: bottom };
  if (expandedSide && !open[expandedSide]) setExpandedSide(null);
  if (expandedDock && !bottom) setExpandedDock(false);
  if (preview && !open[preview.pane]) setPreview(null);

  const [viewport, setViewport] = useState(() => ({
    width: window.innerWidth,
    height: window.innerHeight,
  }));
  useEffect(() => {
    function resize() {
      setViewport({ width: window.innerWidth, height: window.innerHeight });
    }
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, []);
  useEffect(() => storeSizes(sizes), [sizes]);

  const fitted = fitColumns(viewport.width, sizes, left, right);
  const horizontalBudget =
    viewport.width - 46 - 260 - (Number(left) + Number(right)) * 6;
  const limits = {
    sidebar: Math.max(
      minimumSizes.sidebar,
      horizontalBudget - fitted.assistant,
    ),
    assistant: Math.max(
      minimumSizes.assistant,
      horizontalBudget - fitted.sidebar,
    ),
    terminal: Math.max(minimumSizes.terminal, viewport.height - 122),
  };
  const visible = {
    ...fitted,
    terminal: clampSize(
      "terminal",
      preview?.pane === "terminal" ? preview.value : sizes.terminal,
      limits.terminal,
    ),
  };
  const previewExpanded =
    preview && preview.value >= limits[preview.pane] + resizeOvershoot;
  const requestedSide =
    preview && preview.pane !== "terminal"
      ? previewExpanded
        ? preview.pane
        : null
      : expandedSide;
  const side = viewport.width > 615 ? requestedSide : null;
  const dock = preview?.pane === "terminal" ? !!previewExpanded : expandedDock;

  if (preview?.pane === "sidebar" || preview?.pane === "assistant") {
    visible[preview.pane] = clampSize(
      preview.pane,
      preview.value,
      limits[preview.pane],
    );
  }
  return {
    visible,
    collapsing:
      preview && shouldClose(preview.pane, preview.value) ? preview.pane : null,
    side,
    dock,
    toggleExpanded: (pane: Pane) => {
      if (pane === "terminal") setExpandedDock(!expandedDock);
      else setExpandedSide(expandedSide === pane ? null : pane);
    },
    resetSizes: () => {
      setPreview(null);
      setSizes(initialSizes);
      setExpandedSide(null);
      setExpandedDock(false);
    },
    splitter: (pane: Pane, close: () => void) => ({
      pane,
      value: visible[pane],
      max: limits[pane] + resizeOvershoot,
      expanded: pane === "terminal" ? dock : side === pane,
      onCancel: () => setPreview(null),
      onChange: (value: number) => setPreview({ pane, value }),
      onCommit: (value: number) => {
        setPreview(null);
        const maximize = value >= limits[pane] + resizeOvershoot;
        if (pane === "terminal") setExpandedDock(maximize);
        else setExpandedSide(maximize ? pane : null);
        if (shouldClose(pane, value)) {
          close();
          return;
        }
        if (maximize) return;
        setSizes((previous) => ({
          ...previous,
          ...(pane === "sidebar" && right
            ? { assistant: fitted.assistant }
            : {}),
          ...(pane === "assistant" && left ? { sidebar: fitted.sidebar } : {}),
          [pane]: clampSize(pane, value, limits[pane]),
        }));
      },
    }),
  };
}
