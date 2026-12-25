// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { loadProjectAsk } from "./ask-history";

afterEach(() => localStorage.clear());

function saved(modelId: string) {
  localStorage.setItem(
    "turing:ask-project:v1:/p",
    JSON.stringify({ preferences: { conventions: "", modelId } }),
  );
  return loadProjectAsk("/p").preferences.modelId;
}

it("restores a saved cloud model and falls back for an unknown id", () => {
  expect(saved("openai-gpt-6-3-astra")).toBe("openai-gpt-6-3-astra");
  const fallback = loadProjectAsk(undefined).preferences.modelId;
  expect(saved("gpt-4")).toBe(fallback);
});
