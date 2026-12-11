import { useExtensionContributions } from "../extensions/use-extension-contributions";
import { ExtensionsPanel } from "../extensions/ExtensionsPanel";
import { MemoryPanel } from "../memory/MemoryPanel";
import { AgentRecoveryPrompt } from "../agent/AgentRecoveryPrompt";
import { isLargeDocument } from "../editor/performance-budget";
import { canMoveDocumentToNextGroup } from "../editor/editor-groups";
import { isDirty } from "../editor/use-draft-recovery";
import {
  CircleDot,
  FilePlus,
  FolderOpen,
  ChevronsLeftRight,
  Folder,
  GitBranch,
  Orbit,
  Maximize2,
  Minimize2,
  Search,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useEffectEvent,
  useMemo,
  useRef,
  useState,
} from "react";
import type { AskSource, DirectoryEntry, SidebarView } from "@turing/contracts";
import type { ReactNode } from "react";
import { LanguagePicker } from "../editor/LanguagePicker";
import { EditorWorkspace } from "../editor/EditorWorkspace";
import type { EditorInfo } from "../editor/editor-info";
import { useEditor } from "../editor/use-editor";
import type { ExplorerActions } from "../explorer/Explorer";
import type { TerminalSessionControls } from "../terminal/TerminalSessions";
import { Explorer } from "../explorer/Explorer";
import {
  invokeWorkspace,
  workspaceErrorMessage,
} from "../explorer/workspace-ipc";
import { clearRecents, useRecents } from "./recent";
import type { Recent } from "./recent";
import { useExplorer } from "../explorer/use-explorer";
import { useWorkspaceWatcher } from "../explorer/use-workspace-watcher";
import { GitPanel } from "../git/GitPanel";
import { useGit } from "../git/use-git";
import {
  executionLanguage,
  languageLabels,
  runDisabledReason,
  useExecution,
} from "../execution/use-execution";
import { AskPanel } from "../ask/AskPanel";
import { SearchPanel } from "../search/SearchPanel";
import { useLayout } from "../state/layout";
import type { DockView } from "../state/dock-views";
import { ActivityBar } from "./ActivityBar";
import type { CommandId, EditorCommands } from "./commands";
import {
  describeCommands,
  dispatch,
  handleShortcut,
  paletteEntries,
} from "./command-registry";
import type {
  CommandActions,
  CommandContext,
  CommandState,
  PopupKind,
} from "./command-registry";
import { MenuBar } from "./MenuBar";
import { WorkbenchDialog } from "./WorkbenchDialog";
import { ProblemsPanel } from "../language/ProblemsPanel";
import { compilerBatches } from "../language/problems";
import {
  currentProblems,
  type DiagnosticBatch,
} from "../language/diagnostic-store";
import type { Problem } from "../language/problems";
import { adjacentProblem, orderProblems } from "../language/problem-navigation";
import {
  languagePath,
  serverFor,
  useManagedLanguage,
} from "../language/use-language";
import { RenameSymbolDialog } from "../language/RenameSymbolDialog";
import type { RenameOrigin } from "../language/RenameSymbolDialog";
import { ModelRegistry } from "../editor/model-registry";
import type { TextModels } from "../editor/MonacoHost";
import { applyModelEdit } from "../editor/apply-model-edit";
import { BottomDock } from "./BottomDock";
import { CommandPalette } from "./CommandPalette";
import { WorkspaceSymbolPicker } from "./WorkspaceSymbolPicker";
import { SettingsDialog } from "./SettingsDialog";
import { Splitter } from "./Splitter";
import { useQuickFiles } from "./use-quick-files";
import { usePaneLayout } from "./use-pane-layout";
import { minimumSizes } from "./pane-layout";

function Panel({
  title,
  id,
  children,
  className = "",
  hidden,
  expanded,
  toggleExpanded,
}: {
  title: string;
  id?: string;
  children: ReactNode;
  className?: string;
  hidden?: boolean;
  expanded?: boolean;
  toggleExpanded?: () => void;
}) {
  return (
    <section
      id={id}
      className={`panel ${className}`}
      aria-label={title}
      data-focus-region=""
      tabIndex={-1}
      hidden={hidden}
    >
      <div className="panel-heading">
        <h2>{title}</h2>
        {toggleExpanded && (
          <button
            type="button"
            className="dock-action pane-expand"
            title={expanded ? `Restore ${title} width` : `Expand ${title}`}
            aria-label={expanded ? `Restore ${title} width` : `Expand ${title}`}
            onClick={toggleExpanded}
          >
            {expanded ? (
              <Minimize2 size={14} aria-hidden="true" />
            ) : (
              <Maximize2 size={14} aria-hidden="true" />
            )}
          </button>
        )}
      </div>
      {children}
    </section>
  );
}

const NO_PROBLEMS: Problem[] = [];

export function Workbench() {
  const explorer = useExplorer();
  const {
    refresh: refreshExtensions,
    paletteExtras,
    themes,
    theme,
    selectTheme,
  } = useExtensionContributions(explorer.native);
  const editor = useEditor(
    explorer.workspace?.id,
    explorer.native,
    explorer.workspace?.displayPath,
  );
  const git = useGit(explorer.workspace?.id, explorer.native);
  useWorkspaceWatcher(
    explorer.workspace?.id,
    explorer.native,
    (id, changes) => {
      void explorer.applyChanges(id, changes);
      void editor.applyDiskChanges(id, changes);
    },
  );
  const execution = useExecution();
  const language = useManagedLanguage(
    explorer.workspace?.id,
    explorer.native,
    editor.tabs,
  );
  const compiledTab = editor.tabs.find(
    ({ key }) => key === execution.run?.document.key,
  );
  const compiler = useMemo(
    () => compilerBatches(execution.run, compiledTab ? [compiledTab] : []),
    [execution.run, compiledTab],
  );
  const [monacoBatches, setMonacoBatches] = useState<DiagnosticBatch[]>([]);
  function publishMonacoDiagnostics(batches: DiagnosticBatch[]) {
    const open = new Set(editor.tabs.map(({ key }) => key));
    const updated = new Set(batches.map(({ stamp }) => stamp.key));
    const nonempty = batches.filter(({ problems }) => problems.length);
    setMonacoBatches((previous) => {
      const retained = previous.filter(
        ({ stamp }) => open.has(stamp.key) && !updated.has(stamp.key),
      );
      return !nonempty.length && retained.length === previous.length
        ? previous
        : [...retained, ...nonempty];
    });
  }
  const nativeProblems = useMemo(
    () =>
      language.batches.length || compiler.length
        ? currentProblems([...language.batches, ...compiler], editor.tabs)
        : NO_PROBLEMS,
    [language.batches, compiler, editor.tabs],
  );
  const problems = useMemo(
    () =>
      monacoBatches.length
        ? currentProblems(
            [...language.batches, ...compiler, ...monacoBatches],
            editor.tabs,
          )
        : nativeProblems,
    [language.batches, compiler, monacoBatches, editor.tabs, nativeProblems],
  );
  const agentDirtyPaths = useMemo(
    () =>
      editor.tabs.flatMap((tab) =>
        tab.source.kind === "workspace" && isDirty(tab)
          ? [tab.source.relativePath]
          : [],
      ),
    [editor.tabs],
  );
  const tabOrder = editor.tabs.map(({ key }) => key);
  const navigable = orderProblems(problems, tabOrder);
  const lastProblem = useRef<string>(undefined);
  const [problemAnnouncement, setProblemAnnouncement] = useState({
    message: "",
    revision: 0,
  });
  function revealProblem(problem: Problem) {
    const tab = editor.tabs.find(({ key }) => key === problem.tabKey);
    if (!tab) return;
    lastProblem.current = problem.id;
    const line = problem.start.line + 1;
    const column = problem.start.character + 1;
    editor.navigate({ tab }, { line, column });
    const order = navigable.findIndex(({ id }) => id === problem.id);
    const severity =
      problem.severity === "error"
        ? "Error"
        : problem.severity === "warning"
          ? "Warning"
          : "Info";
    setProblemAnnouncement(({ revision }) => ({
      message: `${severity} ${order + 1} of ${navigable.length}: ${problem.message} (${problem.filename}:${line}:${column})`,
      revision: revision + 1,
    }));
  }
  function goToProblem(direction: 1 | -1) {
    const position = active && editorCommandsReady?.position();
    const cursor =
      active && position
        ? {
            tabKey: active.key,
            line: position.line - 1,
            character: position.column - 1,
          }
        : undefined;
    const target = adjacentProblem(
      problems,
      tabOrder,
      cursor,
      direction,
      lastProblem.current,
    );
    if (target) revealProblem(target);
  }
  const sidebar = useLayout((state) => state.sidebar);
  const terminal = useLayout((state) => state.terminal);
  const assistant = useLayout((state) => state.assistant);
  const toggleSidebar = useLayout((state) => state.toggleSidebar);
  const toggleTerminal = useLayout((state) => state.toggleTerminal);
  const toggleAssistant = useLayout((state) => state.toggleAssistant);
  const layout = usePaneLayout(!!sidebar, assistant, terminal);
  const expandedSide = layout.side;
  const dockMaximized = terminal && layout.dock;
  const centerCollapsed = !!expandedSide && !terminal;
  const column = (pane: "sidebar" | "assistant") =>
    layout.collapsing === pane
      ? "0px"
      : expandedSide === pane
        ? "minmax(0, 1fr)"
        : `${expandedSide ? minimumSizes[pane] : layout.visible[pane]}px`;
  const dockView = useLayout((state) => state.dockView);
  const setDockView = useLayout((state) => state.selectDockView);
  const [terminalActivation, setTerminalActivation] = useState(0);
  const [settings, setSettings] = useState(false);
  const [problemSeverity, setProblemSeverity] = useState("all");
  const [popup, setPopup] = useState<PopupKind>();
  const [lineInput, setLineInput] = useState("");
  const [renameOrigin, setRenameOrigin] = useState<RenameOrigin>();
  const [models] = useState<TextModels>(() => new ModelRegistry());
  const [editorCommandsReady, setEditorCommands] = useState<EditorCommands>();
  const [terminalRunning, setTerminalRunning] = useState(false);
  const [windowError, setWindowError] = useState<string>();
  const recents = useRecents();
  const [focusedEntry, setFocusedEntry] = useState<{
    workspaceId?: string;
    entry: DirectoryEntry;
  }>();
  const explorerActions = useRef<ExplorerActions>(null);
  const terminalActions = useRef<TerminalSessionControls>(null);
  const lastSidebar = useRef<SidebarView>("explorer");
  const pendingCreate = useRef(false);
  const [info, setInfo] = useState<EditorInfo>();
  const [askAttachment, setAskAttachment] = useState<{
    workspaceId: string;
    source: AskSource;
  }>();
  const [askFocus, setAskFocus] = useState(0);
  const [memoryFocus, setMemoryFocus] = useState<{
    id: string;
    nonce: number;
  }>();
  const previousFocus = useRef<HTMLElement | null>(null);
  const modifier = /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl";
  const shortcut = `${modifier}+Shift+P`;

  const openPopup = useCallback((kind: NonNullable<typeof popup>) => {
    previousFocus.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    setPopup(kind);
  }, []);

  function dismissPopup() {
    setPopup(undefined);
    if (previousFocus.current?.isConnected) previousFocus.current.focus();
  }

  function selectSidebar(view: NonNullable<typeof sidebar>) {
    if (sidebar !== view) toggleSidebar(view);
  }

  useEffect(() => {
    if (sidebar) lastSidebar.current = sidebar;
    if (sidebar === "explorer" && pendingCreate.current) {
      pendingCreate.current = false;
      explorerActions.current?.create();
    }
  }, [sidebar]);

  function selectDock(view: DockView) {
    setDockView(view);
    if (view === "Terminal") setTerminalActivation((previous) => previous + 1);
  }

  function showDock(view: DockView) {
    setDockView(view);
    if (!terminal) toggleTerminal();
  }

  function revealDock(view: DockView) {
    showDock(view);
    if (view === "Terminal") setTerminalActivation((previous) => previous + 1);
  }

  function toggleBottomFromControl() {
    if (terminal) {
      toggleTerminal();
    } else revealDock(dockView);
  }

  const active = editor.active;
  const runLanguage = active && executionLanguage(active.name);
  const cannotRun = active && runDisabledReason(active, explorer.native);
  const runDescription =
    cannotRun ||
    (execution.run?.language === runLanguage
      ? execution.run?.unavailableTool
      : undefined);
  const openFolder = () => editor.changeWorkspace(explorer.open);
  const native = explorer.native;
  const workspaceBusy = !!explorer.busy || editor.busy;
  const focused =
    focusedEntry && focusedEntry.workspaceId === explorer.workspace?.id
      ? focusedEntry.entry
      : undefined;
  const selectedEntry =
    focused &&
    [...explorer.folders.values()]
      .flat()
      .find(
        (entry) =>
          entry.relativePath === focused.relativePath &&
          entry.identity === focused.identity,
      );
  const createWorkspaceFromMenu = useCallback(() => {
    if (sidebar === "explorer") explorerActions.current?.create();
    else {
      pendingCreate.current = true;
      toggleSidebar("explorer");
    }
  }, [sidebar, toggleSidebar]);
  const renameFromMenu = useCallback(() => {
    if (selectedEntry) explorerActions.current?.rename(selectedEntry);
  }, [selectedEntry]);
  const toggleSidebarFromMenu = useCallback(
    () => toggleSidebar(sidebar ?? lastSidebar.current),
    [sidebar, toggleSidebar],
  );
  const closeTerminalFromMenu = useCallback(
    () => terminalActions.current?.close(),
    [],
  );
  const clearTerminalFromMenu = useCallback(
    () => terminalActions.current?.clear(),
    [],
  );
  async function newWindow(
    kind: "window_new_workbench" | "window_new_terminal",
  ) {
    setWindowError(undefined);
    try {
      await invokeWorkspace(kind, undefined);
    } catch (error) {
      setWindowError(workspaceErrorMessage(error));
    }
  }

  function reopen(entry: Recent) {
    if (!native || workspaceBusy) return;
    if (entry.kind === "workspace")
      void editor.changeWorkspace(() => explorer.open(entry.path));
    else void editor.openFile(entry.path);
  }

  const createTerminalSession = useCallback(
    (split: boolean) => {
      setDockView("Terminal");
      if (!terminal) toggleTerminal();
      terminalActions.current?.create(split);
    },
    [setDockView, terminal, toggleTerminal],
  );

  const renameWorkspace = explorer.workspace?.id;
  const currentRename =
    renameOrigin?.workspaceId === renameWorkspace ? renameOrigin : undefined;
  const activeServer = active
    ? serverFor(active, explorer.workspace?.id)
    : undefined;
  const activeLanguage = activeServer
    ? language.servers?.[activeServer]
    : undefined;

  const workspaceId = explorer.workspace?.id;
  const askSource =
    active?.source.kind === "workspace" &&
    active.source.workspaceId === workspaceId
      ? active.source
      : undefined;
  const selectedLines =
    active && info?.key === active.key ? info.selection : undefined;
  // Only saved text is sent: Rust reads the lines and rejects a changed version.
  const askBlocked =
    !native || !workspaceId
      ? "Open a folder in the desktop app to ask about a selection."
      : !active || !askSource
        ? "Open a workspace file to ask about a selection."
        : isDirty(active) || active.recovered
          ? "Save the file to ask about a selection."
          : active.changedOnDisk || active.deletedOnDisk
            ? "Reload the file to ask about a selection."
            : undefined;
  const askSelectionReason =
    askBlocked ??
    (selectedLines
      ? undefined
      : "Select lines in the editor to ask about them.");

  const commandState: CommandState = {
    native,
    modifier,
    modalOpen: !!popup || settings || !!currentRename,
    editorOpen: !!active,
    editorBusy: editor.busy,
    editorReady: !!editorCommandsReady,
    editorSupports: (id) => !!editorCommandsReady?.supports(id),
    readOnly: editor.readOnly,
    canSave: editor.canSave,
    autoSave: editor.autoSave,
    tabCount: editor.tabs.length,
    groupCount: editor.groups.groups.length,
    canMoveEditorToNextGroup: canMoveDocumentToNextGroup(editor.groups),
    hasWorkspace: !!explorer.workspace,
    workspaceBusy,
    recentCount: recents.length,
    sidebar,
    renameTarget: !!selectedEntry?.identity,
    canRenameSymbol: !!(
      activeLanguage?.capabilities?.rename &&
      editorCommandsReady &&
      active &&
      languagePath(active, renameWorkspace) &&
      !active.changedOnDisk &&
      !active.recovered
    ),
    bottomPanel: terminal,
    dockView,
    assistant,
    askSelectionReason,
    problemCount: navigable.length,
    executionBusy: execution.busy,
    executionStopping: execution.run?.phase === "stopping",
    runBlocked: !!cannotRun,
    terminalRunning,
  };
  const commandActions: CommandActions = {
    openPopup,
    openWindow: (kind) => void newWindow(kind),
    clearRecents,
    createTerminal: createTerminalSession,
    closeTerminal: closeTerminalFromMenu,
    clearTerminal: clearTerminalFromMenu,
    toggleTerminal,
    runEditorCommand: (id) => editorCommandsReady?.run(id),
    newFile: editor.newFile,
    createWorkspaceFile: createWorkspaceFromMenu,
    openFile: editor.openFile,
    openFolder,
    save: editor.save,
    saveAs: editor.saveAs,
    toggleAutoSave: editor.toggleAutoSave,
    renameSelection: renameFromMenu,
    renameSymbol: () => {
      const cursor = editorCommandsReady?.position();
      if (active && renameWorkspace && cursor)
        setRenameOrigin({
          workspaceId: renameWorkspace,
          tab: active,
          position: { line: cursor.line - 1, character: cursor.column - 1 },
          prepare: !!activeLanguage?.capabilities?.prepareRename,
        });
    },
    closeActiveEditor: () => {
      if (active) void editor.close(active);
    },
    closeAllEditors: editor.closeAll,
    splitEditor: () => editor.splitEditor(),
    moveEditorToNextGroup: editor.moveEditorToNextGroup,
    focusEditorGroup: editor.focusNextGroup,
    closeEditorGroup: () => void editor.closeGroup(),
    selectSidebar,
    toggleSidebar: toggleSidebarFromMenu,
    toggleSourceControl: () => toggleSidebar("git"),
    toggleMemory: () => toggleSidebar("memory"),
    toggleBottomPanel: toggleBottomFromControl,
    showDock,
    revealDock,
    openSettings: () => setSettings(true),
    toggleAssistant,
    askSelection: () => {
      if (!workspaceId || !askSource || !selectedLines) return;
      setAskAttachment({
        workspaceId,
        source: {
          relativePath: askSource.relativePath,
          version: askSource.version,
          ...selectedLines,
        },
      });
      if (!assistant) toggleAssistant();
      setAskFocus((previous) => previous + 1);
    },
    goToLine: () => {
      setLineInput("");
      openPopup("line");
    },
    goToProblem,
    startRun: () => {
      if (active)
        void execution.start(active, native, () => showDock("Output"));
    },
    stopRun: execution.stop,
  };
  const commandContext: CommandContext = {
    state: commandState,
    actions: commandActions,
  };
  const commands = describeCommands(commandState);
  const runCommand = (
    id: CommandId,
    source: "menu" | "palette" | "control" = "control",
  ) => dispatch(commandContext, id, { source });
  const paletteActions = paletteEntries(commands, paletteExtras);
  const quickFiles = useQuickFiles(
    popup === "files" ? explorer.workspace?.id : undefined,
    popup === "files",
  );
  const fileActions: {
    label: string;
    key?: string;
    path?: string;
    disabled?: boolean;
  }[] = [];
  if (popup === "files") {
    const openPaths = new Set(
      editor.tabs.flatMap((tab) =>
        tab.source.kind === "workspace" ? [tab.source.relativePath] : [],
      ),
    );
    fileActions.push(
      ...editor.tabs.map(({ title, key }) => ({
        label: title,
        key,
      })),
    );
    const cached = [...explorer.folders.values()]
      .flat()
      .filter((entry) => entry.kind === "file")
      .map((entry) => entry.relativePath);
    for (const path of new Set([...cached, ...(quickFiles?.paths ?? [])])) {
      if (!openPaths.has(path)) fileActions.push({ label: path, path });
    }
    if (native)
      fileActions.push({
        label: "Browse for a file…",
        disabled: !native || editor.busy,
      });
  }

  const onShortcut = useEffectEvent((event: KeyboardEvent) => {
    if (
      event.key === "F6" &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      !settings &&
      !popup
    ) {
      const regions = Array.from(
        document.querySelectorAll<HTMLElement>(
          ".workbench [data-focus-region]",
        ),
      ).filter((region) => !region.closest("[hidden], [inert]"));
      const current = document.activeElement;
      const order = event.shiftKey ? regions.reverse() : regions;
      const direction = event.shiftKey
        ? Node.DOCUMENT_POSITION_PRECEDING
        : Node.DOCUMENT_POSITION_FOLLOWING;
      const next =
        order.find(
          (region) =>
            current &&
            !region.contains(current) &&
            (current.compareDocumentPosition(region) & direction) !== 0,
        ) ?? order[0];
      if (next) {
        event.preventDefault();
        next.focus();
      }
      return;
    }
    handleShortcut(commandContext, event);
  });

  useEffect(() => {
    const keydown = (event: KeyboardEvent) => onShortcut(event);
    window.addEventListener("keydown", keydown, true);
    return () => window.removeEventListener("keydown", keydown, true);
  }, []);

  const live = active && info?.key === active.key ? info : undefined;
  const changed = active && isDirty(active);
  const source = active?.source;
  const saveState = editor.busy
    ? "Working…"
    : active?.deletedOnDisk
      ? "Deleted on disk"
      : active?.changedOnDisk
        ? "Disk changed"
        : active?.saveError
          ? "Save failed"
          : changed
            ? "Unsaved"
            : source?.kind === "untitled"
              ? "Untitled"
              : active
                ? "Saved"
                : null;

  return (
    <div className="workbench">
      <header
        className="titlebar"
        aria-label="Title bar"
        data-focus-region=""
        tabIndex={-1}
      >
        <div className="titlebar-brand">
          <h1>
            <span className="brand-mark">
              <Orbit size={17} aria-hidden="true" />
            </span>
            <span className="brand-name">Turing Core</span>
          </h1>
          <MenuBar
            commands={() => describeCommands(commandState)}
            onRun={(id) => runCommand(id, "menu")}
          />
        </div>
        <button
          type="button"
          className="command-trigger"
          onClick={() => runCommand("palette")}
          title={`Command palette (${shortcut})`}
          aria-label="Open command palette"
        >
          <Search size={15} />
          <span>Commands</span>
          <kbd>{shortcut}</kbd>
        </button>
        <span className="version">v0.1.0</span>
      </header>
      <div
        className="workspace"
        data-expanded-side={expandedSide ?? undefined}
        data-expanded-dock={dockMaximized || undefined}
        style={{
          gridTemplateColumns: `46px ${sidebar ? `${column("sidebar")} 6px` : "0px 0px"} ${expandedSide ? (terminal ? "240px" : "0px") : "minmax(0, 1fr)"} ${assistant ? `6px ${column("assistant")}` : "0px 0px"}`,
        }}
      >
        <ActivityBar
          sidebar={sidebar}
          assistant={assistant}
          bottom={terminal}
          toggleSidebar={toggleSidebar}
          toggleAssistant={toggleAssistant}
          toggleBottom={toggleBottomFromControl}
          openSettings={() => setSettings(true)}
        />
        {sidebar && (
          <>
            {sidebar === "explorer" ? (
              <Panel
                id="workbench-sidebar"
                title="Explorer"
                className="sidebar"
                hidden={layout.collapsing === "sidebar"}
                expanded={expandedSide === "sidebar"}
                toggleExpanded={() => layout.toggleExpanded("sidebar")}
              >
                <Explorer
                  key={explorer.workspace?.id}
                  {...explorer}
                  actionsRef={explorerActions}
                  onSelectEntry={(entry) =>
                    setFocusedEntry({
                      workspaceId: explorer.workspace?.id,
                      entry,
                    })
                  }
                  open={openFolder}
                  close={() => editor.changeWorkspace(explorer.close)}
                  createFile={async (parent, name) => {
                    const path = await editor.createWorkspaceFile(parent, name);
                    if (path) await explorer.refresh(parent);
                    return path;
                  }}
                  renameEntry={async (entry, name) => {
                    if (!entry.identity) return;
                    const path = await editor.renameWorkspaceEntry(
                      entry.relativePath,
                      name,
                      entry.identity,
                    );
                    if (path) explorer.renamed(entry.relativePath, path, name);
                    return path;
                  }}
                  openFile={editor.open}
                  editorBusy={editor.busy}
                  activeFile={
                    source?.kind === "workspace"
                      ? source.relativePath
                      : undefined
                  }
                />
              </Panel>
            ) : sidebar === "search" ? (
              <Panel
                id="workbench-sidebar"
                title="Search"
                className="sidebar"
                hidden={layout.collapsing === "sidebar"}
                expanded={expandedSide === "sidebar"}
                toggleExpanded={() => layout.toggleExpanded("sidebar")}
              >
                <SearchPanel
                  native={explorer.native}
                  workspaceId={explorer.workspace?.id}
                  editorBusy={editor.busy}
                  open={editor.open}
                />
              </Panel>
            ) : sidebar === "extensions" ? (
              <Panel
                id="workbench-sidebar"
                title="Extensions"
                className="sidebar"
                hidden={layout.collapsing === "sidebar"}
                expanded={expandedSide === "sidebar"}
                toggleExpanded={() => layout.toggleExpanded("sidebar")}
              >
                <ExtensionsPanel
                  workspaceId={workspaceId}
                  openFolder={openFolder}
                  native={explorer.native}
                  changed={refreshExtensions}
                  themes={themes}
                  theme={theme}
                  selectTheme={selectTheme}
                />
              </Panel>
            ) : sidebar === "memory" ? (
              <Panel
                id="workbench-sidebar"
                title="Memory"
                className="sidebar"
                hidden={layout.collapsing === "sidebar"}
                expanded={expandedSide === "sidebar"}
                toggleExpanded={() => layout.toggleExpanded("sidebar")}
              >
                <MemoryPanel
                  workspaceId={workspaceId}
                  workspacePath={explorer.workspace?.displayPath}
                  native={explorer.native}
                  openFolder={openFolder}
                  focusLesson={memoryFocus}
                />
              </Panel>
            ) : (
              <Panel
                id="workbench-sidebar"
                title="Source Control"
                className="sidebar"
                hidden={layout.collapsing === "sidebar"}
                expanded={expandedSide === "sidebar"}
                toggleExpanded={() => layout.toggleExpanded("sidebar")}
              >
                <GitPanel
                  git={git}
                  editorBusy={editor.busy}
                  openFile={editor.open}
                />
              </Panel>
            )}
            <Splitter
              {...layout.splitter("sidebar", () => {
                document
                  .querySelector<HTMLElement>(
                    '.activity [aria-controls="workbench-sidebar"]',
                  )
                  ?.focus();
                toggleSidebar(sidebar);
              })}
            />
          </>
        )}
        <main
          className="editing-area"
          inert={centerCollapsed}
          aria-hidden={centerCollapsed || undefined}
          style={
            dockMaximized
              ? { gridTemplateRows: "6px minmax(0, 1fr)" }
              : terminal
                ? {
                    gridTemplateRows: `minmax(0, 1fr) 6px ${layout.collapsing === "terminal" ? 0 : layout.visible.terminal}px`,
                  }
                : undefined
          }
        >
          <Panel
            title="Editor"
            hidden={dockMaximized}
            className={active ? "editor has-document" : "editor"}
          >
            {windowError && (
              <p role="alert" className="editor-notice">
                {windowError}
              </p>
            )}
            <EditorWorkspace
              {...editor}
              sharedModels={models}
              language={language}
              problems={nativeProblems}
              onMonacoDiagnostics={publishMonacoDiagnostics}
              workspaceId={explorer.workspace?.id}
              onCommandsReady={setEditorCommands}
              onSaveCommand={() => runCommand("save")}
              canAskSelection={!askBlocked}
              onAskSelection={() => runCommand("askSelection")}
              runControls={
                active && (
                  <div
                    className="editor-run"
                    title={runDescription || undefined}
                  >
                    {runLanguage && <span>{languageLabels[runLanguage]}</span>}
                    {execution.busy ? (
                      <>
                        <span>{execution.run?.phase}</span>
                        <button
                          type="button"
                          disabled={!commands.stop.enabled}
                          onClick={() => runCommand("stop")}
                        >
                          Stop
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        aria-keyshortcuts="F5"
                        aria-description={runDescription || undefined}
                        title={runDescription || "Run File (F5)"}
                        disabled={!commands.run.enabled}
                        onClick={() => runCommand("run")}
                      >
                        Run File
                      </button>
                    )}
                  </div>
                )
              }
              emptyContent={
                <div className="editor-empty">
                  <section aria-label="Start">
                    <h3>Start</h3>
                    <button
                      type="button"
                      disabled={!commands.newText.enabled}
                      onClick={() => runCommand("newText")}
                    >
                      <FilePlus size={16} aria-hidden="true" /> New File…
                    </button>
                    <button
                      type="button"
                      disabled={!commands.openFolder.enabled}
                      onClick={() => runCommand("openFolder")}
                    >
                      <FolderOpen size={16} aria-hidden="true" /> Open…
                    </button>
                    <button
                      type="button"
                      disabled
                      title="Cloning repositories is unavailable"
                    >
                      <GitBranch size={16} aria-hidden="true" /> Clone Git
                      Repository…
                    </button>
                    <button
                      type="button"
                      disabled
                      title="Remote connections are unavailable"
                    >
                      <ChevronsLeftRight size={16} aria-hidden="true" /> Connect
                      to…
                    </button>
                  </section>
                  <section aria-label="Recent">
                    <h3>Recent</h3>
                    {recents.slice(0, 5).map((entry) => (
                      <button
                        type="button"
                        key={`${entry.kind}:${entry.path}`}
                        disabled={!commands.openRecent.enabled}
                        onClick={() => reopen(entry)}
                        title={entry.path}
                      >
                        <span>{entry.name}</span>
                        <small>{entry.path}</small>
                      </button>
                    ))}
                    {!recents.length && <p>No recent files or folders.</p>}
                    {recents.length > 0 && (
                      <button
                        type="button"
                        disabled={!commands.openRecent.enabled}
                        onClick={() => runCommand("openRecent")}
                      >
                        More…
                      </button>
                    )}
                  </section>
                </div>
              }
              onInfo={(next) => {
                setInfo((old) =>
                  old?.key === next.key &&
                  old.language === next.language &&
                  old.line === next.line &&
                  old.column === next.column &&
                  old.eol === next.eol &&
                  old.selection?.startLine === next.selection?.startLine &&
                  old.selection?.endLine === next.selection?.endLine
                    ? old
                    : next,
                );
              }}
            />
          </Panel>
          {terminal && (
            <Splitter
              {...layout.splitter("terminal", () => {
                toggleBottomFromControl();
                document.getElementById("toggle-bottom-panel")?.focus();
              })}
            />
          )}
          <BottomDock
            execution={execution}
            languageOutput={Object.entries(language.servers ?? {}).map(
              ([kind, server]) =>
                server.logs.length ? (
                  <details key={kind}>
                    <summary>{kind} stderr</summary>
                    <pre>{server.logs.join("\n")}</pre>
                  </details>
                ) : null,
            )}
            problems={
              <ProblemsPanel
                problems={problems}
                servers={
                  explorer.native && explorer.workspace
                    ? language.servers
                    : undefined
                }
                filter={problemSeverity}
                open={revealProblem}
              />
            }
            visible={terminal}
            collapsing={layout.collapsing === "terminal"}
            active={dockView}
            native={explorer.native}
            workspaceId={explorer.workspace?.id}
            terminalActivation={terminalActivation}
            terminalActions={terminalActions}
            onTerminalRunning={setTerminalRunning}
            select={selectDock}
            maximized={dockMaximized}
            toggleMaximized={() => layout.toggleExpanded("terminal")}
            close={() => {
              toggleTerminal();
              document.getElementById("toggle-bottom-panel")?.focus();
            }}
          />
        </main>
        {assistant && (
          <Splitter
            {...layout.splitter("assistant", () => {
              document
                .querySelector<HTMLElement>(
                  '.activity [aria-controls="turing-ai-panel"]',
                )
                ?.focus();
              toggleAssistant();
            })}
          />
        )}
        <Panel
          id="turing-ai-panel"
          title="Turing AI"
          className="assistant"
          hidden={!assistant || layout.collapsing === "assistant"}
          expanded={expandedSide === "assistant"}
          toggleExpanded={() => layout.toggleExpanded("assistant")}
        >
          {explorer.native && explorer.workspace ? (
            <AskPanel
              visible={assistant}
              workspacePath={explorer.workspace.displayPath}
              key={explorer.workspace.id}
              workspaceId={explorer.workspace.id}
              attachment={
                askAttachment?.workspaceId === explorer.workspace.id
                  ? askAttachment.source
                  : undefined
              }
              clearAttachment={() => setAskAttachment(undefined)}
              focusRequest={askFocus}
              openLesson={(id) => {
                setMemoryFocus((prev) => ({
                  id,
                  nonce: (prev?.nonce ?? 0) + 1,
                }));
                selectSidebar("memory");
              }}
              dirtyPaths={agentDirtyPaths}
              refreshAgentFile={(path, content) => {
                if (explorer.workspace)
                  void editor.refreshAgentFile(
                    explorer.workspace.id,
                    path,
                    content,
                  );
              }}
              openFile={(path) => {
                void editor.open(path);
              }}
              openSource={(source) =>
                editor.openWorkspaceRevision(
                  source.relativePath,
                  source.version,
                  {
                    line: source.startLine,
                    column: 1,
                  },
                )
              }
            />
          ) : (
            <p className="panel-message">
              {explorer.native
                ? "Open a folder to ask about its files."
                : "Ask is available in the desktop app."}
            </p>
          )}
        </Panel>
      </div>
      {explorer.native && explorer.workspace && (
        <AgentRecoveryPrompt
          key={explorer.workspace.id}
          workspaceId={explorer.workspace.id}
        />
      )}
      <footer
        className="statusbar"
        aria-label="Workbench status"
        data-focus-region=""
        tabIndex={-1}
      >
        <div className="status-main">
          <span title={explorer.workspace?.name}>
            <Folder size={13} aria-hidden="true" />
            {explorer.workspace?.name ?? "No workspace"}
          </span>
          {git.status && (
            <span
              className="status-branch"
              title={
                git.status.branch
                  ? `Branch ${git.status.branch}`
                  : "Detached HEAD"
              }
            >
              <GitBranch size={13} aria-hidden="true" />
              {git.status.branch ?? "detached"}
              {git.status.entries.length > 0 && "*"}
            </span>
          )}
          {active && <span title={active.title}>{active.name}</span>}
          <span
            role="status"
            aria-label="Document save state"
            className={changed ? "status-dirty" : ""}
          >
            {saveState && <CircleDot size={11} aria-hidden="true" />}
            {saveState}
          </span>
        </div>
        <div className="status-detail">
          {explorer.native && activeServer && activeLanguage && (
            <button
              type="button"
              className="quiet-button"
              title={activeLanguage.message}
              onClick={() => showDock("Problems")}
            >
              {activeServer} ·{" "}
              {activeLanguage.status === "idle" ? "Off" : activeLanguage.status}
            </button>
          )}
          {active && isLargeDocument(active.draft) && (
            <span title="Syntax highlighting, suggestions, folding, inline diagnostics and draft recovery are off. Save edits to keep them.">
              Large file: some features off
            </span>
          )}
          {editor.autoSave && <span>Auto Save</span>}
          {live && (
            <>
              <span>
                Ln {live.line}, Col {live.column}
              </span>
              <span>{live.eol}</span>
            </>
          )}
          {active && (
            <LanguagePicker
              key={active.key}
              tab={active}
              select={(mode) => {
                if (active.languageOverride === mode) return;
                setMonacoBatches((previous) =>
                  previous.some(({ stamp }) => stamp.key === active.key)
                    ? previous.filter(({ stamp }) => stamp.key !== active.key)
                    : previous,
                );
                editor.setLanguage(mode);
              }}
            />
          )}
        </div>
        <p
          className="visually-hidden"
          role="status"
          aria-label="Problem navigation"
        >
          <span key={problemAnnouncement.revision}>
            {problemAnnouncement.message}
          </span>
        </p>
      </footer>
      {settings && (
        <SettingsDialog
          close={() => setSettings(false)}
          native={explorer.native}
          autoSave={editor.autoSave}
          toggleAutoSave={editor.toggleAutoSave}
          bottom={terminal}
          assistant={assistant}
          toggleBottom={toggleTerminal}
          toggleAssistant={toggleAssistant}
          resetSizes={layout.resetSizes}
          language={language}
          workspaceId={explorer.workspace?.id}
          severity={problemSeverity}
          setSeverity={setProblemSeverity}
        />
      )}
      {popup === "commands" && (
        <CommandPalette
          actions={paletteActions}
          dismiss={dismissPopup}
          run={(action) => {
            dismissPopup();
            runCommand(action.id, "palette");
          }}
        />
      )}
      {popup === "symbols" && explorer.workspace && (
        <WorkspaceSymbolPicker
          key={explorer.workspace.id}
          workspaceId={explorer.workspace.id}
          managedSymbols={language.symbols}
          dismiss={dismissPopup}
          navigate={({ relativePath, line, character }) => {
            dismissPopup();
            editor.navigate(
              { relativePath },
              { line: line + 1, column: character + 1 },
            );
          }}
        />
      )}
      {popup === "files" && (
        <CommandPalette
          actions={fileActions}
          title="Go to File"
          inputLabel="Search files"
          placeholder="Search workspace files and open editors…"
          notice={
            explorer.workspace
              ? quickFiles?.limited
                ? "Some folders were not indexed. Browse for a file to access it."
                : quickFiles
                  ? undefined
                  : "Indexing workspace files…"
              : undefined
          }
          dismiss={dismissPopup}
          run={(action) => {
            dismissPopup();
            if (action.disabled) return;
            if (action.key) editor.select(action.key);
            else if (action.path) void editor.open(action.path);
            else runCommand("openFile");
          }}
        />
      )}
      {popup === "recent" && (
        <CommandPalette
          actions={[
            ...recents.map((entry) => ({
              label: `${entry.name} · ${entry.path}`,
              entry,
            })),
            {
              label: "Clear Recent History",
              entry: undefined,
              disabled: !recents.length,
            },
          ]}
          title="Open Recent"
          inputLabel="Search recent files and workspaces"
          placeholder="Search recent files and workspaces…"
          notice={
            recents.length
              ? "Choose an entry to open its native picker."
              : "Recent files and workspaces appear here after you open or save them."
          }
          dismiss={dismissPopup}
          run={(action) => {
            dismissPopup();
            if (action.entry) reopen(action.entry);
            else runCommand("clearRecent");
          }}
        />
      )}
      {currentRename && (
        <RenameSymbolDialog
          origin={currentRename}
          language={language}
          close={() => setRenameOrigin(undefined)}
          apply={(targets, included) =>
            editor.applyWorkspaceEdit(
              currentRename.workspaceId,
              targets,
              included,
              (tab, edits, next) => applyModelEdit(models, tab, edits, next),
            )
          }
        />
      )}
      {popup === "line" && (
        <WorkbenchDialog title="Go to Line/Column" close={dismissPopup}>
          <form
            onSubmit={(event) => {
              event.preventDefault();
              const match = /^([1-9]\d*)(?::([1-9]\d*))?$/.exec(
                lineInput.trim(),
              );
              if (!match) return;
              const line = Number(match[1]);
              const column = Number(match[2] ?? 1);
              if (!Number.isSafeInteger(line) || !Number.isSafeInteger(column))
                return;
              event.currentTarget.closest("dialog")?.close?.();
              dismissPopup();
              editorCommandsReady?.reveal(line, column);
            }}
          >
            <input
              data-initial-focus
              aria-label="Line and column"
              placeholder="Line or line:column"
              pattern="[1-9][0-9]*(:[1-9][0-9]*)?"
              required
              value={lineInput}
              onChange={(event) => setLineInput(event.target.value)}
            />
            <button type="submit" className="quiet-button">
              Go
            </button>
          </form>
        </WorkbenchDialog>
      )}
      {popup === "shortcuts" && (
        <WorkbenchDialog title="Keyboard Shortcuts" close={dismissPopup}>
          <p>
            Use F6 or Shift+F6 to move between workbench regions, including when
            the editor or terminal has focus.
          </p>
          <dl className="shortcut-list">
            {paletteActions
              .filter((command) => command.hint)
              .map(({ id, label, hint }) => (
                <div key={id}>
                  <dt>{label}</dt>
                  <dd>
                    <kbd>{hint}</kbd>
                  </dd>
                </div>
              ))}
          </dl>
        </WorkbenchDialog>
      )}
      {popup === "about" && (
        <WorkbenchDialog title="About Turing" close={dismissPopup}>
          <p>Turing Core v0.1.0</p>
          <p>
            Desktop code editor with workspace search, an integrated terminal,
            and Run &amp; Build.
          </p>
        </WorkbenchDialog>
      )}
    </div>
  );
}
