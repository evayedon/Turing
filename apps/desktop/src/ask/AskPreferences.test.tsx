// @vitest-environment jsdom
import type { MemoryProposal, MemoryView } from "@turing/contracts";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { memory } from "../memory/memory-ipc";
import { memoryChanged } from "../memory/memory-events";
import { updateProjectAsk } from "./ask-history";
import { AskProjectPreferences } from "./AskPreferences";

vi.mock("../memory/memory-ipc", () => ({
  memory: { state: vi.fn(), proposeConventions: vi.fn(), history: vi.fn() },
}));
const ipc = vi.mocked(memory);

const proposal: MemoryProposal = {
  id: "p1",
  change: { brief: { section: "conventions", text: "Use tabs" } },
  origin: "Ask conventions",
  flags: [],
  created: 0,
};
const base: MemoryView = {
  status: "bound",
  memoryId: "m1",
  version: 1,
  brief: { sections: {} },
  lessons: [],
  proposals: [],
  offer: null,
  boundFolders: 1,
  historyFrom: null,
  sharing: false,
  privateTerms: [],
};
const saved = { modelId: "auto", conventions: "Use tabs" };
const save = vi.fn<(next: typeof saved) => boolean>(() => true);

function setup() {
  localStorage.clear();
  updateProjectAsk("/p", (current) => ({
    ...current,
    preferences: { ...current.preferences, conventions: "Use tabs" },
  }));
  render(
    <AskProjectPreferences
      workspaceId="w"
      workspacePath="/p"
      modelId="auto"
      preferences={saved}
      retain={false}
      disabled={false}
      save={save}
      setRetention={vi.fn()}
      clear={vi.fn()}
    />,
  );
}

async function move() {
  ipc.state.mockResolvedValue(base);
  ipc.proposeConventions.mockResolvedValue({ ...base, proposals: [proposal] });
  await userEvent.click(
    await screen.findByRole("button", { name: "Move to project memory" }),
  );
  await screen.findByText(/Review the proposal/);
}
const refocus = () =>
  act(() => void window.dispatchEvent(new Event(memoryChanged)));

beforeEach(() => {
  ipc.state.mockResolvedValue(base);
  ipc.history.mockResolvedValue([]);
});
afterEach(() => {
  cleanup();
  vi.resetAllMocks();
  save.mockImplementation(() => true);
});

it("keeps conventions while the proposal is pending", async () => {
  setup();
  await move();
  ipc.state.mockResolvedValue({ ...base, proposals: [proposal] });
  await refocus();
  expect(save).not.toHaveBeenCalled();
});

it("keeps conventions when the proposal was dismissed", async () => {
  setup();
  await move();
  await refocus();
  await waitFor(() => expect(ipc.history).toHaveBeenCalled());
  expect(save).not.toHaveBeenCalled();
  expect(screen.queryByText("Moved to project memory.")).toBeNull();
});

it("clears conventions once the proposal is approved", async () => {
  setup();
  await move();
  ipc.history.mockResolvedValue([
    {
      version: 2,
      at: 0,
      actor: "proposal",
      target: "brief",
      before: null,
      after: null,
      proposal: "p1",
    },
  ]);
  await refocus();
  expect(await screen.findByText("Moved to project memory.")).toBeTruthy();
  expect(save).toHaveBeenCalledWith({ modelId: "auto", conventions: "" });
});

it("preserves an edit made while the move was pending", async () => {
  setup();
  await move();
  await userEvent.type(
    screen.getByLabelText("Project conventions"),
    " and more",
  );
  ipc.history.mockResolvedValue([
    {
      version: 2,
      at: 0,
      actor: "proposal",
      target: "brief",
      before: null,
      after: null,
      proposal: "p1",
    },
  ]);
  await refocus();
  await waitFor(() => expect(ipc.history).toHaveBeenCalled());
  expect(save).not.toHaveBeenCalled();
  expect(screen.queryByText("Moved to project memory.")).toBeNull();
});

it("disables Move while a move is pending and re-enables when it resolves", async () => {
  setup();
  await move();
  const button = screen.getByRole("button", { name: "Move to project memory" });
  expect((button as HTMLButtonElement).disabled).toBe(true);
  ipc.state.mockResolvedValue({ ...base, proposals: [proposal] });
  await refocus();
  expect((button as HTMLButtonElement).disabled).toBe(true);
  await refocus(); // proposal gone, no log entry: dismissed
  ipc.state.mockResolvedValue(base);
  await refocus();
  await waitFor(() =>
    expect((button as HTMLButtonElement).disabled).toBe(false),
  );
});

it("keeps conventions when only whitespace was added while pending", async () => {
  setup();
  await move();
  await userEvent.type(screen.getByLabelText("Project conventions"), " ");
  ipc.history.mockResolvedValue([
    {
      version: 2,
      at: 0,
      actor: "proposal",
      target: "brief",
      before: null,
      after: null,
      proposal: "p1",
    },
  ]);
  await refocus();
  await waitFor(() => expect(ipc.history).toHaveBeenCalled());
  expect(save).not.toHaveBeenCalled();
});
