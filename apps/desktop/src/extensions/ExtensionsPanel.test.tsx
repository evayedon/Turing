// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { ExtensionsPanel } from "./ExtensionsPanel";
import { extensions } from "./extensions-ipc";

vi.mock("./extensions-ipc", () => ({
  extensions: {
    list: vi.fn(),
    pick: vi.fn(),
    install: vi.fn(),
  },
}));

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

it("reviews manifest capabilities before it requests native approval", async () => {
  const installed = {
    id: "demo.tools",
    displayName: "Demo Tools",
    version: "1.0.0",
    enabled: true,
    capabilities: ["Commands (1)"],
  };
  vi.mocked(extensions.list)
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce([installed]);
  vi.mocked(extensions.pick).mockResolvedValueOnce({
    previewId: "preview",
    updateOf: null,
    changed: [],
    manifest: {
      manifestVersion: 1,
      id: installed.id,
      displayName: installed.displayName,
      version: installed.version,
      capabilities: {
        commands: [{ title: "Find text", command: "find" }],
        themes: null,
        snippets: null,
      },
    },
  });
  vi.mocked(extensions.install).mockResolvedValueOnce(installed);
  const changed = vi.fn();
  const user = userEvent.setup();
  render(
    <ExtensionsPanel
      native
      changed={changed}
      themes={[]}
      theme=""
      selectTheme={vi.fn()}
    />,
  );

  await screen.findByText("No extensions installed.");
  await user.click(
    screen.getByRole("button", { name: "Install from folder…" }),
  );
  expect(await screen.findByText("Find text")).toBeTruthy();
  expect(extensions.install).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Review and install…" }));
  expect(
    await screen.findByRole("button", { name: "Disable Demo Tools" }),
  ).toBeTruthy();
  expect(extensions.install).toHaveBeenCalledWith("preview");
  expect(changed).toHaveBeenCalledOnce();
});

it("switches the Extensions and MCP tabs with the keyboard", async () => {
  const user = userEvent.setup();
  render(
    <ExtensionsPanel
      native={false}
      changed={vi.fn()}
      themes={[]}
      theme=""
      selectTheme={vi.fn()}
    />,
  );
  const installed = screen.getByRole("tab", { name: "Extensions" });
  const mcp = screen.getByRole("tab", { name: "MCP servers" });
  installed.focus();
  await user.keyboard("{ArrowRight}");
  expect(document.activeElement).toBe(mcp);
  expect(mcp.getAttribute("aria-selected")).toBe("true");
  expect(screen.getByRole("tabpanel", { name: "MCP servers" })).toBeTruthy();
  await user.keyboard("{Home}");
  expect(document.activeElement).toBe(installed);
  expect(installed.getAttribute("aria-selected")).toBe("true");
});

it("offers to open a folder when the MCP tab has no workspace", async () => {
  vi.mocked(extensions.list).mockResolvedValue([]);
  const openFolder = vi.fn();
  const user = userEvent.setup();
  render(
    <ExtensionsPanel
      native
      openFolder={openFolder}
      changed={vi.fn()}
      themes={[]}
      theme=""
      selectTheme={vi.fn()}
    />,
  );
  await user.click(screen.getByRole("tab", { name: "MCP servers" }));
  await user.click(screen.getByRole("button", { name: "Open Folder…" }));
  expect(openFolder).toHaveBeenCalledOnce();
});
