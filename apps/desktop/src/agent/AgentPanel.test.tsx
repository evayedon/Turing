// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { AgentEvent } from "@turing/contracts";
import { AskPanel } from "../ask/AskPanel";
import {
  startAgent,
  submitAgentPlan,
  reportDirtyFiles,
  stopAgent,
} from "./agent-ipc";
import { agentReducer, idleAgentTask } from "./use-agent-task";

vi.mock("./agent-ipc", () => ({
  startAgent: vi.fn(() => new Promise(() => {})),
  submitAgentPlan: vi.fn(async () => {}),
  reportDirtyFiles: vi.fn(async () => {}),
  stopAgent: vi.fn(async () => {}),
  reviewAgent: vi.fn(async () => {}),
}));
vi.mock("../ask/ask-ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ask/ask-ipc")>()),
  cloudCredential: vi.fn(async () => false),
  localAskStatus: vi.fn(async () => "ready"),
}));

beforeEach(() => {
  vi.clearAllMocks();
  // jsdom lacks CSS.escape, and user-event uses it for native radio groups.
  if (!globalThis.CSS)
    vi.stubGlobal("CSS", { escape: (value: string) => value });
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.unstubAllGlobals();
});

const props = {
  workspaceId: "ws",
  workspacePath: "/project",
  openSource: vi.fn(),
};
const plan: AgentEvent = {
  kind: "plan",
  plan: {
    summary: "Fix the sum",
    steps: ["Change the function"],
    files: ["src/sum.js"],
  },
  verification: ["npm", "test"],
  limits: {
    modelCalls: 30,
    totalTokens: 400000,
    toolCalls: 60,
    wallClockSecs: 1200,
    commandSecs: 300,
    mcpCallSecs: 60,
  },
  cloud: null,
  mcpTools: [],
};

function emit(event: AgentEvent) {
  const call = vi.mocked(startAgent).mock.lastCall;
  if (!call) throw new Error("Expected a running agent");
  act(() => call[2](event));
}

async function start() {
  const user = userEvent.setup();
  await user.click(screen.getByRole("radio", { name: "Agent" }));
  await user.type(
    screen.getByRole("textbox", { name: "Describe a feature" }),
    "Fix the sum",
  );
  await user.click(screen.getByRole("button", { name: "Start agent" }));
  return user;
}

it("changes assistant mode with the keyboard and remembers it for the workspace", async () => {
  const ui = render(<AskPanel {...props} />);
  const user = userEvent.setup();
  const ask = screen.getByRole("radio", { name: "Ask" });
  ask.focus();
  await user.keyboard("{ArrowRight}");
  expect(screen.getByRole("radio", { name: "Agent" })).toHaveProperty(
    "checked",
    true,
  );
  expect(
    screen.getByRole("textbox", { name: "Describe a feature" }),
  ).toBeTruthy();
  const model = screen.getByRole("combobox", { name: "Agent model" });
  expect(model).toHaveProperty("value", "openrouter-qwen3-coder");
  expect(
    screen.getAllByRole("option").map((option) => option.textContent),
  ).toEqual([
    "Qwen3-Coder via OpenRouter",
    "Claude Opus 5.5",
    "Claude Fable 5.2",
    "GPT-6.3 Astra",
    "llama.cpp",
  ]);
  ui.unmount();
  render(<AskPanel {...props} />);
  expect(screen.getByRole("radio", { name: "Agent" })).toHaveProperty(
    "checked",
    true,
  );
});

it("moves a submitted prompt out of the composer and keeps it visible for the next task", async () => {
  vi.mocked(startAgent).mockResolvedValueOnce(undefined);
  render(<AskPanel {...props} />);
  const user = await start();
  const composer = screen.getByRole("textbox", { name: "Describe a feature" });
  expect(composer).toHaveProperty("value", "");
  await user.type(composer, "Add another test");
  await user.click(screen.getByRole("button", { name: "Start agent" }));
  expect(screen.getByText("Fix the sum")).toBeTruthy();
  expect(screen.getByText("Add another test")).toBeTruthy();
  expect(composer).toHaveProperty("value", "");
});

it("shows an approved build-config diff on its own lines in the timeline", async () => {
  render(<AskPanel {...props} />);
  await start();
  emit({
    kind: "approval",
    reason: "buildConfigEdit",
    summary: '"package.json"\n@@ -1,1 +1,1 @@\n-{}\n+{"scripts":{}}',
    granted: true,
  });
  expect(screen.getByText(/Allowed once · "package.json"/)).toBeTruthy();
  const diff = screen.getByText(/^@@ -1,1 \+1,1 @@/);
  expect(diff.tagName).toBe("PRE");
  expect(diff.textContent).toBe('@@ -1,1 +1,1 @@\n-{}\n+{"scripts":{}}');
});

it("logs each MCP call with its server, outcome and size, and tool changes", async () => {
  render(<AskPanel {...props} />);
  await start();
  emit({
    kind: "mcpCall",
    server: "Issues",
    tool: "search_issues",
    rule: "allow",
    arguments: '{"query":"bug"}',
    sentBytes: 1500,
    outcome: {
      status: "ok",
      resultBytes: 9,
      truncated: true,
      isError: false,
      summary: "found one",
    },
  });
  emit({
    kind: "mcpCall",
    server: "Docs",
    tool: "write",
    rule: "off",
    arguments: "{}",
    sentBytes: 0,
    outcome: { status: "denied" },
  });
  emit({
    kind: "mcpCall",
    server: "Docs",
    tool: "echo",
    rule: "ask",
    arguments: "{}",
    sentBytes: 2,
    outcome: { status: "failed", code: "MCP_TIMEOUT" },
  });
  emit({
    kind: "mcpToolChanged",
    server: "Issues",
    tool: "search_issues",
    rule: "ask",
  });
  emit({ kind: "mcpToolChanged", server: "Docs", tool: "write", rule: "off" });
  expect(
    screen.getByText(
      /MCP Issues · search_issues · ok \(truncated\) · 1,500 bytes sent/,
    ),
  ).toBeTruthy();
  expect(screen.getByText('{"query":"bug"}')).toBeTruthy();
  expect(screen.getByText("found one")).toBeTruthy();
  expect(
    screen.getByText(/MCP Docs · write · off · 0 bytes sent/),
  ).toBeTruthy();
  expect(screen.getByText(/MCP Docs · echo · mcp timeout/)).toBeTruthy();
  expect(
    screen.getByText(
      /Issues changed search_issues during this task\. It no longer runs without your approval/,
    ),
  ).toBeTruthy();
  // An Off tool never runs, so its change does not claim it needs approval.
  expect(
    screen.getByText(/Docs changed write during this task\. It stays off\./),
  ).toBeTruthy();
});

it("repairs a model's single-entry npm test command before approval", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({ ...plan, verification: ["npm test"] });
  await user.click(screen.getByRole("button", { name: "Review and approve…" }));
  expect(submitAgentPlan).toHaveBeenCalledWith(expect.any(String), {
    verification: ["npm", "test"],
    allowNetwork: false,
  });
});

it("submits adjusted argv and network to the native plan dialog and updates dirty paths", async () => {
  const ui = render(<AskPanel {...props} dirtyPaths={["src/a.js"]} />);
  const user = await start();
  const id = vi.mocked(startAgent).mock.lastCall?.[0];
  emit({ kind: "planning" });
  emit(plan);
  ui.rerender(<AskPanel {...props} dirtyPaths={["src/b.js"]} />);
  await waitFor(() =>
    expect(reportDirtyFiles).toHaveBeenLastCalledWith(id, ["src/b.js"]),
  );
  const command = screen.getByRole("textbox", { name: "Verification command" });
  await user.clear(command);
  await user.type(command, "pnpm{Enter}test{Enter}--{Enter}-u");
  await user.click(
    screen.getByRole("switch", { name: "Allow network for tests" }),
  );
  await user.click(screen.getByRole("button", { name: "Review and approve…" }));
  await waitFor(() =>
    expect(submitAgentPlan).toHaveBeenCalledWith(id, {
      verification: ["pnpm", "test", "--", "-u"],
      allowNetwork: true,
    }),
  );
});

it("renders supervised activity and announces a stopped task", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({
    kind: "executing",
    network: false,
    sandbox: { sandboxed: false, label: "Unavailable" },
  });
  emit({ kind: "read", relativePath: "one.js", startLine: 1, endLine: 1 });
  emit({ kind: "read", relativePath: "two.js", startLine: 1, endLine: 2 });
  emit({
    kind: "edit",
    relativePath: "one.js",
    change: "modified",
    before: "wrong",
    after: "fixed",
  });
  emit({ kind: "verifying" });
  expect(screen.getByRole("status").textContent).toBe("Running tests…");
  emit({
    kind: "command",
    argv: ["npm", "test"],
    tests: true,
    network: false,
    outcome: {
      exitCode: 1,
      timedOut: false,
      cancelled: false,
      truncated: false,
      stdout: "",
      stderr: "Test failed",
      sandboxed: false,
    },
  });
  emit({
    kind: "modelCall",
    number: 3,
    inputTokens: 1204,
    outputTokens: 311,
    sources: [
      { relativePath: "one.js", version: "v", startLine: 1, endLine: 1 },
      { relativePath: "two.js", version: "v", startLine: 1, endLine: 2 },
    ],
  });
  expect(
    screen.getByText("Tests are not sandboxed on this machine."),
  ).toBeTruthy();
  expect(screen.getByText("Read 2 files").closest("details")?.open).toBe(false);
  expect(screen.getByText(/\+fixed/)).toBeTruthy();
  expect(screen.getByText(/exit 1/)).toBeTruthy();
  expect(screen.getByText(/Call 3 · 2 files/)).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Stop" }));
  expect(stopAgent).toHaveBeenCalled();
  emit({
    kind: "review",
    reason: { kind: "cancelled" },
    files: [],
    untrackedChanges: [],
    gitWarnings: [],
    memory: null,
    verification: { status: "notRun" },
    sandboxed: null,
    summary: null,
  });
  expect(screen.getByRole("status", { name: "" }).textContent).toBe(
    "Agent stopped",
  );
});

it("reduces events into the current task phase and measured token count", () => {
  const state = agentReducer(idleAgentTask, plan);
  expect(state.phase).toBe("awaitingPlan");
  expect(state.plan).toEqual(plan);
  const called = agentReducer(state, {
    kind: "modelCall",
    number: 1,
    inputTokens: 100,
    outputTokens: 20,
    sources: [],
  });
  expect(called.tokens).toBe(120);
  expect(
    agentReducer(called, { kind: "finished", outcome: "keep", report: null })
      .phase,
  ).toBe("finished");
  expect(
    agentReducer(called, { kind: "error", code: "INFERENCE_FAILED" }).error,
  ).toBe("INFERENCE_FAILED");
});

it("shows the MCP tools and their effective rules in the plan", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({
    ...plan,
    mcpTools: [
      {
        function: "m0_search",
        serverId: "server",
        server: "Issues",
        tool: "search",
        rule: "ask",
        remote: true,
        sandboxed: null,
      },
    ],
  });
  const details = screen.getByText("MCP tools in this plan");
  await user.click(details);
  expect(details.closest("details")).toHaveProperty("open", true);
  expect(screen.getByText("search")).toBeTruthy();
  expect(details.closest("details")?.textContent).toContain(
    "Issues · search · Ask",
  );
});

it("keeps local task outcomes and checks per workspace without saving source or output", async () => {
  const ui = render(<AskPanel {...props} />);
  const user = await start();
  emit({
    kind: "command",
    argv: ["pnpm", "test"],
    tests: true,
    network: false,
    outcome: {
      exitCode: 0,
      timedOut: false,
      cancelled: false,
      truncated: false,
      stdout: "private output",
      stderr: "",
      sandboxed: true,
    },
  });
  emit({
    kind: "edit",
    relativePath: "sum.js",
    change: "modified",
    before: "private source",
    after: "private edit",
  });
  emit({
    kind: "finished",
    outcome: "rollBack",
    report: {
      complete: false,
      files: [{ relativePath: "sum.js", outcome: "skipped" }],
    },
  });
  ui.unmount();
  expect(JSON.stringify(localStorage)).not.toContain("private");
  const other = render(
    <AskPanel {...props} workspaceId="other" workspacePath="/other" />,
  );
  await user.click(screen.getByRole("radio", { name: "Agent" }));
  expect(screen.queryByText("Task history")).toBeNull();
  other.unmount();
  render(<AskPanel {...props} />);
  await user.click(screen.getByText("Task history"));
  await user.click(screen.getByText("Fix the sum"));
  expect(screen.getByText("Rollback incomplete")).toBeTruthy();
  expect(screen.getByText("modified · sum.js · skipped")).toBeTruthy();
  expect(screen.getByText("pnpm test · Passed")).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Clear history" }));
  await user.click(screen.getByRole("button", { name: "Confirm clear" }));
  expect(screen.queryByText("Task history")).toBeNull();
  expect(JSON.stringify(localStorage)).not.toContain("sum.js");
});

it("shows the final kept files and verification without retaining arbitrary arguments", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({
    kind: "command",
    argv: ["custom", "secret-argument"],
    tests: true,
    network: false,
    outcome: {
      exitCode: 2,
      timedOut: false,
      cancelled: false,
      truncated: false,
      stdout: "",
      stderr: "",
      sandboxed: true,
    },
  });
  emit({
    kind: "review",
    reason: { kind: "finished" },
    files: [
      {
        relativePath: "src/index.ts",
        change: "created",
        before: null,
        after: "secret-code",
      },
    ],
    untrackedChanges: [],
    gitWarnings: [],
    verification: { status: "failed", exitCode: 2, timedOut: false },
    sandboxed: true,
    summary: null,
    memory: null,
  });
  emit({ kind: "finished", outcome: "keep", report: null });
  const history = screen.getByText("Task history");
  history.focus();
  await user.keyboard("{Enter}");
  await user.click(screen.getByText("Kept"));
  expect(screen.getByText("created · src/index.ts")).toBeTruthy();
  expect(screen.getByText("Verification failed")).toBeTruthy();
  expect(screen.getByText("Test command · Exit 2")).toBeTruthy();
  expect(JSON.stringify(localStorage)).not.toContain("secret");
});

it("lets the developer edit or drop scoped checks before approval", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({
    ...plan,
    lessonChecks: [
      {
        lessonId: "a",
        text: "Check Windows paths",
        command: ["cargo", "test", "paths"],
      },
      { lessonId: "b", text: "Check rendering", command: ["pnpm", "test"] },
      { lessonId: "c", text: "Already in the plan", command: ["npm", "test"] },
    ],
  });
  expect(screen.getByText("Check Windows paths")).toBeTruthy();
  expect(
    screen.getByRole("checkbox", { name: "Added by lesson 3" }),
  ).toHaveProperty("checked", false);
  await user.click(screen.getByRole("checkbox", { name: "Added by lesson 2" }));
  const field = screen.getByRole("textbox", { name: "Check 1 command" });
  await user.clear(field);
  expect(
    screen.getByRole("button", { name: "Review and approve…" }),
  ).toHaveProperty("disabled", true);
  await user.type(field, "cargo{Enter}test{Enter}windows");
  expect(submitAgentPlan).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Review and approve…" }));
  await waitFor(() =>
    expect(submitAgentPlan).toHaveBeenCalledWith(expect.any(String), {
      verification: ["npm", "test"],
      additionalVerification: [["cargo", "test", "windows"]],
      allowNetwork: false,
    }),
  );
});

it("can approve a check by itself with an argument containing spaces", async () => {
  render(<AskPanel {...props} />);
  const user = await start();
  emit({
    ...plan,
    verification: null,
    lessonChecks: [
      {
        lessonId: "a",
        text: "Run the named test",
        command: ["cargo", "test", "test case"],
      },
    ],
  });
  await user.click(screen.getByRole("button", { name: "Review and approve…" }));
  await waitFor(() =>
    expect(submitAgentPlan).toHaveBeenCalledWith(expect.any(String), {
      verification: null,
      additionalVerification: [["cargo", "test", "test case"]],
      allowNetwork: false,
    }),
  );
});

it("starts the agent on GPT-6.3 Astra and names OpenAI when its key is missing", async () => {
  render(<AskPanel {...props} />);
  const user = userEvent.setup();
  await user.click(screen.getByRole("radio", { name: "Agent" }));
  await user.selectOptions(
    screen.getByRole("combobox", { name: "Agent model" }),
    "openai-gpt-6-3-astra",
  );
  await user.type(
    screen.getByRole("textbox", { name: "Describe a feature" }),
    "Fix the sum",
  );
  await user.click(screen.getByRole("button", { name: "Start agent" }));
  expect(vi.mocked(startAgent).mock.lastCall?.[1].modelId).toBe(
    "openai-gpt-6-3-astra",
  );
  emit({ kind: "error", code: "CLOUD_KEY_REQUIRED" });
  expect(
    (
      await screen.findAllByText(
        "Save the OpenAI API key in Ask to use this model.",
      )
    ).length,
  ).toBeGreaterThan(0);
});
