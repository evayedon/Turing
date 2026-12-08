import type { ExtensionError } from "@turing/contracts";
import { expect, it } from "vitest";
import fixture from "../../../../packages/contracts/fixtures/ipc-contract.json";
import { languages } from "../editor/languages";
import { commandRegistry } from "../shell/command-registry";

it("binds extension fixture commands and languages to actual workbench features", () => {
  const languageIds = new Set(languages.map(({ id }) => id));
  for (const command of fixture.extensions.commands) {
    expect(Object.hasOwn(commandRegistry, command)).toBe(true);
  }
  for (const language of fixture.extensions.languages) {
    expect(languageIds.has(language)).toBe(true);
  }
  const errors = {
    INVALID_MANIFEST: true,
    UNSUPPORTED_VERSION: true,
    UNKNOWN_COMMAND: true,
    UNKNOWN_TOKEN: true,
    CONTRAST_TOO_LOW: true,
    INVALID_SOURCE: true,
    UNSAFE_ENTRY: true,
    TOO_LARGE: true,
    NOT_FOUND: true,
    APPROVAL_DECLINED: true,
    IO: true,
  } satisfies Record<ExtensionError, true>;
  expect([...fixture.extensions.errors].sort()).toEqual(
    Object.keys(errors).sort(),
  );
});
