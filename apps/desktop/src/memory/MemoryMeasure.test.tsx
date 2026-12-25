// @vitest-environment jsdom
import type {
  MeasureCandidate,
  MeasureReport,
  MemoryView,
} from "@turing/contracts";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MemoryMeasure } from "./MemoryMeasure";
import { MemoryPanel } from "./MemoryPanel";
import { memory } from "./memory-ipc";

vi.mock("./memory-ipc", () => ({
  memory: {
    state: vi.fn(),
    history: vi.fn(),
    measureCandidates: vi.fn(),
    measureStart: vi.fn(),
    measureStop: vi.fn(),
    reports: vi.fn(),
    report: vi.fn(),
  },
}));
const ipc = vi.mocked(memory);

const view: MemoryView = {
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
const candidates: MeasureCandidate[] = Array.from({ length: 12 }, (_, i) => ({
  id: `t${i}`,
  at: 100 - i,
  request: `Task ${i}`,
  replayable: i !== 1,
  reason: i === 1 ? "Started from a dirty tree" : null,
}));
const header = {
  id: "r1",
  at: 1,
  model: "llama.cpp",
  counted: 4,
  onMean: 0.75,
  offMean: 0.5,
  meetsMinimum: false,
  stopped: false,
};
const run = {
  matched: "exact" as const,
  verification: { status: "passed" as const },
  tokens: 3,
  inputTokens: 2,
  outputTokens: 1,
  sandboxed: true,
};
const report: MeasureReport = {
  id: "r1",
  at: 1,
  model: "llama.cpp",
  cloud: false,
  memoryVersion: 1,
  network: "Network blocking is environment-level only.",
  sandboxed: "all",
  stopped: false,
  runsDropped: false,
  tasks: [
    {
      id: "t0",
      request: "Task 0",
      inconclusive: "Memory was never used",
      on: [run],
      off: [run],
      onRate: 1,
      offRate: 0.5,
      correctionsAvoided: 1,
    },
  ],
  summary: {
    counted: 4,
    onMean: 0.75,
    offMean: null,
    onSpread: [0.5, 1],
    offSpread: null,
    onTokens: { input: 10, output: 5 },
    offTokens: { input: 8, output: 4 },
    correctionsAvoided: 1,
    cost: null,
    costNote: "Turing has no price table.",
    meetsMinimum: false,
  },
};

beforeEach(() => {
  ipc.state.mockResolvedValue(view);
  ipc.history.mockResolvedValue([]);
  ipc.measureCandidates.mockResolvedValue(candidates);
  ipc.reports.mockResolvedValue([]);
});
afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

async function measureTab() {
  render(<MemoryPanel workspaceId="w" native />);
  await userEvent.click(await screen.findByRole("tab", { name: "Measure" }));
}

it("lists_candidates_and_preselects_ten_replayable", async () => {
  await measureTab();
  expect(await screen.findByText("10 selected · 10 × 6 runs")).toBeTruthy();
  const tasks = screen.getByRole("region", { name: "Tasks to measure" });
  expect(
    within(tasks).getAllByRole("checkbox", { checked: true }),
  ).toHaveLength(10);
});

it("unreplayable_candidate_is_disabled_with_reason", async () => {
  await measureTab();
  const box = await screen.findByRole("checkbox", { name: /Task 1\b/ });
  expect((box as HTMLInputElement).disabled).toBe(true);
  expect(screen.getByText(/Started from a dirty tree/)).toBeTruthy();
});

it("start_sends_selected_ids_and_shows_progress", async () => {
  let emit: Parameters<typeof memory.measureStart>[5] = () => {};
  let finish: (value: typeof header) => void = () => {};
  ipc.measureStart.mockImplementation((...args) => {
    emit = args[5];
    return new Promise((resolve) => (finish = resolve));
  });
  await measureTab();
  await userEvent.click(await screen.findByRole("button", { name: "Measure" }));
  expect(ipc.measureStart).toHaveBeenCalledWith(
    "w",
    ["t0", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9", "t10"],
    "openrouter-qwen3-coder",
    expect.stringContaining("http://"),
    null,
    expect.any(Function),
  );
  emit({ kind: "progress", done: 3, total: 60, task: "t0", memory: true });
  const bar = await screen.findByRole("progressbar");
  await waitFor(() => expect(bar.getAttribute("aria-valuenow")).toBe("3"));
  expect(bar.getAttribute("aria-valuetext")).toBe("Run 3 of 60");
  ipc.reports.mockResolvedValue([header]);
  finish(header);
  await waitFor(() => expect(screen.queryByRole("progressbar")).toBeNull());
  expect(ipc.reports).toHaveBeenCalledTimes(2);
});

it("stop_calls_measure_stop", async () => {
  ipc.measureStart.mockReturnValue(new Promise(() => {}));
  ipc.measureStop.mockResolvedValue();
  await measureTab();
  await userEvent.click(await screen.findByRole("button", { name: "Measure" }));
  await userEvent.click(await screen.findByRole("button", { name: "Stop" }));
  expect(ipc.measureStop).toHaveBeenCalledWith("w");
});

it("declined_consent_returns_to_idle_quietly", async () => {
  ipc.measureStart.mockRejectedValue("APPROVAL_DECLINED");
  await measureTab();
  await userEvent.click(await screen.findByRole("button", { name: "Measure" }));
  expect(await screen.findByRole("button", { name: "Measure" })).toBeTruthy();
  expect(screen.queryByRole("progressbar")).toBeNull();
});

it("report_shows_means_spread_and_minimum_notice", async () => {
  ipc.reports.mockResolvedValue([header]);
  ipc.report.mockResolvedValue(report);
  await measureTab();
  await userEvent.click(
    await screen.findByRole("button", { name: /llama.cpp/ }),
  );
  expect(ipc.report).toHaveBeenCalledWith("w", "r1");
  expect(await screen.findByText(/below the 10-task minimum/)).toBeTruthy();
  expect(screen.getByText(/Memory on: 75%/)).toBeTruthy();
  expect(screen.getByText(/Memory off: —/)).toBeTruthy();
  expect(screen.getByText(/spread 50%–100%/)).toBeTruthy();
  expect(
    within(screen.getByRole("region", { name: "Report" })).getByText(
      /Turing has no price table/,
    ),
  ).toBeTruthy();
  expect(
    within(screen.getByRole("region", { name: "Report" })).getByText(
      /environment-level only/,
    ),
  ).toBeTruthy();
  expect(screen.getByRole("columnheader", { name: "Memory on" })).toBeTruthy();
  expect(screen.getByText("Memory was never used")).toBeTruthy();
});

it("measure_tab_is_keyboard_reachable", async () => {
  render(<MemoryPanel workspaceId="w" native />);
  const history = await screen.findByRole("tab", { name: "History" });
  history.focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(
    screen.getByRole("tab", { name: "Measure" }),
  );
});

const startRun = async () =>
  userEvent.click(await screen.findByRole("button", { name: "Measure" }));

it("keeps_progress_and_stop_after_switching_tabs", async () => {
  let emit: Parameters<typeof memory.measureStart>[5] = () => {};
  ipc.measureStart.mockImplementation((...args) => {
    emit = args[5];
    return new Promise(() => {});
  });
  await measureTab();
  await startRun();
  emit({ kind: "progress", done: 2, total: 60, task: "t0", memory: false });
  await userEvent.click(screen.getByRole("tab", { name: "Brief" }));
  await userEvent.click(screen.getByRole("tab", { name: "Measure" }));
  const bar = await screen.findByRole("progressbar");
  expect(bar.getAttribute("aria-valuetext")).toBe("Run 2 of 60");
  expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();
});

it("shows_cost_cloud_and_network_note_before_start", async () => {
  await measureTab();
  const note = await screen.findByRole("note");
  expect(note.textContent).toMatch(/60 runs/);
  expect(note.textContent).toMatch(/400000 tokens each/);
  expect(note.textContent).toMatch(/OpenRouter/);
  expect(note.textContent).toMatch(/no price table/);
  expect(note.textContent).toMatch(/environment-level only/);
  expect(note.textContent).toMatch(/approval once/);
});

it("describes_why_a_candidate_is_disabled", async () => {
  await measureTab();
  const box = await screen.findByRole("checkbox", { name: /Task 1\b/ });
  const reason = document.getElementById(
    box.getAttribute("aria-describedby") ?? "",
  );
  expect(reason?.textContent).toMatch(/Started from a dirty tree/);
});

it("refreshes_reports_after_workspace_denied_and_says_why", async () => {
  ipc.measureStart.mockRejectedValue("WORKSPACE_DENIED");
  await measureTab();
  await startRun();
  expect(
    await screen.findByText("This folder is not approved for project memory."),
  ).toBeTruthy();
  expect(ipc.reports).toHaveBeenCalledTimes(2);
});

it("says_when_another_measurement_is_running", async () => {
  ipc.measureStart.mockRejectedValue("BUSY");
  await measureTab();
  await startRun();
  expect(
    await screen.findByText("Another measurement is already running."),
  ).toBeTruthy();
});

it("stop_shows_stopping_and_disables_the_button", async () => {
  ipc.measureStart.mockReturnValue(new Promise(() => {}));
  ipc.measureStop.mockReturnValue(new Promise(() => {}));
  await measureTab();
  await startRun();
  await userEvent.click(await screen.findByRole("button", { name: "Stop" }));
  const button = await screen.findByRole("button", { name: "Stopping…" });
  expect((button as HTMLButtonElement).disabled).toBe(true);
});

it("report_says_when_verification_never_ran", async () => {
  ipc.reports.mockResolvedValue([header]);
  ipc.report.mockResolvedValue({ ...report, sandboxed: "notRun" });
  await measureTab();
  await userEvent.click(
    await screen.findByRole("button", { name: /llama.cpp/ }),
  );
  expect(
    await screen.findByText("Verification did not run in any run."),
  ).toBeTruthy();
  expect(screen.queryByText(/unsandboxed/)).toBeNull();
});

it("report_meeting_the_minimum_says_so", async () => {
  ipc.reports.mockResolvedValue([header]);
  ipc.report.mockResolvedValue({
    ...report,
    summary: { ...report.summary, meetsMinimum: true },
  });
  await measureTab();
  await userEvent.click(
    await screen.findByRole("button", { name: /llama.cpp/ }),
  );
  expect(await screen.findByText(/Meets the 10-task minimum/)).toBeTruthy();
  expect(screen.queryByText(/below the 10-task minimum/)).toBeNull();
  expect(screen.getByRole("table", { name: "Per-task results" })).toBeTruthy();
});

it("discards_late_responses_after_a_workspace_change", async () => {
  let late: (list: MeasureCandidate[]) => void = () => {};
  ipc.measureCandidates.mockImplementation((id) =>
    id === "a"
      ? new Promise((resolve) => (late = resolve))
      : Promise.resolve([{ ...candidates[0], request: "From b" }]),
  );
  const { rerender } = render(<MemoryMeasure workspaceId="a" />);
  rerender(<MemoryMeasure workspaceId="b" />);
  expect(await screen.findByText("From b")).toBeTruthy();
  late([{ ...candidates[0], request: "From a" }]);
  await waitFor(() => expect(ipc.measureCandidates).toHaveBeenCalledTimes(2));
  expect(screen.queryByText("From a")).toBeNull();
  expect(screen.getByText("1 selected · 1 × 6 runs")).toBeTruthy();
});

it("offers every cloud model and names its provider in the note", async () => {
  await measureTab();
  const select = await screen.findByRole("combobox", { name: "Model" });
  expect(
    within(select)
      .getAllByRole("option")
      .map((option) => option.textContent),
  ).toEqual([
    "Qwen3-Coder via OpenRouter",
    "Claude Opus 5.5",
    "Claude Fable 5.2",
    "GPT-6.3 Astra",
    "llama.cpp",
  ]);
  await userEvent.selectOptions(select, "anthropic-claude-fable-5-2");
  expect((await screen.findByRole("note")).textContent).toMatch(/to Anthropic/);
});
