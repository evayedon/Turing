/** A tool's rule in one workspace; Ask is the default. */
export type ToolRule = "off" | "ask" | "allow";

/** One MCP tool an agent task may call, as the plan lists it. */
export interface McpToolView {
  /** The function name the model calls. */
  function: string;
  serverId: string;
  server: string;
  tool: string;
  rule: ToolRule;
  remote: boolean;
  /** Null for a remote server, or a local one whose sandbox state is not known yet. */
  sandboxed: boolean | null;
}

export type McpError =
  | "INVALID_DEFINITION"
  | "INVALID_URL"
  | "INVALID_SECRET_NAME"
  | "CREDENTIAL_STORE"
  | "SECRET_MISSING"
  | "NOT_FOUND"
  | "WORKSPACE_DENIED"
  | "TOO_MANY"
  | "START_FAILED"
  | "INIT_TIMEOUT"
  | "SERVER_FAILED"
  | "PROTOCOL_ERROR"
  | "CALL_TIMEOUT"
  | "CANCELLED"
  | "APPROVAL_DECLINED"
  | "UNSANDBOXED_DECLINED"
  | "ALLOW_UNAVAILABLE"
  | "GRANT_UNAVAILABLE"
  | "IMPORT_INVALID"
  | "IO"
  | "TOOL_CHANGED";

export type McpWorkspaceAccess = "none" | "read" | "readWrite";

export type McpTransport =
  | {
      type: "stdio";
      program: string;
      args: string[];
      cwd: "dataDir" | "workspace";
    }
  | { type: "http"; url: string };

export interface McpSecretName {
  kind: "env" | "header";
  name: string;
}

export type McpSecretAction =
  { kind: "status" } | { kind: "save"; value: string } | { kind: "remove" };

export interface McpServerInput {
  id?: string;
  name: string;
  transport: McpTransport;
  secrets: McpSecretName[];
  workspaceAccess: McpWorkspaceAccess;
}

export interface McpServerTool {
  name: string;
  title: string | null;
  description: string;
  inputSchema: unknown;
  annotations: unknown;
  identity: string;
  rule: ToolRule;
  suggestedRule: ToolRule;
  changed: boolean;
  allowAvailable: boolean;
}

export interface McpServerView {
  id: string;
  name: string;
  transport: McpTransport;
  workspaceAccess: McpWorkspaceAccess;
  workspaceAccessUnavailable: string | null;
  enabled: boolean;
  status: "stopped" | "starting" | "ready" | "failed";
  sandboxed: boolean | null;
  sandboxLabel: string | null;
  error: McpError | null;
  stderr: string[];
  secrets: (McpSecretName & { set: boolean })[];
  tools: McpServerTool[];
}

export interface McpImportProposal {
  id: string;
  source: "claudeDesktop" | "cursor" | "vsCode" | "picked";
  definition: McpServerInput & { id: string };
  literalNames: McpSecretName[];
  unset: McpSecretName[];
  problems: string[];
  /** Shown before import; unlike `problems`, they do not block it. */
  warnings: string[];
}
