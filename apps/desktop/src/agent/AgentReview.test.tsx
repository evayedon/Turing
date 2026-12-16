// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { AgentReview as Review } from "@turing/contracts";
import { editor } from "../editor/fake-monaco";
import { AgentReview, RollbackIssues } from "./AgentReview";
import { agentReviewFile } from "./agent-ipc";
import { memory } from "../memory/memory-ipc";
import { memoryChanged } from "../memory/memory-events";

vi.mock("monaco-editor", () => import("../editor/fake-monaco"));
vi.mock("./agent-ipc", () => ({ agentReviewFile: vi.fn() }));
vi.mock("../memory/memory-ipc", () => ({ memory: { state: vi.fn() } }));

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
    <AgentReview
      taskId="task"
      workspaceId="ws"
      review={review}
      onDecide={vi.fn()}
    />,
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
      workspaceId="ws"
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
  render(
    <AgentReview
      taskId="task"
      workspaceId="ws"
      review={review}
      onDecide={vi.fn()}
    />,
  );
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
      workspaceId="ws"
      review={{ ...review, gitWarnings: [".git"] }}
      onDecide={vi.fn()}
    />,
  );
  const alert = screen.getByRole("alert");
  expect(alert.textContent).toContain("review before running git");
  expect(alert.querySelector("li")?.textContent).toBe(".git");
});

it("lists the lessons a task used and opens one in the Memory panel", async () => {
  vi.mocked(memory.state).mockResolvedValue({
    lessons: [{ id: "l1", text: "Use pnpm" }],
  } as never);
  const openLesson = vi.fn();
  const panel = (workspaceId: string) => (
    <AgentReview
      taskId="task"
      workspaceId={workspaceId}
      review={{
        ...review,
        memory: { briefVersion: 3, lessonIds: ["l1", "gone"] },
      }}
      openLesson={openLesson}
      onDecide={vi.fn()}
    />
  );
  const { rerender } = render(panel("ws"));
  expect(memory.state).not.toHaveBeenCalled();
  const user = userEvent.setup();
  await user.click(screen.getByText("Used memory: 2 lessons · brief v3"));
  await user.click(await screen.findByRole("button", { name: "Use pnpm" }));
  expect(openLesson).toHaveBeenCalledWith("l1");
  expect(screen.getByText("(lesson removed)")).toBeTruthy();
  rerender(panel("other"));
  expect(screen.queryByText("Use pnpm")).toBeNull();
  expect(memory.state).toHaveBeenCalledTimes(1);
});

it("shows no memory disclosure when none was used", () => {
  render(
    <AgentReview
      taskId="task"
      workspaceId="ws"
      review={review}
      onDecide={vi.fn()}
    />,
  );
  expect(screen.queryByText(/Used memory/)).toBeNull();
});

it("drops stale lesson text after a memory change, discarding older lookups", async () => {
  let late: (v: never) => void = () => {};
  vi.mocked(memory.state)
    .mockReturnValueOnce(new Promise((r) => (late = r)))
    .mockResolvedValue({ lessons: [] } as never);
  render(
    <AgentReview
      taskId="task"
      workspaceId="ws"
      review={{ ...review, memory: { briefVersion: 1, lessonIds: ["l1"] } }}
      onDecide={vi.fn()}
    />,
  );
  const user = userEvent.setup();
  await user.click(screen.getByText(/Used memory/));
  act(() => void window.dispatchEvent(new Event(memoryChanged)));
  await act(async () =>
    late({ lessons: [{ id: "l1", text: "Old text" }] } as never),
  );
  expect(await screen.findByText("(lesson removed)")).toBeTruthy();
  expect(screen.queryByText("Old text")).toBeNull();
});

it("clears used memory on workspace switches and retries failed lookups", async () => {
  vi.mocked(memory.state).mockReset();
  const user = userEvent.setup();
  const panel = (workspaceId: string) => (
    <AgentReview
      taskId="task"
      workspaceId={workspaceId}
      review={{ ...review, memory: { briefVersion: 1, lessonIds: ["l1"] } }}
      onDecide={vi.fn()}
    />
  );
  vi.mocked(memory.state)
    .mockRejectedValueOnce(new Error("offline"))
    .mockRejectedValueOnce(new Error("retry failed"));
  const { rerender } = render(panel("first"));
  await user.click(screen.getByText(/Used memory/));
  await user.click(await screen.findByRole("button", { name: "Try again" }));
  expect(memory.state).toHaveBeenCalledTimes(2);
  expect(await screen.findByText(/Couldn't load the lessons/)).toBeTruthy();
  expect(screen.queryByText("Loading…")).toBeNull();
  rerender(panel("second"));
  expect(screen.queryByText(/Couldn't load the lessons/)).toBeNull();
  expect(screen.getByText(/Used memory/).closest("details")?.open).toBe(false);
});

it("attaches a teaching note only when the developer chooses to teach", async () => {
  const user = userEvent.setup();
  const decide = vi.fn(async () => {});
  render(
    <AgentReview
      workspaceId="ws"
      taskId="task"
      review={{ ...review, memory: { briefVersion: 1, lessonIds: [] } }}
      onDecide={decide}
    />,
  );
  await user.click(screen.getByRole("button", { name: "Teach Turing" }));
  await user.type(
    screen.getByRole("textbox", { name: /What should change/ }),
    "Preserve the public API",
  );
  expect(decide).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Roll back" }));
  expect(decide).toHaveBeenCalledWith("rollBack", "Preserve the public API");
});
