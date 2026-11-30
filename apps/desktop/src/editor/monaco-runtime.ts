import * as monaco from "monaco-editor";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import CssWorker from "monaco-editor/language/css/css.worker?worker";
import HtmlWorker from "monaco-editor/language/html/html.worker?worker";
import JsonWorker from "monaco-editor/language/json/json.worker?worker";
import TypeScriptWorker from "monaco-editor/language/typescript/ts.worker?worker";

const environment = {
  getWorker(_moduleId: string, language: string) {
    switch (language) {
      case "json":
        return new JsonWorker();
      case "css":
      case "scss":
      case "less":
        return new CssWorker();
      case "html":
      case "handlebars":
      case "razor":
        return new HtmlWorker();
      case "typescript":
      case "javascript":
        return new TypeScriptWorker();
      default:
        return new EditorWorker();
    }
  },
};
Object.assign(globalThis, { MonacoEnvironment: environment });

export const workbenchMonacoTheme = "turing-nebula";

export function defineWorkbenchMonacoTheme(colors: CSSStyleDeclaration) {
  monaco.editor.defineTheme(workbenchMonacoTheme, {
    base: "vs-dark",
    inherit: true,
    rules: [],
    colors: {
      "editorHoverWidget.background": colors
        .getPropertyValue("--nebula-panel")
        .trim(),
      "editorHoverWidget.foreground": colors
        .getPropertyValue("--nebula-text")
        .trim(),
      "editorHoverWidget.border": colors
        .getPropertyValue("--nebula-border")
        .trim(),
      "editorSuggestWidget.background": colors
        .getPropertyValue("--nebula-panel")
        .trim(),
      "editorSuggestWidget.foreground": colors
        .getPropertyValue("--nebula-text")
        .trim(),
      "editorSuggestWidget.border": colors
        .getPropertyValue("--nebula-border")
        .trim(),
      "editor.background": colors.getPropertyValue("--nebula-canvas").trim(),
      "editor.foreground": colors.getPropertyValue("--nebula-text").trim(),
      "editorLineNumber.foreground": colors
        .getPropertyValue("--nebula-muted")
        .trim(),
      "editorCursor.foreground": colors
        .getPropertyValue("--nebula-accent")
        .trim(),
      "editor.lineHighlightBackground": colors
        .getPropertyValue("--nebula-panel")
        .trim(),
      "editorLineNumber.activeForeground": colors
        .getPropertyValue("--nebula-cyan")
        .trim(),
      "editor.selectionBackground": colors
        .getPropertyValue("--nebula-active")
        .trim(),
    },
  });
}
