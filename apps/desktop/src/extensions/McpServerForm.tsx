import type {
  McpServerInput,
  McpTransport,
  McpWorkspaceAccess,
} from "@turing/contracts";
import { useId, useState } from "react";

export function McpServerForm({
  initial,
  busy,
  cancel,
  save,
}: {
  initial?: McpServerInput;
  busy: boolean;
  cancel: () => void;
  save: (input: McpServerInput) => void;
}) {
  const label = useId();
  const [name, setName] = useState(initial?.name ?? "");
  const [type, setType] = useState<McpTransport["type"]>(
    initial?.transport.type ?? "stdio",
  );
  const [program, setProgram] = useState(
    initial?.transport.type === "stdio" ? initial.transport.program : "",
  );
  const [args, setArgs] = useState(
    initial?.transport.type === "stdio"
      ? initial.transport.args.join("\n")
      : "",
  );
  const [url, setUrl] = useState(
    initial?.transport.type === "http" ? initial.transport.url : "",
  );
  const kind = type === "stdio" ? "env" : "header";
  const [names, setNames] = useState({
    env:
      initial?.secrets
        .filter((secret) => secret.kind === "env")
        .map(({ name }) => name)
        .join("\n") ?? "",
    header:
      initial?.secrets
        .filter((secret) => secret.kind === "header")
        .map(({ name }) => name)
        .join("\n") ?? "",
  });
  const workspaceAccess: McpWorkspaceAccess =
    initial?.workspaceAccess ?? "none";
  const [cwd, setCwd] = useState(
    initial?.transport.type === "stdio" ? initial.transport.cwd : "dataDir",
  );

  return (
    <section className="extension-preview" aria-labelledby={label}>
      <h3 id={label}>{initial ? "Edit server" : "Add MCP server"}</h3>
      <form
        className="mcp-form"
        onSubmit={(event) => {
          event.preventDefault();
          if (!name.trim() || !(type === "http" ? url.trim() : program.trim()))
            return;
          save({
            id: initial?.id,
            name: name.trim(),
            transport:
              type === "http"
                ? { type, url: url.trim() }
                : {
                    type,
                    program: program.trim(),
                    args: args === "" ? [] : args.split("\n"),
                    cwd: workspaceAccess === "none" ? "dataDir" : cwd,
                  },
            secrets: names[kind]
              .split("\n")
              .map((name) => name.trim())
              .filter(Boolean)
              .map((name) => ({ kind, name })),
            workspaceAccess: type === "http" ? "none" : workspaceAccess,
          });
        }}
      >
        <fieldset disabled={busy} className="mcp-fields">
          <label>
            Name
            <input
              value={name}
              onChange={(event) => setName(event.currentTarget.value)}
              maxLength={80}
              required
            />
          </label>
          <label>
            Transport
            <select
              value={type}
              onChange={(event) =>
                setType(event.currentTarget.value === "http" ? "http" : "stdio")
              }
            >
              <option value="stdio">Local process (stdio)</option>
              <option value="http">Remote HTTP</option>
            </select>
          </label>
          {type === "stdio" ? (
            <>
              <label>
                Executable
                <input
                  value={program}
                  onChange={(event) => setProgram(event.currentTarget.value)}
                  placeholder="node"
                  required
                />
              </label>
              <label>
                Arguments <span className="mcp-secondary">(one per line)</span>
                <textarea
                  rows={3}
                  value={args}
                  onChange={(event) => setArgs(event.currentTarget.value)}
                />
              </label>
              {initial && workspaceAccess !== "none" && (
                <label>
                  Working directory
                  <select
                    value={cwd}
                    onChange={(event) =>
                      setCwd(
                        event.currentTarget.value === "workspace"
                          ? "workspace"
                          : "dataDir",
                      )
                    }
                  >
                    <option value="dataDir">Server data folder</option>
                    <option value="workspace">Workspace folder</option>
                  </select>
                </label>
              )}
            </>
          ) : (
            <label>
              Server URL
              <input
                type="url"
                value={url}
                onChange={(event) => setUrl(event.currentTarget.value)}
                placeholder="https://example.com/mcp"
                required
              />
            </label>
          )}
          <label>
            {kind === "env" ? "Environment variable names" : "Header names"}
            <textarea
              rows={2}
              value={names[kind]}
              onChange={(event) =>
                setNames({ ...names, [kind]: event.currentTarget.value })
              }
            />
          </label>
          <p className="mcp-secondary">
            One name per line. Add values after saving.
          </p>
          <div className="extension-actions">
            <button className="quiet-button" type="button" onClick={cancel}>
              Cancel
            </button>
            <button className="quiet-button mcp-primary" type="submit">
              Review and save…
            </button>
          </div>
        </fieldset>
      </form>
    </section>
  );
}
