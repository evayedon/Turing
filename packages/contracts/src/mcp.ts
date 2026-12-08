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
