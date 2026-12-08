import type {
  McpError,
  McpImportProposal,
  McpServerView,
} from "@turing/contracts";
import { expect, it } from "vitest";
import fixture from "../../../../packages/contracts/fixtures/ipc-contract.json";

it("mirrors the native MCP server view, import proposal, and error codes", () => {
  const transport = {
    type: "stdio",
    program: "node",
    args: ["server.js"],
    cwd: "dataDir",
  } as const;
  const id = "00000000-0000-0000-0000-000000000001";
  const secret = { kind: "env", name: "TOKEN" } as const;
  const server = {
    id,
    name: "Demo",
    transport: { ...transport, args: [...transport.args] },
    workspaceAccess: "none",
    workspaceAccessUnavailable: null,
    enabled: false,
    status: "stopped",
    sandboxed: null,
    sandboxLabel: null,
    error: null,
    stderr: [],
    secrets: [{ ...secret, set: false }],
    tools: [],
  } satisfies McpServerView;
  const proposal = {
    id,
    source: "picked",
    definition: {
      id,
      name: "Demo",
      transport: server.transport,
      workspaceAccess: "none",
      secrets: [secret],
    },
    literalNames: [secret],
    unset: [],
    problems: [],
    warnings: [],
  } satisfies McpImportProposal;
  const codes = {
    INVALID_DEFINITION: true,
    INVALID_URL: true,
    INVALID_SECRET_NAME: true,
    CREDENTIAL_STORE: true,
    SECRET_MISSING: true,
    NOT_FOUND: true,
    WORKSPACE_DENIED: true,
    TOO_MANY: true,
    START_FAILED: true,
    INIT_TIMEOUT: true,
    SERVER_FAILED: true,
    PROTOCOL_ERROR: true,
    CALL_TIMEOUT: true,
    CANCELLED: true,
    APPROVAL_DECLINED: true,
    UNSANDBOXED_DECLINED: true,
    ALLOW_UNAVAILABLE: true,
    GRANT_UNAVAILABLE: true,
    IMPORT_INVALID: true,
    IO: true,
    TOOL_CHANGED: true,
  } satisfies Record<McpError, true>;
  expect(fixture.mcp.serverView).toEqual(server);
  expect(fixture.mcp.proposalView).toEqual(proposal);
  expect([...fixture.mcp.errors].sort()).toEqual(Object.keys(codes).sort());
});
