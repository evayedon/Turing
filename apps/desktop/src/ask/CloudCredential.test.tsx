// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { CloudCredential } from "./CloudCredential";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
  Channel: class {},
}));

afterEach(cleanup);

it("saves and removes a key for its own provider only", async () => {
  vi.mocked(invoke).mockReset().mockResolvedValue(false);
  const onStatus = vi.fn();
  render(
    <CloudCredential
      provider="anthropic"
      disabled={false}
      onStatus={onStatus}
    />,
  );
  const user = userEvent.setup();
  expect(await screen.findByLabelText("Anthropic API key")).toBeTruthy();
  expect(invoke).toHaveBeenCalledWith("ask_cloud_credential", {
    provider: "anthropic",
    action: { kind: "status" },
  });
  vi.mocked(invoke).mockResolvedValue(true);
  await user.type(screen.getByLabelText("Anthropic API key"), "k");
  await user.click(screen.getByRole("button", { name: "Save key" }));
  expect(invoke).toHaveBeenLastCalledWith("ask_cloud_credential", {
    provider: "anthropic",
    action: { kind: "save", key: "k" },
  });
  expect(onStatus).toHaveBeenLastCalledWith("anthropic", true);
  await user.click(await screen.findByRole("button", { name: "Remove key" }));
  expect(invoke).toHaveBeenLastCalledWith("ask_cloud_credential", {
    provider: "anthropic",
    action: { kind: "remove" },
  });
  expect(
    vi.mocked(invoke).mock.calls.every((call) => {
      const args = call[1] as { provider: string };
      return args.provider === "anthropic";
    }),
  ).toBe(true);
});
