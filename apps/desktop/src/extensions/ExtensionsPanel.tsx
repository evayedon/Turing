import type {
  ExtensionInstallPreview,
  InstalledExtension,
} from "@turing/contracts";
import { FolderPlus, Package } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { McpServersTab } from "./McpServersTab";
import { extensions } from "./extensions-ipc";
import "./extensions-panel.css";

const errors: Record<string, string> = {
  INVALID_MANIFEST: "The folder's extension manifest is invalid.",
  UNSUPPORTED_VERSION: "This extension uses an unsupported manifest version.",
  UNKNOWN_COMMAND: "The manifest uses a command that extensions cannot run.",
  UNKNOWN_TOKEN: "The theme overrides a color that extensions cannot change.",
  CONTRAST_TOO_LOW: "The theme does not meet Turing's contrast requirements.",
  UNSAFE_ENTRY: "The folder contains an unsafe entry, such as a symlink.",
  TOO_LARGE: "The extension exceeds the installation size limit.",
  INVALID_SOURCE: "Choose a valid extension folder or a new extension version.",
};

const tabs = ["Extensions", "MCP servers"] as const;
type Tab = (typeof tabs)[number];

export function ExtensionsPanel({
  workspaceId,
  openFolder,
  ...props
}: Parameters<typeof InstalledExtensions>[0] & {
  workspaceId?: string;
  openFolder?: () => void;
}) {
  const [active, setActive] = useState<Tab>("Extensions");
  const id = useId();
  return (
    <>
      <div className="extensions-tabs" role="tablist" aria-label="Extensions">
        {tabs.map((tab, index) => (
          <button
            key={tab}
            type="button"
            role="tab"
            id={`${id}-tab-${index}`}
            aria-selected={active === tab}
            aria-controls={`${id}-panel-${index}`}
            tabIndex={active === tab ? 0 : -1}
            onClick={() => setActive(tab)}
            onKeyDown={(event) => {
              const next =
                event.key === "Home"
                  ? 0
                  : event.key === "End"
                    ? tabs.length - 1
                    : event.key === "ArrowLeft" || event.key === "ArrowRight"
                      ? 1 - index
                      : undefined;
              if (next === undefined) return;
              event.preventDefault();
              setActive(tabs[next]);
              document.getElementById(`${id}-tab-${next}`)?.focus();
            }}
          >
            {tab}
          </button>
        ))}
      </div>
      <section
        role="tabpanel"
        id={`${id}-panel-0`}
        aria-labelledby={`${id}-tab-0`}
        hidden={active !== "Extensions"}
      >
        {active === "Extensions" && <InstalledExtensions {...props} />}
      </section>
      <section
        role="tabpanel"
        id={`${id}-panel-1`}
        aria-labelledby={`${id}-tab-1`}
        hidden={active !== "MCP servers"}
      >
        {active === "MCP servers" &&
          (props.native && workspaceId ? (
            <McpServersTab key={workspaceId} workspaceId={workspaceId} />
          ) : props.native ? (
            <div className="panel-message">
              <p>Open a folder to manage MCP servers.</p>
              {openFolder && (
                <button
                  className="quiet-button"
                  type="button"
                  onClick={openFolder}
                >
                  <FolderPlus size={14} aria-hidden="true" /> Open Folder…
                </button>
              )}
            </div>
          ) : (
            <p className="panel-message">
              Open Turing Desktop to manage MCP servers.
            </p>
          ))}
      </section>
    </>
  );
}

function InstalledExtensions({
  native,
  changed,
  themes,
  theme,
  selectTheme,
}: {
  native: boolean;
  changed: () => void;
  themes: { id: string; label: string }[];
  theme: string;
  selectTheme: (id: string) => void;
}) {
  const [installed, setInstalled] = useState<InstalledExtension[]>();
  const [preview, setPreview] = useState<ExtensionInstallPreview>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (!native) return;
    let current = true;
    void extensions.list().then(
      (items) => {
        if (current) setInstalled(items);
      },
      () => {
        if (current) setError("Couldn't load installed extensions.");
      },
    );
    return () => {
      current = false;
    };
  }, [native]);

  async function run(action: () => Promise<void>, refresh = false) {
    setBusy(true);
    setError(undefined);
    try {
      await action();
      if (refresh) {
        changed();
        setInstalled(await extensions.list());
      }
    } catch (error) {
      if (error !== "APPROVAL_DECLINED") {
        setError(
          typeof error === "string"
            ? (errors[error] ?? "Couldn't complete the extension action.")
            : "Couldn't complete the extension action.",
        );
      }
    } finally {
      setBusy(false);
    }
  }

  if (!native)
    return (
      <p className="panel-message">Open Turing Desktop to manage extensions.</p>
    );

  return (
    <div className="extensions-panel" aria-busy={busy}>
      <button
        className="quiet-button extension-pick"
        type="button"
        disabled={busy}
        onClick={() =>
          void run(async () => {
            const next = await extensions.pick();
            if (next) setPreview(next);
          })
        }
      >
        <FolderPlus size={15} aria-hidden="true" /> Install from folder…
      </button>
      {themes.length > 0 && (
        <label className="extension-theme">
          Color theme
          <select
            value={theme}
            onChange={(event) => selectTheme(event.currentTarget.value)}
          >
            <option value="">Turing Nebula</option>
            {themes.map(({ id, label }) => (
              <option key={id} value={id}>
                {label}
              </option>
            ))}
          </select>
        </label>
      )}
      {error && <p role="alert">{error}</p>}
      {preview && (
        <section className="extension-preview" aria-label="Review extension">
          <h3>{preview.manifest.displayName}</h3>
          <p>
            {preview.manifest.id} · {preview.manifest.version}
          </p>
          {preview.updateOf && (
            <p>
              Updates version {preview.updateOf}.{" "}
              {preview.changed.length > 0 &&
                `Changed capabilities: ${preview.changed.join(", ")}.`}
            </p>
          )}
          <ul>
            {preview.manifest.capabilities.commands?.map(
              ({ title, command }, index) => (
                <li key={`command-${index}`}>
                  {title} <code>{command}</code>
                </li>
              ),
            )}
            {preview.manifest.capabilities.themes?.map(({ label }, index) => (
              <li key={`theme-${index}`}>Theme · {label}</li>
            ))}
            {preview.manifest.capabilities.snippets?.map(
              ({ language, prefix }, index) => (
                <li key={`snippet-${index}`}>
                  Snippet · {language} <code>{prefix}</code>
                </li>
              ),
            )}
          </ul>
          <div className="extension-actions">
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() => setPreview(undefined)}
            >
              Cancel
            </button>
            <button
              className="quiet-button"
              type="button"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  try {
                    await extensions.install(preview.previewId);
                  } finally {
                    setPreview(undefined);
                  }
                }, true)
              }
            >
              Review and install…
            </button>
          </div>
        </section>
      )}
      <div role="status">
        {installed?.length === 0 && !preview && "No extensions installed."}
      </div>
      {installed && installed.length > 0 && (
        <ul className="extension-list" aria-label="Installed extensions">
          {installed.map((entry) => (
            <li key={entry.id}>
              <div className="extension-name">
                <Package size={16} aria-hidden="true" />
                <div>
                  <strong>{entry.displayName}</strong>
                  <p>
                    {entry.id} · {entry.version}
                  </p>
                </div>
              </div>
              {entry.capabilities.length > 0 && (
                <p>{entry.capabilities.join(" · ")}</p>
              )}
              <div className="extension-actions">
                <button
                  className="quiet-button"
                  type="button"
                  disabled={busy}
                  aria-label={`${entry.enabled ? "Disable" : "Enable"} ${entry.displayName}`}
                  onClick={() =>
                    void run(
                      () => extensions.setEnabled(entry.id, !entry.enabled),
                      true,
                    )
                  }
                >
                  {entry.enabled ? "Disable" : "Enable"}
                </button>
                <button
                  className="quiet-button"
                  type="button"
                  disabled={busy}
                  aria-label={`Remove ${entry.displayName}`}
                  onClick={() =>
                    void run(() => extensions.remove(entry.id), true)
                  }
                >
                  Remove…
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
