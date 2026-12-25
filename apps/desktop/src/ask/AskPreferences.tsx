import { useEffect, useId, useRef, useState } from "react";
import type { FormEvent } from "react";
import { Gauge, Server } from "lucide-react";
import {
  MAX_DAILY_TOKENS,
  loadProjectAsk,
  localDay,
  parseDailyLimit,
  validLocalAddress,
} from "./ask-history";
import type { AskPreferences, CloudBudget, LocalServer } from "./ask-history";
import { askErrorMessage } from "./ask-errors";
import { memory } from "../memory/memory-ipc";
import { memoryChanged } from "../memory/memory-events";

export function AskProjectPreferences({
  workspaceId,
  workspacePath,
  modelId,
  preferences,
  retain,
  disabled,
  save,
  setRetention,
  clear,
}: {
  workspaceId?: string;
  workspacePath?: string;
  modelId: string;
  preferences: AskPreferences;
  retain: boolean;
  disabled: boolean;
  save: (preferences: AskPreferences) => boolean;
  setRetention: (enabled: boolean) => void;
  clear: () => void;
}) {
  const field = useId();
  const [conventions, setConventions] = useState(preferences.conventions);
  const [bound, setBound] = useState(false);
  const [moved, setMoved] = useState("");
  const [moving, setMoving] = useState(false);
  const pending = useRef<{ id: string; text: string }>(undefined);
  const latest = useRef({ conventions, modelId, save });
  useEffect(() => {
    latest.current = { conventions, modelId, save };
  });

  // Memory is the source of truth: clear the Ask field only for a proposal
  // that was approved (it appears in the log), never a dismissed one.
  useEffect(() => {
    if (!workspaceId) return;
    let current = true;
    const check = async () => {
      try {
        const view = await memory.state(workspaceId);
        if (!current) return;
        setBound(view?.status === "bound");
        const move = pending.current;
        if (!move || !view || view.proposals.some(({ id }) => id === move.id))
          return;
        pending.current = undefined;
        setMoving(false);
        if (!view.memoryId) return;
        const log = await memory.history(workspaceId, view.memoryId);
        if (!current) return;
        if (!log.some((entry) => entry.proposal === move.id)) {
          setMoved("");
          return;
        }
        const now = latest.current;
        const saved = loadProjectAsk(workspacePath).preferences.conventions;
        if (saved !== move.text || now.conventions !== move.text) return;
        if (now.save({ modelId: now.modelId, conventions: "" })) {
          setConventions("");
          setMoved("Moved to project memory.");
        }
      } catch {
        // Memory unavailable: keep the conventions as they are.
      }
    };
    const run = () => void check();
    run();
    window.addEventListener("focus", run);
    window.addEventListener(memoryChanged, run);
    return () => {
      current = false;
      window.removeEventListener("focus", run);
      window.removeEventListener(memoryChanged, run);
    };
  }, [workspaceId, workspacePath]);

  async function moveToMemory(id: string) {
    const text = conventions;
    setMoving(true);
    try {
      const before = await memory.state(id);
      const after = await memory.proposeConventions(
        id,
        before.memoryId,
        text.trim(),
      );
      const known = new Set(before.proposals.map((proposal) => proposal.id));
      const created = after.proposals.find(
        (proposal) =>
          proposal.origin === "Ask conventions" && !known.has(proposal.id),
      );
      if (!created) throw new Error("no proposal");
      pending.current = { id: created.id, text };
      setMoved("Review the proposal in Memory to finish moving.");
    } catch {
      setMoved("Couldn't propose these conventions.");
      setMoving(false);
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    save({ modelId, conventions: conventions.trim() });
  }

  return (
    <details className="ask-credentials">
      <summary>Project preferences and history</summary>
      <form className="ask-form" onSubmit={submit}>
        <label htmlFor={field}>Project conventions</label>
        <textarea
          id={field}
          rows={2}
          value={conventions}
          maxLength={256}
          onChange={(event) => setConventions(event.target.value)}
        />
        {moved && <p role="status">{moved}</p>}
        <p>
          Saved conventions accompany questions, including in the cloud sharing
          preview.
        </p>
        <div className="ask-actions">
          <button type="submit" disabled={disabled}>
            Save conventions
          </button>
          {workspaceId && bound && conventions.trim() && (
            <button
              type="button"
              disabled={disabled || moving}
              onClick={() => void moveToMemory(workspaceId)}
            >
              Move to project memory
            </button>
          )}
        </div>
      </form>
      <label>
        <input
          type="checkbox"
          checked={retain}
          disabled={disabled}
          onChange={(event) => setRetention(event.target.checked)}
        />
        Keep the last 20 completed answers for this folder on this device
      </label>
      <div className="ask-actions">
        <button type="button" disabled={disabled} onClick={clear}>
          Clear conversation
        </button>
      </div>
    </details>
  );
}

export function AskLocalServer({
  server,
  disabled,
  save,
}: {
  server: LocalServer;
  disabled: boolean;
  save: (server: LocalServer) => void;
}) {
  const addressField = useId();
  const modelField = useId();
  const [address, setAddress] = useState(server.address);
  const [model, setModel] = useState(server.model);
  const [error, setError] = useState("");

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!validLocalAddress(address.trim())) {
      setError(askErrorMessage("INVALID_LOCAL_SERVER"));
      return;
    }
    setError("");
    save({ address: address.trim(), model: model.trim() });
  }

  return (
    <details className="ask-credentials">
      <summary>
        <Server size={13} aria-hidden="true" />
        Local server · {server.address}
        {server.model ? ` · ${server.model}` : ""}
      </summary>
      <form onSubmit={submit}>
        <label htmlFor={addressField}>Local server address</label>
        <input
          id={addressField}
          value={address}
          maxLength={32}
          autoComplete="off"
          spellCheck={false}
          required
          disabled={disabled}
          onChange={(event) => setAddress(event.target.value)}
        />
        <label htmlFor={modelField}>Local model name (optional)</label>
        <input
          id={modelField}
          value={model}
          maxLength={256}
          autoComplete="off"
          spellCheck={false}
          disabled={disabled}
          onChange={(event) => setModel(event.target.value)}
        />
        <p>
          Loopback only. llama-server 127.0.0.1:8080, Ollama 127.0.0.1:11434
          (model name required), LM Studio 127.0.0.1:1234.
        </p>
        <div className="ask-actions">
          <button type="submit" disabled={disabled}>
            Save local server
          </button>
        </div>
      </form>
      {error && (
        <p className="ask-error" role="alert">
          {error}
        </p>
      )}
    </details>
  );
}

export function budgetUsage(budget: CloudBudget) {
  const used = budget.days[localDay()] ?? 0;
  const amount =
    budget.limit === undefined
      ? `${used.toLocaleString()} tokens`
      : `${used.toLocaleString()} of ${budget.limit.toLocaleString()} tokens`;
  return {
    amount,
    exceeded: budget.limit !== undefined && used >= budget.limit,
    text: `Today: ${amount} (measured)`,
  };
}

export function AskCloudBudget({
  budget,
  save,
}: {
  budget: CloudBudget;
  save: (limit: number | undefined) => void;
}) {
  const field = useId();
  const [limit, setLimit] = useState(budget.limit?.toString() ?? "");
  const [error, setError] = useState("");

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const parsed = parseDailyLimit(limit);
    if (parsed === null) {
      setError(
        `Enter a whole number of tokens from 1 to ${MAX_DAILY_TOKENS.toLocaleString()}, or leave it empty for no limit.`,
      );
      return;
    }
    setError("");
    setLimit(parsed?.toString() ?? "");
    save(parsed);
  }

  return (
    <details className="ask-credentials">
      <summary>
        <Gauge size={13} aria-hidden="true" />
        Cloud budget · {budgetUsage(budget).text}
      </summary>
      <form onSubmit={submit}>
        <label htmlFor={field}>Daily token limit (optional)</label>
        <input
          id={field}
          value={limit}
          inputMode="numeric"
          maxLength={16}
          autoComplete="off"
          onChange={(event) => setLimit(event.target.value)}
        />
        <p>
          Counts input and output tokens that the cloud provider reports for
          cloud answers on this device. Turing asks before sending once
          today&apos;s limit is used.
        </p>
        <div className="ask-actions">
          <button type="submit">Save budget</button>
        </div>
      </form>
      {error && (
        <p className="ask-error" role="alert">
          {error}
        </p>
      )}
    </details>
  );
}
