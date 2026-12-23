import { CheckEditor } from "./CheckEditor";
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
  // Flagged proposals (credential, safety, shortened, dropped path) stay for one-by-one review.
  // shortcut: approvals are sent one at a time, so a failure part-way keeps the earlier ones;
  // add a batch command if that needs to be all or nothing.
  const clean = view.proposals.filter((p) => p.flags.length === 0);
  const flagged = view.proposals.length - clean.length;
  const approveAll = () =>
    void act(
      view.memoryId,
      async (expected) => {
        let result: MemoryView | undefined;
        for (const proposal of clean) {
          result = await memory.approveProposal(
            workspaceId,
            result
              ? { memoryId: result.memoryId, version: result.version }
              : expected,
            proposal.id,
            null,
          );
        }
        if (!result) throw new Error("nothing to approve");
        return result;
      },
      `Approved ${clean.length} proposals.`,
    );
  return (
    <>
      {clean.length > 1 && (
        <div className="memory-card">
          <p className="memory-muted">
            {flagged > 0
              ? `${flagged} with warnings must be reviewed one by one.`
              : "None of these proposals has a warning."}
          </p>
          <div className="memory-actions">
            <button className="quiet-button" type="button" onClick={approveAll}>
              Approve all {clean.length} without warnings
            </button>
          </div>
        </div>
      )}
      <ul className="memory-list" aria-label="Proposals">
        {view.proposals.map((proposal) => (
          <Proposal
            key={proposal.id}
            proposal={proposal}
            workspaceId={workspaceId}
            memoryId={view.memoryId}
            act={act}
          />
        ))}
      </ul>
    </>
  );
}

function Proposal({
  proposal,
  workspaceId,
  memoryId,
  act,
}: {
  proposal: MemoryProposal;
  workspaceId: string;
  /** The memory this proposal was rendered for; every write names it. */
  memoryId: string | null;
  act: Act;
}) {
  const id = useId();
  const suggested =
    "lesson" in proposal.change ? proposal.change.lesson.command : undefined;
  const [command, setCommand] = useState(suggested?.join("\n") ?? "");
  const [edit, setEdit] = useState<string>();
  const approve = (edited: string | undefined) =>
    void act(
      memoryId,
      (expected) =>
        memory.approveProposal(
          workspaceId,
          expected,
          proposal.id,
          edited === undefined
            ? null
            : "brief" in proposal.change
              ? { brief: { ...proposal.change.brief, text: edited } }
              : {
                  lesson: {
                    ...proposal.change.lesson,
                    text: edited,
                    ...(suggested ? { command: command.split("\n") } : {}),
                  },
                },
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
      {suggested &&
        (edit === undefined ? (
          <section className="proposed-check">
            <strong>Suggested check</strong>
            <pre>{JSON.stringify(suggested)}</pre>
            <small>Requires plan approval on every task.</small>
          </section>
        ) : (
          <CheckEditor value={command} onChange={setCommand} />
        ))}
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
              disabled={!!suggested && !command.trim()}
              onClick={() => approve(edit)}
            >
              Approve edited
            </button>
            <button
              className="quiet-button"
              type="button"
              onClick={() => {
                setCommand(suggested?.join("\n") ?? "");
                setEdit(undefined);
              }}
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
              memoryId,
              (expected) =>
                memory.dismissProposal(workspaceId, expected, proposal.id),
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
