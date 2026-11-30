// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { AgentRecoveryPrompt } from "./AgentRecoveryPrompt";
import { agentRecovery } from "./agent-ipc";

vi.mock("./agent-ipc", () => ({ agentRecovery: vi.fn() }));
afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

it("offers Roll back and Keep for an interrupted task", async () => {
  vi.mocked(agentRecovery)
    .mockResolvedValueOnce({
      kind: "list",
      tasks: [
        {
          kind: "unfinished",
          taskId: "interrupted",
          files: [
            { relativePath: "a.txt", change: "modified" },
            { relativePath: "b.txt", change: "created" },
          ],
        },
      ],
    })
    .mockResolvedValueOnce({
      kind: "resolved",
      report: { complete: true, files: [] },
    });
  render(<AgentRecoveryPrompt workspaceId="ws" />);
  expect(
    await screen.findByText("An agent task was interrupted. 2 files changed."),
  ).toBeTruthy();
  expect(screen.getByRole("button", { name: "Keep" })).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Roll back" }));
  expect(agentRecovery).toHaveBeenLastCalledWith("ws", {
    action: "resolve",
    taskId: "interrupted",
    decision: "rollBack",
  });
  await waitFor(() =>
    expect(
      screen.queryByRole("complementary", { name: "Agent recovery" }),
    ).toBeNull(),
  );
});
