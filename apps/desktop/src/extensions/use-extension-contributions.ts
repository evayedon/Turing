import type {
  ExtensionContributions,
  ExtensionSnippet,
} from "@turing/contracts";
import { useEffect, useReducer, useState } from "react";
import { commandRegistry } from "../shell/command-registry";
import type { CommandId } from "../shell/commands";
import { extensions } from "./extensions-ipc";

const themeKey = "turing:extension-theme:v1";

function savedTheme() {
  try {
    return localStorage.getItem(themeKey) ?? "";
  } catch {
    return "";
  }
}

function saveTheme(id: string) {
  try {
    if (id) localStorage.setItem(themeKey, id);
    else localStorage.removeItem(themeKey);
  } catch {
    // Applying a theme does not require preferences storage.
  }
}

export function useExtensionContributions(native: boolean) {
  const [data, setData] = useState<ExtensionContributions>();
  const [selected, setSelected] = useState(savedTheme);
  const [generation, refresh] = useReducer((value: number) => value + 1, 0);
  const themes = (data?.themes ?? []).map(([extensionId, theme]) => ({
    ...theme,
    id: JSON.stringify([extensionId, theme.label]),
  }));
  const active = themes.find((theme) => theme.id === selected);

  useEffect(() => {
    if (!native) return;
    let current = true;
    void extensions.contributions().then(
      (result) => {
        if (current) setData(result);
      },
      () => {
        if (current) setData(undefined);
      },
    );
    return () => {
      current = false;
    };
  }, [native, generation]);

  useEffect(() => {
    if (data && selected && !active) saveTheme("");
  }, [active, data, selected]);

  const tokens = active?.tokens;
  useEffect(() => {
    if (!tokens) return;
    const root = document.documentElement;
    const keys = Object.keys(tokens);
    for (const key of keys) root.style.setProperty(key, tokens[key]);
    let current = true;
    void import("../editor/monaco-runtime")
      .then(({ defineWorkbenchMonacoTheme }) => {
        if (current) defineWorkbenchMonacoTheme(getComputedStyle(root));
      })
      .catch(() => {});
    return () => {
      current = false;
      for (const key of keys) root.style.removeProperty(key);
      void import("../editor/monaco-runtime")
        .then(({ defineWorkbenchMonacoTheme }) => {
          defineWorkbenchMonacoTheme(getComputedStyle(root));
        })
        .catch(() => {});
    };
  }, [tokens]);

  const snippets = data?.snippets;
  useEffect(() => {
    if (!snippets?.length) return;
    let current = true;
    const registered: { dispose: () => void }[] = [];
    void import("monaco-editor")
      .then(({ languages, Range }) => {
        if (!current) return;
        const grouped = new Map<string, ExtensionSnippet[]>();
        for (const snippet of snippets) {
          const language =
            snippet.language === "jsx"
              ? "javascript"
              : snippet.language === "tsx"
                ? "typescript"
                : snippet.language;
          const group = grouped.get(language) ?? [];
          group.push(snippet);
          grouped.set(language, group);
        }
        for (const [language, group] of grouped) {
          registered.push(
            languages.registerCompletionItemProvider(language, {
              provideCompletionItems(model, position) {
                const word = model.getWordUntilPosition(position);
                const range = new Range(
                  position.lineNumber,
                  word.startColumn,
                  position.lineNumber,
                  word.endColumn,
                );
                return {
                  suggestions: group.map((snippet) => ({
                    label: snippet.prefix,
                    kind: languages.CompletionItemKind.Snippet,
                    insertText: snippet.body.join("\n"),
                    insertTextRules:
                      languages.CompletionItemInsertTextRule.InsertAsSnippet,
                    detail: snippet.description ?? undefined,
                    range,
                  })),
                };
              },
            }),
          );
        }
      })
      .catch(() => {});
    return () => {
      current = false;
      for (const provider of registered) provider.dispose();
    };
  }, [snippets]);

  function selectTheme(id: string) {
    setSelected(id);
    saveTheme(id);
  }

  const paletteExtras = (data?.commands ?? []).flatMap(
    ([displayName, entry]) =>
      Object.hasOwn(commandRegistry, entry.command)
        ? [
            {
              label: `${displayName}: ${entry.title}`,
              command: entry.command as CommandId,
            },
          ]
        : [],
  );
  return {
    refresh,
    themes,
    theme: active?.id ?? "",
    selectTheme,
    paletteExtras,
  };
}
