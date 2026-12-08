// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import type { McpImportProposal, McpServerView } from "@turing/contracts";
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { McpServersTab } from "./McpServersTab";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const ipc = vi.mocked(invoke);
afterEach(() => {
  cleanup();
  ipc.mockReset();
});

const server: McpServerView = {
  id: "server",
  name: "Local issues",
  transport: {
    type: "stdio",
    program: "node",
    args: ["issue server.js"],
    cwd: "dataDir",
  },
  workspaceAccess: "none",
  workspaceAccessUnavailable: "Workspace grants are unavailable.",
  enabled: true,
  status: "ready",
  sandboxed: false,
  sandboxLabel: "Sandbox unavailable",
  error: null,
  stderr: ["credential [redacted]"],
  secrets: [{ name: "TOKEN", kind: "env", set: true }],
  tools: [
    {
      name: "search",
      title: null,
      description: "<img src=x onerror=alert(1)>",
      inputSchema: {},
      annotations: { readOnlyHint: true },
      identity: "reviewed",
      rule: "ask",
      suggestedRule: "allow",
      changed: true,
      allowAvailable: false,
    },
  ],
};

it("shows sandbox diagnostics, treats tool descriptions as text, and binds the selected rule to its identity", async () => {
  ipc.mockImplementation(async (command) =>
    command === "mcp_servers" ? [server] : server,
  );
  const { container } = render(<McpServersTab workspaceId="workspace" />);
  const user = userEvent.setup();
  await user.click(await screen.findByText("Local issues"));
  expect(screen.getByText("Connected")).toBeTruthy();
  expect(screen.getByText("Sandbox unavailable")).toBeTruthy();
  expect(screen.getByText("Tool changed. Review its rule.")).toBeTruthy();
  expect(screen.getByRole("radio", { name: "Allow" })).toHaveProperty(
    "disabled",
    true,
  );
  expect(screen.getByRole("radio", { name: "Ask" })).toHaveProperty(
    "checked",
    true,
  );
  expect(ipc).toHaveBeenCalledTimes(1);

  await user.click(screen.getByText("Server diagnostics"));
  expect(screen.getByText("credential [redacted]")).toBeTruthy();
  await user.click(screen.getByText("Server description (unverified)"));
  expect(screen.getByText("<img src=x onerror=alert(1)>")).toBeTruthy();
  expect(container.querySelector("img")).toBeNull();

  await user.click(screen.getByRole("radio", { name: "Off" }));
  expect(ipc).toHaveBeenCalledWith("mcp_tool_rule", {
    workspaceId: "workspace",
    id: "server",
    tool: "search",
    identity: "reviewed",
    rule: "off",
  });
});

it("sends a replacement secret once and clears the password field", async () => {
  ipc.mockImplementation(async (command) =>
    command === "mcp_servers" ? [server] : true,
  );
  render(<McpServersTab workspaceId="workspace" />);
  const user = userEvent.setup();
  await user.click(await screen.findByText("Local issues"));
  const credential = screen.getByLabelText(/TOKEN/);
  expect(credential).toHaveProperty("value", "");
  await user.type(credential, "temporary-value");
  await user.click(screen.getByRole("button", { name: "Replace value" }));
  expect(ipc).toHaveBeenCalledWith("mcp_secret", {
    id: "server",
    name: { kind: "env", name: "TOKEN" },
    action: { kind: "save", value: "temporary-value" },
  });
  expect(credential).toHaveProperty("value", "");
});

it("reviews imports and only requests the native approval after an explicit action", async () => {
  const proposal: McpImportProposal = {
    id: "proposal",
    source: "cursor",
    definition: {
      id: "proposal",
      name: server.name,
      transport: server.transport,
      secrets: [{ kind: "env", name: "TOKEN" }],
      workspaceAccess: "none",
    },
    literalNames: [{ kind: "env", name: "TOKEN" }],
    unset: [],
    problems: [],
    warnings: ["This URL may contain a credential in its path."],
  };
  ipc.mockImplementation(async (command) => {
    if (command === "mcp_servers") return [];
    if (command === "mcp_import_scan") return [proposal];
    return { ...server, enabled: false };
  });
  render(<McpServersTab workspaceId="workspace" />);
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Find configurations" }));
  const review = await screen.findByRole("region", {
    name: "Review import for Local issues",
  });
  expect(within(review).getByText('"node" "issue server.js"')).toBeTruthy();
  expect(within(review).getByText(/TOKEN/)).toBeTruthy();
  // A warning is shown but, unlike a problem, does not block the import.
  expect(
    within(review).getByText("This URL may contain a credential in its path."),
  ).toBeTruthy();
  expect(ipc).not.toHaveBeenCalledWith("mcp_import_approve", expect.anything());

  await user.click(within(review).getByRole("checkbox"));
  await user.click(
    within(review).getByRole("button", { name: "Review and import…" }),
  );
  await waitFor(() =>
    expect(ipc).toHaveBeenCalledWith("mcp_import_approve", {
      workspaceId: "workspace",
      proposalId: "proposal",
      moveSecrets: true,
    }),
  );
  expect(
    ipc.mock.calls.some(
      ([command]) => command === "mcp_tools" || command === "mcp_server_enable",
    ),
  ).toBe(false);
});

it("saves command arguments as separate entries and keeps credential values out of the definition", async () => {
  ipc.mockImplementation(async (command) =>
    command === "mcp_servers" ? [] : server,
  );
  render(<McpServersTab workspaceId="workspace" />);
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Add server" }));
  await user.type(screen.getByLabelText("Name"), "New server");
  await user.type(screen.getByLabelText("Executable"), "node");
  await user.type(
    screen.getByLabelText(/Arguments/),
    "script with spaces.js{Enter}--help",
  );
  await user.type(screen.getByLabelText("Environment variable names"), "TOKEN");
  expect(
    ipc.mock.calls.some(([command]) => command === "mcp_server_save"),
  ).toBe(false);
  await user.click(screen.getByRole("button", { name: "Review and save…" }));
  expect(ipc).toHaveBeenCalledWith("mcp_server_save", {
    workspaceId: "workspace",
    input: {
      id: undefined,
      name: "New server",
      transport: {
        type: "stdio",
        program: "node",
        args: ["script with spaces.js", "--help"],
        cwd: "dataDir",
      },
      secrets: [{ kind: "env", name: "TOKEN" }],
      workspaceAccess: "none",
    },
  });
});
