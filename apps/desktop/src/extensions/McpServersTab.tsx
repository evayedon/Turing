import type {
  McpError,
  McpImportProposal,
  McpSecretAction,
  McpSecretName,
  McpServerInput,
  McpServerView,
  McpWorkspaceAccess,
} from "@turing/contracts";
import { Plus, RefreshCw, Server, Upload } from "lucide-react";
import { useEffect, useState } from "react";
import { mcp } from "./mcp-ipc";
import { displayTarget, McpImportReview } from "./McpImportReview";
import { McpServerForm } from "./McpServerForm";
import { McpToolRules } from "./McpToolRules";

const errors: Record<McpError, string> = {
  INVALID_DEFINITION:
    "Check the server name, executable, arguments, and credential names.",
  INVALID_URL: "Use an HTTPS URL or a loopback HTTP URL without credentials.",
  INVALID_SECRET_NAME:
    "This credential name is unavailable for the selected transport.",
  CREDENTIAL_STORE:
    "Turing couldn’t access the operating system’s credential store.",
  SECRET_MISSING: "Set the server’s required credentials before starting it.",
  NOT_FOUND: "The server, tool, or import proposal is no longer available.",
  WORKSPACE_DENIED: "The workspace is no longer available.",
  TOO_MANY: "Turing has reached the limit for saved MCP servers.",
  START_FAILED:
    "The server failed to start. Check the executable and arguments.",
  INIT_TIMEOUT: "The server did not initialize in time.",
  SERVER_FAILED: "The server stopped unexpectedly.",
  PROTOCOL_ERROR: "The server returned an invalid MCP response.",
  CALL_TIMEOUT: "The MCP request timed out.",
  CANCELLED: "The MCP request was canceled.",
  APPROVAL_DECLINED: "Approval was declined.",
  UNSANDBOXED_DECLINED: "Turing did not start the server without a sandbox.",
  ALLOW_UNAVAILABLE:
    "Always allowing this tool requires a confirmed local sandbox.",
  GRANT_UNAVAILABLE:
    "Workspace access is unavailable for this server on this platform.",
  IMPORT_INVALID: "Turing couldn’t import this configuration.",
  IO: "Turing couldn’t read or save MCP settings.",
  TOOL_CHANGED: "This tool changed. Refresh the tool list and review it again.",
};

function errorMessage(error: unknown) {
  return typeof error === "string" && Object.hasOwn(errors, error)
    ? errors[error as McpError]
    : "Couldn’t complete the MCP action.";
}

const statuses = {
  stopped: "Stopped",
  starting: "Starting",
  ready: "Connected",
  failed: "Failed",
};

export function McpServersTab({ workspaceId }: { workspaceId: string }) {
  const [servers, setServers] = useState<McpServerView[]>();
  const [expanded, setExpanded] = useState<string>();
  const [form, setForm] = useState<McpServerInput | "new">();
  const [imports, setImports] = useState<McpImportProposal[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [announcement, setAnnouncement] = useState("");

  useEffect(() => {
    let active = true;
    void mcp.servers(workspaceId).then(
      (servers) => {
        if (active) setServers(servers);
      },
      (error: unknown) => {
        if (active) setError(errorMessage(error));
      },
    );
    return () => {
      active = false;
    };
  }, [workspaceId]);

  async function run(action: () => Promise<void>, refresh = false) {
    setBusy(true);
    setError(undefined);
    try {
      await action();
      if (refresh) setServers(await mcp.servers(workspaceId));
    } catch (error) {
      if (error !== "APPROVAL_DECLINED") setError(errorMessage(error));
      if (refresh) {
        // A failed discovery still updates the native session's diagnostic state.
        try {
          setServers(await mcp.servers(workspaceId));
        } catch {
          /* Keep the first error. */
        }
      }
    } finally {
      setBusy(false);
    }
  }

  function update(server: McpServerView) {
    setServers((current = []) => {
      const index = current.findIndex(({ id }) => id === server.id);
      return index < 0
        ? [...current, server]
        : current.map((item, i) => (i === index ? server : item));
    });
    setAnnouncement(
      `${server.name}: ${server.enabled ? statuses[server.status] : "Disabled"}.`,
    );
  }

  function startImport(pick: boolean) {
    void run(async () => {
      const proposals = await (pick ? mcp.pick() : mcp.scan());
      setImports(proposals);
      setAnnouncement(
        proposals.length
          ? `${proposals.length} import proposals.`
          : "No configurations found.",
      );
    });
  }

  return (
    <div className="extensions-panel mcp-panel" aria-busy={busy}>
      <div className="mcp-toolbar">
        <button
          className="quiet-button mcp-primary"
          type="button"
          disabled={busy || !!form}
          onClick={() => setForm("new")}
        >
          <Plus size={15} aria-hidden="true" /> Add server
        </button>
        <button
          className="quiet-button"
          type="button"
          disabled={busy}
          aria-label="Refresh MCP servers"
          onClick={() =>
            void run(async () => {
              setServers(await mcp.servers(workspaceId));
              setAnnouncement("MCP server status refreshed.");
            })
          }
        >
          <RefreshCw size={15} aria-hidden="true" />
        </button>
      </div>
      <div className="extension-actions">
        <button
          className="quiet-button"
          type="button"
          disabled={busy}
          onClick={() => startImport(false)}
        >
          Find configurations
        </button>
        <button
          className="quiet-button"
          type="button"
          disabled={busy}
          onClick={() => startImport(true)}
        >
          <Upload size={14} aria-hidden="true" /> Import file…
        </button>
      </div>
      <p role="status" className="mcp-secondary">
        {announcement ||
          (servers
            ? servers.length
              ? ""
              : "No MCP servers configured."
            : error
              ? ""
              : "Loading MCP servers…")}
      </p>
      {error && (
        <p role="alert" className="mcp-error">
          {error}
        </p>
      )}
      {form && (
        <McpServerForm
          key={form === "new" ? "new" : form.id}
          initial={form === "new" ? undefined : form}
          busy={busy}
          cancel={() => setForm(undefined)}
          save={(input) =>
            void run(async () => {
              const server = await mcp.save(workspaceId, input);
              setExpanded(server.id);
              setForm(undefined);
              setAnnouncement(`${server.name} saved.`);
            }, true)
          }
        />
      )}
      {imports.map((proposal) => (
        <McpImportReview
          key={proposal.id}
          proposal={proposal}
          busy={busy}
          cancel={() =>
            setImports((entries) =>
              entries.filter(({ id }) => id !== proposal.id),
            )
          }
          approve={(moveSecrets) =>
            void run(async () => {
              try {
                const server = await mcp.approveImport(
                  workspaceId,
                  proposal.id,
                  moveSecrets,
                );
                update(server);
                setExpanded(server.id);
              } finally {
                setImports((entries) =>
                  entries.filter(({ id }) => id !== proposal.id),
                );
              }
            }, true)
          }
        />
      ))}
      {servers?.length ? (
        <ul className="mcp-servers" aria-label="Configured MCP servers">
          {servers.map((server) => (
            <li key={server.id}>
              <details
                open={expanded === server.id}
                onToggle={(event) => {
                  const open = event.currentTarget.open;
                  setExpanded((current) =>
                    open
                      ? server.id
                      : current === server.id
                        ? undefined
                        : current,
                  );
                }}
              >
                <summary>
                  <Server size={16} aria-hidden="true" />
                  <strong>{server.name}</strong>
                  <span className="mcp-secondary">
                    {server.enabled ? statuses[server.status] : "Disabled"}
                  </span>
                </summary>
                <div className="mcp-server-body">
                  <code className="mcp-target">
                    {displayTarget(server.transport)}
                  </code>
                  {server.sandboxLabel && (
                    <p
                      className={
                        server.sandboxed === false
                          ? "mcp-error"
                          : "mcp-secondary"
                      }
                    >
                      {server.sandboxLabel}
                    </p>
                  )}
                  {server.error && (
                    <p className="mcp-error">{errorMessage(server.error)}</p>
                  )}
                  {!!server.stderr.length && (
                    <details>
                      <summary>Server diagnostics</summary>
                      <pre>{server.stderr.join("\n")}</pre>
                    </details>
                  )}
                  <div className="extension-actions">
                    <button
                      className="quiet-button"
                      type="button"
                      disabled={busy}
                      onClick={() =>
                        void run(
                          async () =>
                            update(
                              await mcp.enable(
                                workspaceId,
                                server.id,
                                !server.enabled,
                              ),
                            ),
                          true,
                        )
                      }
                    >
                      {server.enabled ? "Disable" : "Enable"}
                    </button>
                    <button
                      className="quiet-button"
                      type="button"
                      disabled={busy || !server.enabled}
                      onClick={() =>
                        void run(
                          async () =>
                            update(await mcp.restart(workspaceId, server.id)),
                          true,
                        )
                      }
                    >
                      Restart
                    </button>
                    <button
                      className="quiet-button"
                      type="button"
                      disabled={busy || !!form}
                      onClick={() =>
                        setForm({
                          id: server.id,
                          name: server.name,
                          transport: server.transport,
                          secrets: server.secrets.map(({ name, kind }) => ({
                            name,
                            kind,
                          })),
                          workspaceAccess: server.workspaceAccess,
                        })
                      }
                    >
                      Edit
                    </button>
                    <button
                      className="quiet-button"
                      type="button"
                      disabled={busy}
                      onClick={() =>
                        void run(async () => {
                          await mcp.remove(server.id);
                          setAnnouncement(`${server.name} removed.`);
                        }, true)
                      }
                    >
                      Remove…
                    </button>
                  </div>
                  {server.transport.type === "stdio" && (
                    <div className="mcp-fields">
                      <label>
                        Workspace access
                        <select
                          value={server.workspaceAccess}
                          disabled={busy}
                          onChange={(event) => {
                            const value = event.currentTarget
                              .value as McpWorkspaceAccess;
                            void run(
                              async () =>
                                update(
                                  await mcp.access(
                                    workspaceId,
                                    server.id,
                                    value,
                                  ),
                                ),
                              true,
                            );
                          }}
                        >
                          <option value="none">None</option>
                          <option
                            value="read"
                            disabled={!!server.workspaceAccessUnavailable}
                          >
                            Read only
                          </option>
                          <option
                            value="readWrite"
                            disabled={!!server.workspaceAccessUnavailable}
                          >
                            Read and write
                          </option>
                        </select>
                      </label>
                      {server.workspaceAccessUnavailable && (
                        <p className="mcp-secondary">
                          {server.workspaceAccessUnavailable}
                        </p>
                      )}
                    </div>
                  )}
                  {!!server.secrets.length && (
                    <section
                      className="mcp-fields"
                      aria-label="Server credentials"
                    >
                      <h3>Credentials</h3>
                      {server.secrets.map(({ kind, name, set }) => (
                        <SecretField
                          key={`${kind}:${name}`}
                          name={name}
                          set={set}
                          busy={busy}
                          change={(action) =>
                            void run(async () => {
                              const secret: McpSecretName = { kind, name };
                              await mcp.secret(server.id, secret, action);
                              setAnnouncement(
                                `${name} ${action.kind === "save" ? "saved" : "removed"}.`,
                              );
                            }, true)
                          }
                        />
                      ))}
                    </section>
                  )}
                  <section className="mcp-fields" aria-label="MCP tools">
                    <h3>Tools</h3>
                    <button
                      className="quiet-button"
                      type="button"
                      disabled={busy || !server.enabled}
                      onClick={() =>
                        void run(
                          async () =>
                            update(await mcp.tools(workspaceId, server.id)),
                          true,
                        )
                      }
                    >
                      {server.tools.length ? "Refresh tools" : "Discover tools"}
                    </button>
                    {!!server.tools.length && (
                      <McpToolRules
                        tools={server.tools}
                        disabled={busy || !server.enabled}
                        change={(tool, rule) =>
                          void run(
                            async () =>
                              update(
                                await mcp.rule(
                                  workspaceId,
                                  server.id,
                                  tool.name,
                                  tool.identity,
                                  rule,
                                ),
                              ),
                            true,
                          )
                        }
                      />
                    )}
                  </section>
                </div>
              </details>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function SecretField({
  name,
  set,
  busy,
  change,
}: {
  name: string;
  set: boolean;
  busy: boolean;
  change: (action: McpSecretAction) => void;
}) {
  return (
    <form
      className="mcp-fields"
      onSubmit={(event) => {
        event.preventDefault();
        const form = event.currentTarget;
        const value = new FormData(form).get("credential");
        form.reset();
        if (typeof value === "string" && value) change({ kind: "save", value });
      }}
    >
      <label>
        {name}{" "}
        <span className="mcp-secondary">{set ? "· Set" : "· Not set"}</span>
        <input
          type="password"
          name="credential"
          autoComplete="new-password"
          spellCheck={false}
          maxLength={8192}
          disabled={busy}
          required
        />
      </label>
      <div className="extension-actions">
        <button className="quiet-button" type="submit" disabled={busy}>
          {set ? "Replace value" : "Save value"}
        </button>
        {set && (
          <button
            className="quiet-button"
            type="button"
            disabled={busy}
            onClick={() => change({ kind: "remove" })}
          >
            Remove value
          </button>
        )}
      </div>
    </form>
  );
}
