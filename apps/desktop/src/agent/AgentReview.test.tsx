// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { AgentReview as Review } from "@turing/contracts";
import { editor } from "../editor/fake-monaco";
import { AgentReview, RollbackIssues } from "./AgentReview";
import { agentReviewFile } from "./agent-ipc";

vi.mock("monaco-editor", () => import("../editor/fake-monaco"));
vi.mock("./agent-ipc", () => ({ agentReviewFile: vi.fn() }));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const review: Review = {
  reason: { kind: "limit", limit: "toolCalls" },
  sandboxed: true,
  summary: null,
  files: [
    { relativePath: "a.txt", change: "modified", before: "old", after: "new" },
  ],
  untrackedChanges: ["snap.txt"],
  gitWarnings: [],
  memory: null,
  verification: { status: "failed", exitCode: 1, timedOut: false },
};

it("loads the checkpoint-backed Monaco diff on demand and disposes it", async () => {
  const diff = { setModel: vi.fn(), dispose: vi.fn(), layout: vi.fn() };
  const create = vi.spyOn(editor, "createDiffEditor").mockReturnValue(diff);
  vi.mocked(agentReviewFile).mockResolvedValue({
    original: "original content",
    current: "changed content",
  });
  const ui = render(
    <AgentReview taskId="task" review={review} onDecide={vi.fn()} />,
  );
  expect(agentReviewFile).not.toHaveBeenCalled();
  const user = userEvent.setup();
  await user.click(screen.getByText("a.txt"));
  await waitFor(() => expect(diff.setModel).toHaveBeenCalled());
  expect(agentReviewFile).toHaveBeenCalledWith("task", "a.txt");
  expect(create).toHaveBeenCalled();
  const [models] = diff.setModel.mock.lastCall!;
  expect(models.original.getValue()).toBe("original content");
  expect(models.modified.getValue()).toBe("changed content");
  ui.unmount();
  expect(diff.dispose).toHaveBeenCalled();
  expect(models.original.disposed).toBe(true);
  expect(models.modified.disposed).toBe(true);
});

it.each([
  ["Keep", "keep"],
  ["Roll back", "rollBack"],
])("submits %s with the keyboard", async (label, decision) => {
  const onDecide = vi.fn(async () => {});
  render(
    <AgentReview
      taskId="task"
      review={{ ...review, files: [] }}
      onDecide={onDecide}
    />,
  );
  const user = userEvent.setup();
  await user.tab();
  expect(document.activeElement).toBe(
    screen.getByRole("button", { name: "Keep" }),
  );
  if (label === "Roll back") await user.tab();
  expect(document.activeElement).toBe(
    screen.getByRole("button", { name: label }),
  );
  await user.keyboard("{Enter}");
  expect(onDecide).toHaveBeenCalledWith(decision);
});

it("reports a failed test, a limit and changes outside rollback", () => {
  render(<AgentReview taskId="task" review={review} onDecide={vi.fn()} />);
  expect(screen.getByText("Tests failed (exit 1)")).toBeTruthy();
  expect(screen.queryByText(/tests passed/i)).toBeNull();
  expect(screen.getByText("Limit reached: toolCalls")).toBeTruthy();
  expect(screen.getByText("Not covered by rollback")).toBeTruthy();
  expect(screen.getByText("snap.txt")).toBeTruthy();
});

it("reports files skipped during rollback", () => {
  render(
    <RollbackIssues
      report={{
        complete: false,
        files: [{ relativePath: "a.txt", outcome: "skipped" }],
      }}
    />,
  );
  expect(screen.getByRole("alert").textContent).toContain(
    "Some files were not rolled back",
  );
  expect(screen.getByText("a.txt")).toBeTruthy();
});

it("warns about Git or hook files a sandboxed test created", () => {
  render(
    <AgentReview
      taskId="task"
      review={{ ...review, gitWarnings: [".git"] }}
      onDecide={vi.fn()}
    />,
  );
  const alert = screen.getByRole("alert");
  expect(alert.textContent).toContain("review before running git");
  expect(alert.querySelector("li")?.textContent).toBe(".git");
});
