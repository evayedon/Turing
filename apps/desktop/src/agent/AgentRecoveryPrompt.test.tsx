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

it("deletes a damaged checkpoint only through the explicit delete action", async () => {
  vi.mocked(agentRecovery)
    .mockResolvedValueOnce({
      kind: "list",
      tasks: [
        {
          kind: "corrupt",
          taskId: "damaged",
          reason: "invalid manifest",
          workspaceKnown: false,
          modifiedAt: 0,
        },
      ],
    })
    // The developer declines the native confirmation first.
    .mockRejectedValueOnce("CANCELLED")
    .mockResolvedValueOnce({ kind: "resolved", report: null });
  render(<AgentRecoveryPrompt workspaceId="ws" />);
  expect(
    await screen.findByText(
      /damaged checkpoint, so its changes can't be rolled back/,
    ),
  ).toBeTruthy();
  expect(
    screen.getByText(/Task damaged.*Reason: invalid manifest/),
  ).toBeTruthy();
  expect(screen.getByText(/Its workspace is unknown/)).toBeTruthy();
  expect(screen.getByText(/leaves all files as they are/)).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Keep" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Roll back" })).toBeNull();
  const remove = screen.getByRole("button", {
    name: "Delete damaged checkpoint",
  });
  await userEvent.click(remove);
  expect(agentRecovery).toHaveBeenLastCalledWith("ws", {
    action: "deleteDamaged",
    taskId: "damaged",
  });
  // Declining keeps the entry and shows no error.
  expect(screen.queryByRole("alert")).toBeNull();
  await userEvent.click(
    screen.getByRole("button", { name: "Delete damaged checkpoint" }),
  );
  await waitFor(() =>
    expect(
      screen.queryByRole("complementary", { name: "Agent recovery" }),
    ).toBeNull(),
  );
});
