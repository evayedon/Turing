import { invoke } from "@tauri-apps/api/core";
import type {
  McpImportProposal,
  McpSecretAction,
  McpSecretName,
  McpServerInput,
  McpServerView,
  McpWorkspaceAccess,
  ToolRule,
} from "@turing/contracts";

export const mcp = {
  servers: (workspaceId: string) =>
    invoke<McpServerView[]>("mcp_servers", { workspaceId }),
  save: (workspaceId: string, input: McpServerInput) =>
    invoke<McpServerView>("mcp_server_save", { workspaceId, input }),
  remove: (id: string) => invoke<void>("mcp_server_remove", { id }),
  enable: (workspaceId: string, id: string, enabled: boolean) =>
    invoke<McpServerView>("mcp_server_enable", { workspaceId, id, enabled }),
  secret: (id: string, name: McpSecretName, action: McpSecretAction) =>
    invoke<boolean>("mcp_secret", { id, name, action }),
  tools: (workspaceId: string, id: string) =>
    invoke<McpServerView>("mcp_tools", { workspaceId, id }),
  rule: (
    workspaceId: string,
    id: string,
    tool: string,
    identity: string,
    rule: ToolRule,
  ) =>
    invoke<McpServerView>("mcp_tool_rule", {
      workspaceId,
      id,
      tool,
      identity,
      rule,
    }),
  access: (workspaceId: string, id: string, access: McpWorkspaceAccess) =>
    invoke<McpServerView>("mcp_server_access", { workspaceId, id, access }),
  restart: (workspaceId: string, id: string) =>
    invoke<McpServerView>("mcp_server_restart", { workspaceId, id }),
  scan: () => invoke<McpImportProposal[]>("mcp_import_scan"),
  pick: () => invoke<McpImportProposal[]>("mcp_import_pick"),
  approveImport: (
    workspaceId: string,
    proposalId: string,
    moveSecrets: boolean,
  ) =>
    invoke<McpServerView>("mcp_import_approve", {
      workspaceId,
      proposalId,
      moveSecrets,
    }),
};
