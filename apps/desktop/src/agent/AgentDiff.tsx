import { useLayoutEffect, useRef } from "react";
import * as monaco from "monaco-editor";
import { languageFromName } from "../editor/languages";
import {
  defineWorkbenchMonacoTheme,
  workbenchMonacoTheme,
} from "../editor/monaco-runtime";

export default function AgentDiff({
  original,
  current,
  path,
}: {
  original: string | null;
  current: string | null;
  path: string;
}) {
  const host = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const element = host.current;
    if (!element) return;
    const language = languageFromName(path.split("/").at(-1) ?? path);
    const mode = language.monaco ?? language.id;
    const id = crypto.randomUUID();
    const uri = (side: string) =>
      monaco.Uri.from({
        scheme: "turing-agent-review",
        authority: id,
        path: `/${side}/${path}`,
      });
    defineWorkbenchMonacoTheme(getComputedStyle(element));
    const editor = monaco.editor.createDiffEditor(element, {
      readOnly: true,
      originalEditable: false,
      renderSideBySide: false,
      automaticLayout: true,
      theme: workbenchMonacoTheme,
      minimap: { enabled: false },
      scrollBeyondLastLine: false,
      originalAriaLabel: `Original ${path}`,
      modifiedAriaLabel: `Current ${path}`,
    });
    const before = monaco.editor.createModel(
      original ?? "",
      mode,
      uri("original"),
    );
    const after = monaco.editor.createModel(
      current ?? "",
      mode,
      uri("current"),
    );
    editor.setModel({ original: before, modified: after });
    return () => {
      editor.dispose();
      before.dispose();
      after.dispose();
    };
  }, [current, original, path]);

  return (
    <div className="agent-diff" ref={host} aria-label={`Diff for ${path}`} />
  );
}
