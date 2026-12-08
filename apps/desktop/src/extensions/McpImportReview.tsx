import type { McpImportProposal, McpTransport } from "@turing/contracts";
import { useState } from "react";

export function displayTarget(transport: McpTransport) {
  return transport.type === "http"
    ? transport.url
    : [transport.program, ...transport.args]
        .map((part) => JSON.stringify(part))
        .join(" ");
}

const sources = {
  claudeDesktop: "Claude Desktop",
  cursor: "Cursor",
  vsCode: "VS Code",
  picked: "Selected file",
};

export function McpImportReview({
  proposal,
  busy,
  approve,
  cancel,
}: {
  proposal: McpImportProposal;
  busy: boolean;
  approve: (moveSecrets: boolean) => void;
  cancel: () => void;
}) {
  const [moveSecrets, setMoveSecrets] = useState(false);
  const { definition } = proposal;
  return (
    <section
      className="extension-preview"
      aria-label={`Review import for ${definition.name}`}
    >
      <h3>{definition.name}</h3>
      <p>{sources[proposal.source]}</p>
      <code className="mcp-target">{displayTarget(definition.transport)}</code>
      {!!definition.secrets.length && (
        <p>
          Credential names ·{" "}
          {definition.secrets.map(({ name }) => name).join(", ")}
        </p>
      )}
      {!!proposal.unset.length && (
        <p>
          Needs values · {proposal.unset.map(({ name }) => name).join(", ")}
        </p>
      )}
      {!!proposal.problems.length && (
        <ul>
          {proposal.problems.map((problem, index) => (
            <li key={index}>{problem}</li>
          ))}
        </ul>
      )}
      {!!proposal.warnings.length && (
        <ul aria-label="Warnings">
          {proposal.warnings.map((warning, index) => (
            <li key={index}>{warning}</li>
          ))}
        </ul>
      )}
      {!!proposal.literalNames.length && (
        <label className="mcp-check">
          <input
            type="checkbox"
            checked={moveSecrets}
            disabled={busy || !!proposal.problems.length}
            onChange={(event) => setMoveSecrets(event.currentTarget.checked)}
          />
          Save available values in the credential store
        </label>
      )}
      <div className="extension-actions">
        <button
          className="quiet-button"
          type="button"
          disabled={busy}
          onClick={cancel}
        >
          Skip
        </button>
        <button
          className="quiet-button mcp-primary"
          type="button"
          disabled={busy || !!proposal.problems.length}
          onClick={() => approve(moveSecrets)}
        >
          Review and import…
        </button>
      </div>
    </section>
  );
}
