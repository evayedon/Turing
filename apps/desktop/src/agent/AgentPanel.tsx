import { TaskHistory } from "./TaskHistory";
import { AgentReview, RollbackIssues } from "./AgentReview";
import { useEffect, useId, useRef, useState } from "react";
import type { AgentEvent, AgentRequest } from "@turing/contracts";
import { budgetUsage } from "../ask/AskPreferences";
import { loadCloudBudget } from "../ask/ask-history";
import { cloudModels, isCloudModel, providerNameOf } from "../ask/ask-ipc";
import { useAgentTask } from "./use-agent-task";
import "./agent-panel.css";

type Plan = Extract<AgentEvent, { kind: "plan" }>;

export function AgentPanel({
  workspaceId,
  workspacePath,
  dirtyPaths,
  openFile,
  activeChanged,
  refreshFile,
  openLesson,
}: {
  workspaceId: string;
  workspacePath?: string | undefined;
  dirtyPaths: string[];
  openFile?: (path: string) => void;
  refreshFile?: (path: string, content: string) => void;
  activeChanged: (busy: boolean) => void;
  openLesson?: (id: string) => void;
}) {
  const agent = useAgentTask(workspaceId, dirtyPaths, refreshFile);
  const { state } = agent;
  const [task, setTask] = useState("");
  const [submitted, setSubmitted] = useState("");
  const [history, setHistory] = useState<{ prompt: string; status: string }[]>(
    [],
  );
  const [model, setModel] = useState<AgentRequest["modelId"]>(
    "openrouter-qwen3-coder",
  );
  const [confirmation, setConfirmation] = useState<string>();
  const provider = providerNameOf(model);
  const busy =
    state.phase === "planning" ||
    state.phase === "awaitingPlan" ||
    state.phase === "executing" ||
    state.phase === "review";
  const finished = state.entries.find((event) => event.kind === "finished");
  const status = finished
    ? finished.outcome === "keep"
      ? state.review?.files.length === 0
        ? "Finished without file changes"
        : "Changes kept"
      : finished.report?.complete === false
        ? "Rollback incomplete"
        : "Changes rolled back"
    : agent.stopping
      ? "Stopping agent…"
      : state.review?.reason.kind === "cancelled" || state.error === "CANCELLED"
        ? "Agent stopped"
        : {
            idle: "",
            planning: "Planning…",
            awaitingPlan: "Awaiting plan approval",
            executing:
              state.entries.at(-1)?.kind === "verifying"
                ? "Running tests…"
                : "Agent working…",
            review: "Ready for review",
            finished: "Agent finished",
            failed: errorMessage(state.error, provider),
          }[state.phase];
  const field = useId();
  const select = useId();
  const activity = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const panel = activity.current;
    if (panel) panel.scrollTop = panel.scrollHeight;
  }, [submitted, state.phase]);

  function start() {
    const prompt = task.trim();
    if (!agent.start(prompt, model)) return;
    activeChanged(true);
    if (submitted)
      setHistory((previous) =>
        [...previous, { prompt: submitted, status }].slice(-10),
      );
    setSubmitted(prompt);
    setTask("");
    setConfirmation(undefined);
  }
  // Keep the mode locked until the task no longer has a live decision.
  useEffect(() => {
    activeChanged(busy);
  }, [activeChanged, busy]);

  return (
    <section className="agent-panel" aria-label="Supervised agent">
      <TaskHistory
        key={workspacePath}
        path={workspacePath}
        state={state}
        prompt={submitted}
      />
      <div className="agent-activity" ref={activity}>
        {history.map((entry, index) => (
          <div className="agent-turn" key={index}>
            <p className="agent-prompt">{entry.prompt}</p>
            <p className="agent-status">{entry.status}</p>
          </div>
        ))}
        {submitted && <p className="agent-prompt">{submitted}</p>}
        <p role="status" className="agent-status">
          {status}
        </p>
        {agent.learning && (
          <div className="learn-notice" role="status">
            {agent.learning}{" "}
            {agent.learning === "Proposal ready." && openLesson && (
              <button
                type="button"
                className="quiet-button"
                onClick={() => openLesson("proposals")}
              >
                Review proposal
              </button>
            )}
          </div>
        )}
        {agent.actionError && <p role="alert">{agent.actionError}</p>}

        {state.phase === "review" && state.review && state.taskId && (
          <AgentReview
            taskId={state.taskId}
            workspaceId={workspaceId}
            openLesson={openLesson}
            review={state.review}
            onDecide={agent.review}
          />
        )}
        {finished && <RollbackIssues report={finished.report} />}
        {state.phase === "awaitingPlan" && state.plan && (
          <PlanCard
            key={state.taskId}
            plan={state.plan}
            submitting={agent.submitting || agent.stopping}
            submit={agent.submitPlan}
          />
        )}
        {state.entries.length > 0 && (
          <details className="agent-activity-log">
            <summary>Activity details</summary>
            <Timeline
              events={state.entries}
              openFile={openFile}
              provider={provider}
            />
          </details>
        )}
      </div>
      <form
        className="agent-composer"
        onSubmit={(event) => {
          event.preventDefault();
          if (!task.trim() || busy) return;
          const budget = budgetUsage(loadCloudBudget());
          if (isCloudModel(model) && budget.exceeded && !confirmation) {
            setConfirmation(budget.amount);
            return;
          }
          start();
        }}
      >
        {confirmation && (
          <div role="group" aria-label="Cloud budget reached">
            <p>Today&apos;s cloud budget is used: {confirmation}.</p>
            <button type="button" onClick={() => setConfirmation(undefined)}>
              Cancel
            </button>
            <button type="submit">Start anyway</button>
          </div>
        )}
        <label htmlFor={field}>Describe a feature</label>
        <textarea
          id={field}
          placeholder={
            submitted ? "Describe the next task" : "Describe what to change"
          }
          rows={3}
          maxLength={4000}
          value={task}
          disabled={busy}
          onChange={(event) => {
            setTask(event.currentTarget.value);
            setConfirmation(undefined);
          }}
        />
        <div className="agent-controls">
          <label className="visually-hidden" htmlFor={select}>
            Agent model
          </label>
          <select
            id={select}
            value={model}
            disabled={busy}
            onChange={(event) => {
              const next = event.currentTarget.value;
              setModel(isCloudModel(next) ? next : "llama.cpp");
              setConfirmation(undefined);
            }}
          >
            {cloudModels.map((option) => (
              <option key={option.id} value={option.id}>
                {option.label}
              </option>
            ))}
            <option value="llama.cpp">llama.cpp</option>
          </select>
          {busy && state.phase !== "review" ? (
            <button
              type="button"
              onClick={agent.stop}
              disabled={agent.stopping}
            >
              Stop
            </button>
          ) : (
            <button
              type="submit"
              disabled={busy || !task.trim() || !!confirmation}
            >
              Start agent
            </button>
          )}
        </div>
      </form>
    </section>
  );
}

function verificationArgs(value: string) {
  const command = value.trim();
  if (!command) return null;
  const test = /^(npm|pnpm|yarn|bun) +test$/.exec(command);
  if (test) return [test[1], "test"];
  return value.replace(/\r\n/g, "\n").split("\n");
}

function PlanCard({
  plan,
  submitting,
  submit,
}: {
  plan: Plan;
  submitting: boolean;
  submit: ReturnType<typeof useAgentTask>["submitPlan"];
}) {
  const [verification, setVerification] = useState(() =>
    plan.verification?.length === 1
      ? (verificationArgs(plan.verification[0])?.join("\n") ?? "")
      : (plan.verification?.join("\n") ?? ""),
  );
  const [checks, setChecks] = useState(() => {
    const seen = new Set([JSON.stringify(verificationArgs(verification))]);
    return (plan.lessonChecks ?? []).map(({ lessonId, text, command }) => {
      const key = JSON.stringify(command);
      const included = !seen.has(key);
      seen.add(key);
      return {
        id: lessonId,
        source: text,
        value: command.join("\n"),
        included,
      };
    });
  });
  const primary = verificationArgs(verification);
  const included = checks.filter((c) => c.included);
  const count = Number(!!primary) + included.length;
  const invalid = count > 6 || included.some((c) => !c.value.trim());
  const updateCheck = (
    id: string,
    change: { included?: boolean; value?: string },
  ) =>
    setChecks((current) =>
      current.map((c) => (c.id === id ? { ...c, ...change } : c)),
    );
  const [network, setNetwork] = useState(false);
  const field = useId();
  return (
    <form
      className="agent-plan"
      onSubmit={(event) => {
        event.preventDefault();
        if (invalid) return;
        void submit({
          verification: primary,
          ...(included.length
            ? {
                additionalVerification: included.map((c) =>
                  c.value.split("\n"),
                ),
              }
            : {}),
          allowNetwork: network,
        });
      }}
    >
      <h3>{plan.plan.summary}</h3>
      <ol>
        {plan.plan.steps.map((step, i) => (
          <li key={i}>{step}</li>
        ))}
      </ol>
      {plan.plan.files.length > 0 && (
        <ul aria-label="Expected files">
          {plan.plan.files.map((file, i) => (
            <li key={i}>
              <code>{file}</code>
            </li>
          ))}
        </ul>
      )}
      {plan.mcpTools?.length > 0 && (
        <details>
          <summary>MCP tools in this plan</summary>
          <ul>
            {plan.mcpTools.map((tool) => (
              <li key={tool.function}>
                {tool.server} · <code>{tool.tool}</code> ·{" "}
                {tool.rule === "allow"
                  ? "Allow"
                  : tool.rule === "off"
                    ? "Off"
                    : "Ask"}
              </li>
            ))}
          </ul>
        </details>
      )}
      <p>
        {plan.limits.modelCalls} model calls · {plan.limits.toolCalls} tool
        calls · {plan.limits.totalTokens.toLocaleString()} tokens ·{" "}
        {plan.limits.wallClockSecs}s total · {plan.limits.commandSecs}s per
        command
      </p>
      {plan.cloud && (
        <p>
          {plan.cloud.provider} · {plan.cloud.model} ·{" "}
          {plan.cloud.maxTokens.toLocaleString()} token cap
        </p>
      )}
      <div className="verification-heading">
        <strong>Verification</strong>
        <span>{count} of 6</span>
      </div>
      <label htmlFor={field}>Verification command</label>
      <textarea
        id={field}
        rows={4}
        value={verification}
        disabled={submitting}
        onChange={(e) => setVerification(e.currentTarget.value)}
      />
      <small>
        Enter the program first, then one argument per line. Checks run in the
        order shown. Each task needs your approval.
      </small>
      {checks.map((check, index) => (
        <div className="plan-check" key={check.id}>
          <label>
            <input
              type="checkbox"
              checked={check.included}
              disabled={submitting}
              onChange={(e) =>
                updateCheck(check.id, { included: e.currentTarget.checked })
              }
            />
            {check.source ? "Added by lesson" : "Additional check"} {index + 1}
          </label>
          {check.source && <p>{check.source}</p>}
          <textarea
            aria-label={`Check ${index + 1} command`}
            spellCheck={false}
            rows={Math.min(5, Math.max(2, check.value.split("\n").length))}
            value={check.value}
            disabled={!check.included || submitting}
            onChange={(e) =>
              updateCheck(check.id, { value: e.currentTarget.value })
            }
          />
          {!check.included && <small>Excluded from this task</small>}
        </div>
      ))}
      <button
        type="button"
        className="add-plan-check"
        disabled={count >= 6 || submitting}
        onClick={() => {
          const id = crypto.randomUUID();
          setChecks((current) => [
            ...current,
            { id, source: "", value: "", included: true },
          ]);
        }}
      >
        + Add check
      </button>
      {invalid && (
        <p role="alert">
          {count > 6
            ? "Select up to six commands for this task."
            : "Enter a command or uncheck the empty check."}
        </p>
      )}
      <label>
        <input
          type="checkbox"
          role="switch"
          checked={network}
          disabled={submitting}
          onChange={(e) => setNetwork(e.currentTarget.checked)}
        />{" "}
        Allow network for tests
      </label>
      <button type="submit" disabled={submitting || invalid}>
        Review and approve…
      </button>
    </form>
  );
}

function Timeline({
  events,
  openFile,
  provider,
}: {
  events: AgentEvent[];
  openFile?: (path: string) => void;
  provider?: string;
}) {
  const rows = [];
  for (let i = 0; i < events.length; i++) {
    const event = events[i];
    if (event.kind === "read") {
      const reads = [event];
      const first = i;
      while (events[i + 1]?.kind === "read") {
        const next = events[++i];
        if (next.kind === "read") reads.push(next);
      }
      rows.push(
        <li key={first}>
          <details>
            <summary>
              Read {reads.length} {reads.length === 1 ? "file" : "files"}
            </summary>
            <ul>
              {reads.map((read, n) => (
                <li key={n}>
                  {read.relativePath}:{read.startLine}–{read.endLine}
                </li>
              ))}
            </ul>
          </details>
        </li>,
      );
      continue;
    }
    switch (event.kind) {
      case "plan":
        rows.push(<li key={i}>Plan proposed · {event.plan.summary}</li>);
        break;
      case "executing":
        rows.push(
          <li key={i}>
            {event.sandbox.sandboxed
              ? event.sandbox.label
              : "Tests are not sandboxed on this machine."}
            {!event.sandbox.sandboxed && <div>{event.sandbox.label}</div>}
            <div>Test network {event.network ? "on" : "off"}</div>
          </li>,
        );
        break;
      case "edit":
        rows.push(
          <li key={i}>
            <details>
              <summary>
                {event.change} · {event.relativePath}
              </summary>
              <pre>{inlineDiff(event.before, event.after)}</pre>
              {openFile && event.change !== "deleted" && (
                <button
                  type="button"
                  onClick={() => openFile(event.relativePath)}
                >
                  Open file
                </button>
              )}
            </details>
          </li>,
        );
        break;
      case "command":
        rows.push(
          <li key={i}>
            <details>
              <summary>
                <code>
                  {event.argv.map((arg) => JSON.stringify(arg)).join(" ")}
                </code>
                {event.outcome.cancelled
                  ? " · cancelled"
                  : event.outcome.timedOut
                    ? " · timed out"
                    : ` · exit ${event.outcome.exitCode ?? "unavailable"}`}
              </summary>
              <p>
                {event.outcome.sandboxed ? "Sandboxed" : "Unsandboxed"} ·
                network {event.network ? "on" : "off"}
              </p>
              <pre>
                {event.outcome.stdout}
                {event.outcome.stderr}
              </pre>
              {event.outcome.truncated && <p>Output truncated</p>}
            </details>
          </li>,
        );
        break;
      case "approval": {
        // A build-config change carries its diff after the path line.
        const [action, ...diff] = event.summary.split("\n");
        rows.push(
          <li key={i}>
            {event.granted ? "Allowed once" : "Denied"} · {action}
            {diff.length > 0 && <pre>{diff.join("\n")}</pre>}
          </li>,
        );
        break;
      }
      case "modelCall":
        rows.push(
          <li key={i}>
            <details>
              <summary>
                Call {event.number} · {event.sources.length} files
                {event.inputTokens !== null && event.outputTokens !== null
                  ? ` · ${event.inputTokens.toLocaleString()} in / ${event.outputTokens.toLocaleString()} out tokens`
                  : ""}
              </summary>
              <ul>
                {event.sources.map((source, n) => (
                  <li key={n}>
                    {source.relativePath}:{source.startLine}–{source.endLine}
                  </li>
                ))}
              </ul>
            </details>
          </li>,
        );
        break;
      case "refused":
        rows.push(
          <li key={i}>
            {event.tool} refused ·{" "}
            {event.reason.toLowerCase().replaceAll("_", " ")}
          </li>,
        );
        break;
      case "mcpCall":
        rows.push(
          <li key={i}>
            <details>
              <summary>
                MCP {event.server} · {event.tool} · {mcpOutcome(event.outcome)}{" "}
                · {event.sentBytes.toLocaleString()} bytes sent
              </summary>
              <pre>{event.arguments}</pre>
              {event.outcome.status === "ok" && (
                <pre>{event.outcome.summary}</pre>
              )}
            </details>
          </li>,
        );
        break;
      case "mcpToolChanged":
        rows.push(
          <li key={i}>
            {event.server} changed {event.tool} during this task.{" "}
            {event.rule === "off"
              ? "It stays off."
              : "It no longer runs without your approval for the rest of the task."}
          </li>,
        );
        break;
      case "gitWarning":
        rows.push(
          <li key={i} role="alert">
            A test created {event.relativePath}. Review it before running git.
            Later test runs need your approval.
          </li>,
        );
        break;
      case "error":
        rows.push(<li key={i}>{errorMessage(event.code, provider)}</li>);
        break;
      default:
        break;
    }
  }
  return (
    <ol className="agent-timeline" aria-label="Agent activity">
      {rows}
    </ol>
  );
}

function mcpOutcome(
  outcome: Extract<AgentEvent, { kind: "mcpCall" }>["outcome"],
): string {
  switch (outcome.status) {
    case "ok":
      return `${outcome.isError ? "tool error" : "ok"}${outcome.truncated ? " (truncated)" : ""}`;
    case "denied":
      return "off";
    case "declined":
      return "declined";
    case "failed":
      return outcome.code.toLowerCase().replaceAll("_", " ");
    case "interrupted":
      return "interrupted";
  }
}

function inlineDiff(before: string | null, after: string | null) {
  const previous = before?.split("\n") ?? [];
  const current = after?.split("\n") ?? [];
  let start = 0;
  let end = 0;
  while (start < previous.length && previous[start] === current[start]) start++;
  while (
    end < Math.min(previous.length, current.length) - start &&
    previous[previous.length - 1 - end] === current[current.length - 1 - end]
  )
    end++;
  return [
    ...previous.slice(Math.max(0, start - 2), start).map((line) => ` ${line}`),
    ...previous.slice(start, previous.length - end).map((line) => `-${line}`),
    ...current.slice(start, current.length - end).map((line) => `+${line}`),
    ...current
      .slice(current.length - end, current.length - end + 2)
      .map((line) => ` ${line}`),
  ].join("\n");
}

function errorMessage(code: string | undefined, provider?: string) {
  switch (code) {
    case "PLAN_DECLINED":
      return "Plan declined";
    case "CLOUD_CONSENT_DECLINED":
      return "Cloud access declined";
    case "CLOUD_KEY_REQUIRED":
      return `Save the ${provider ?? "cloud provider"} API key in Ask to use this model.`;
    case "PROVIDER_REFUSED":
      return "The model declined this request.";
    case "MODEL_CANNOT_CALL_TOOLS":
      return "The local model does not support tool calling.";
    case "MODEL_UNAVAILABLE":
      return "The local model is unavailable.";
    case "BUSY":
      return "An agent task is already active for this workspace.";
    default:
      return "The agent task could not continue.";
  }
}
