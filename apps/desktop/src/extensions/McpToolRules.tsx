import type { McpServerTool, ToolRule } from "@turing/contracts";
import { useId } from "react";

export const ruleLabels: Record<ToolRule, string> = {
  off: "Off",
  ask: "Ask",
  allow: "Allow",
};

export function McpToolRules({
  tools,
  disabled,
  change,
}: {
  tools: McpServerTool[];
  disabled: boolean;
  change: (tool: McpServerTool, rule: ToolRule) => void;
}) {
  const id = useId();
  return (
    <ul className="mcp-tools">
      {tools.map((tool, index) => (
        <li key={tool.name}>
          <fieldset className="mcp-fields" disabled={disabled}>
            <legend>{tool.title || tool.name}</legend>
            {tool.title && tool.title !== tool.name && <code>{tool.name}</code>}
            {tool.changed && (
              <p role="status">Tool changed. Review its rule.</p>
            )}
            {tool.description && (
              <details>
                <summary>Server description (unverified)</summary>
                <p>{tool.description}</p>
              </details>
            )}
            <div className="mcp-rules">
              {(["off", "ask", "allow"] as const).map((rule) => (
                <label key={rule}>
                  <input
                    type="radio"
                    name={`${id}-${index}`}
                    checked={tool.rule === rule}
                    disabled={rule === "allow" && !tool.allowAvailable}
                    onChange={() => change(tool, rule)}
                  />
                  {ruleLabels[rule]}
                </label>
              ))}
            </div>
            {!tool.allowAvailable && (
              <p className="mcp-secondary">
                Allow requires a confirmed local sandbox.
              </p>
            )}
            {tool.suggestedRule !== tool.rule &&
              (tool.suggestedRule !== "allow" || tool.allowAvailable) && (
                <p className="mcp-secondary">
                  Server suggests {ruleLabels[tool.suggestedRule]}.
                </p>
              )}
          </fieldset>
        </li>
      ))}
    </ul>
  );
}
