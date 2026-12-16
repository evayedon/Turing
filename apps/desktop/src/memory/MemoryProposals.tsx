import { Evidence } from "./Evidence";
import type { MemoryProposal, MemoryView } from "@turing/contracts";
import { TriangleAlert } from "lucide-react";
import { useId, useState } from "react";
import { memory } from "./memory-ipc";
import type { Act } from "./MemoryPanel";

const textOf = (proposal: MemoryProposal) =>
  "brief" in proposal.change
    ? proposal.change.brief.text
    : proposal.change.lesson.text;

const titleOf = (proposal: MemoryProposal) =>
  "brief" in proposal.change
    ? `Brief · ${proposal.change.brief.section}`
    : `Lesson · ${proposal.change.lesson.kind}`;

export function MemoryProposals({
  view,
  workspaceId,
  act,
}: {
  view: MemoryView;
  workspaceId: string;
  act: Act;
}) {
  if (view.proposals.length === 0)
    return <p className="memory-muted memory-pad">No proposals to review.</p>;
  return (
    <ul className="memory-list" aria-label="Proposals">
      {view.proposals.map((proposal) => (
        <Proposal
          key={proposal.id}
          proposal={proposal}
          workspaceId={workspaceId}
          act={act}
        />
      ))}
    </ul>
  );
}

function Proposal({
  proposal,
  workspaceId,
  act,
}: {
  proposal: MemoryProposal;
  workspaceId: string;
  act: Act;
}) {
  const id = useId();
  const [edit, setEdit] = useState<string>();
  const approve = (edited: string | undefined) =>
    void act(
      (expected) =>
        memory.approveProposal(
          workspaceId,
          expected,
          proposal.id,
          edited === undefined
            ? null
            : "brief" in proposal.change
              ? { brief: { ...proposal.change.brief, text: edited } }
              : { lesson: { ...proposal.change.lesson, text: edited } },
        ),
      "Proposal approved.",
    );
  return (
    <li className="memory-card">
      <strong>{titleOf(proposal)}</strong>
      <p className="memory-muted">From {proposal.origin}</p>
      {"lesson" in proposal.change && (
        <>
          <p className="memory-muted">
            Scope ·{" "}
            {[
              ...proposal.change.lesson.scope.paths,
              ...proposal.change.lesson.scope.symbols,
            ].join(", ") || "Entire project"}
          </p>
          {proposal.change.lesson.evidence.map((ref) => (
            <Evidence key={ref} workspaceId={workspaceId} id={ref} />
          ))}
        </>
      )}
      {proposal.flags.length > 0 && (
        <ul className="memory-flags" aria-label="Warnings">
          {proposal.flags.map((flag) => (
            <li key={flag}>
              <TriangleAlert size={13} aria-hidden="true" /> {flag}
            </li>
          ))}
        </ul>
      )}
      {edit === undefined ? (
        <p>{textOf(proposal)}</p>
      ) : (
        <>
          <label htmlFor={id}>Proposed text</label>
          <textarea
            id={id}
            rows={3}
            value={edit}
            onChange={(event) => setEdit(event.target.value)}
          />
        </>
      )}
      <div className="memory-actions">
        {edit === undefined ? (
          <>
            <button
              className="quiet-button"
              type="button"
              onClick={() => approve(undefined)}
            >
              Approve
            </button>
            <button
              className="quiet-button"
              type="button"
              onClick={() => setEdit(textOf(proposal))}
            >
              Edit and approve
            </button>
          </>
        ) : (
          <>
            <button
              className="quiet-button"
              type="button"
              onClick={() => approve(edit)}
            >
              Approve edited
            </button>
            <button
              className="quiet-button"
              type="button"
              onClick={() => setEdit(undefined)}
            >
              Cancel edit
            </button>
          </>
        )}
        <button
          className="quiet-button"
          type="button"
          onClick={() =>
            void act(
              () => memory.dismissProposal(workspaceId, proposal.id),
              "Proposal dismissed.",
            )
          }
        >
          Dismiss
        </button>
      </div>
    </li>
  );
}
