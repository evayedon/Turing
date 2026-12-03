import { editedText } from "./workspace-edit";
import type {
  WorkspaceEditResult,
  WorkspaceEditTarget,
} from "./workspace-edit";
import type { RecoveryDraft, WorkspaceTextEdit } from "@turing/contracts";
import { isDirty, useDraftRecovery } from "./use-draft-recovery";
import type { NavigationTarget } from "./navigation";
import {
  activeDocument,
  closeDocumentInGroup,
  closeGroup as closeGroupView,
  createGroups,
  documentsOnlyIn,
  focusAdjacentGroup,
  focusGroup as focusGroupView,
  moveDocumentToNextGroup,
  openDocument,
  removeDocuments,
  splitGroup,
  viewCount,
} from "./editor-groups";
import type { EditorGroups, GroupId } from "./editor-groups";
import { rememberRecent } from "../shell/recent";
import { suggestedFilename } from "./languages";
import {
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type {
  SelectedFileSnapshot,
  TextFile,
  WorkspaceChanges,
  WorkspaceCommands,
} from "@turing/contracts";
import { touches } from "../explorer/use-workspace-watcher";
import {
  invokeWorkspace,
  workspaceErrorMessage,
} from "../explorer/workspace-ipc";

export interface EditorLocation {
  line: number;
  column: number;
}

/** A location to reveal in one document, in one editor group. */
export type EditorReveal = EditorLocation & { key: string; group: GroupId };

type SavedSource = (
  | { kind: "workspace"; workspaceId: string; relativePath: string }
  | { kind: "selected"; fileId: string }
) & { version: string };

export interface EditorTab {
  key: string;
  /** Canonical identity of the document's current source. */
  uri: string;
  /**
   * Advances whenever the source identity or saved state changes (open, save,
   * reload, rename, Save As). Late replies apply only to the revision they
   * were issued for. Typing changes `editRevision`, not this.
   */
  revision: number;
  name: string;
  title: string;
  source: SavedSource | { kind: "untitled" };
  content: string;
  draft: string;
  editRevision?: number;
  editedAt?: number;
  savedVersion?: string;
  changedOnDisk: boolean;
  deletedOnDisk?: boolean;
  diskComparison?: { content: string; version: string };
  keptDraft?: boolean;
  languageOverride?: string;
  saveError?: string;
  recovered?: boolean;
  recoveryNote?: string;
  workspaceEditDraft?: boolean;
}

type NewTab = Omit<EditorTab, "key" | "revision" | "uri">;

export function documentUri(source: EditorTab["source"], name: string) {
  return source.kind === "workspace"
    ? `turing-workspace://${source.workspaceId}/${source.relativePath}`
    : source.kind === "selected"
      ? `turing-file://${source.fileId}`
      : `untitled:${name}`;
}

function workspaceTab(file: TextFile): NewTab {
  return {
    name: file.relativePath.split("/").at(-1) ?? file.relativePath,
    title: file.relativePath,
    source: {
      kind: "workspace",
      workspaceId: file.workspaceId,
      relativePath: file.relativePath,
      version: file.version,
    },
    content: file.content,
    draft: file.content,
    changedOnDisk: false,
  };
}

function selectedTab(file: SelectedFileSnapshot): NewTab {
  return {
    name: file.name,
    title: file.displayPath,
    source: { kind: "selected", fileId: file.fileId, version: file.version },
    content: file.content,
    draft: file.content,
    changedOnDisk: false,
  };
}

function readFile(source: SavedSource) {
  if (source.kind === "selected")
    return invokeWorkspace("file_read", { fileId: source.fileId });
  return invokeWorkspace("fs_read_file", {
    workspaceId: source.workspaceId,
    relativePath: source.relativePath,
  });
}

function writeFile(source: SavedSource, content: string) {
  const expectedVersion = source.version;
  if (source.kind === "selected") {
    return invokeWorkspace("file_write", {
      fileId: source.fileId,
      content,
      expectedVersion,
    });
  }
  return invokeWorkspace("fs_write_file", {
    workspaceId: source.workspaceId,
    relativePath: source.relativePath,
    content,
    expectedVersion,
  });
}

/** Read failures that mean the saved source no longer matches disk. */
const missingOnDisk = [
  "FILE_CONFLICT",
  "NOT_FOUND",
  "NOT_FILE",
  "NOT_DIRECTORY",
  "OUTSIDE_WORKSPACE",
  "INVALID_ENCODING",
  "FILE_TOO_LARGE",
];

/** Compares disk with the saved version; `undefined` if it cannot tell. */
async function diskStatus(source: SavedSource) {
  try {
    const file = await readFile(source);
    return {
      changedOnDisk: file.version !== source.version,
      deletedOnDisk: false,
      version: file.version,
    };
  } catch (cause) {
    if (missingOnDisk.includes(String(cause)))
      return {
        changedOnDisk: true,
        deletedOnDisk: cause === "NOT_FOUND",
        version: undefined,
      };
  }
}

export const AUTO_SAVE_DELAY_MS = 1000;
export const autoSaveKey = "turing:auto-save:v1";

function loadAutoSave() {
  try {
    return window.localStorage.getItem(autoSaveKey) === "true";
  } catch {
    return false;
  }
}
type Operation = "foreground" | "automatic";

type DiscardAction =
  WorkspaceCommands["editor_confirm_discard"]["args"]["action"];

export function useEditor(
  workspaceId: string | undefined,
  native: boolean,
  workspacePath?: string,
) {
  const recovery = useDraftRecovery(native);
  const [tabs, setTabs] = useState<EditorTab[]>([]);
  // Always the latest tabs, so work resumed after an await never acts on, or
  // writes back, a stale snapshot. Every change goes through `commitTabs`.
  const latest = useRef<EditorTab[]>([]);
  const currentWorkspace = useRef(workspaceId);
  const revisions = useRef(0);
  const diskChecks = useRef(new Map<string, symbol>());
  const agentRefreshes = useRef(new Map<string, symbol>());
  const inflight = useRef<Promise<unknown> | null>(null);
  // Groups are views of the documents in `tabs`. Like tabs, every change
  // goes through `commitGroups` so resumed work reads the latest layout.
  const [groups, setGroups] = useState<EditorGroups>(createGroups);
  const latestGroups = useRef<EditorGroups>(groups);
  const activeKey = activeDocument(groups);
  const [reveal, setReveal] = useState<EditorReveal>();
  const [operation, setOperation] = useState<Operation | null>(null);
  const [autoSavePreference, setAutoSave] = useState(loadAutoSave);
  const autoSave = native && autoSavePreference;
  const [exitPending, setExitPending] = useState(false);
  const [error, setError] = useState<string>();
  const pending = useRef<Operation | null>(null);
  const busy = operation !== null;
  const untitledCount = useRef(0);
  const tabSequence = useRef(0);
  const active = tabs.find((tab) => tab.key === activeKey);
  const dirty = tabs.some(isDirty);
  const canSave =
    native &&
    !!active &&
    (active.source.kind === "untitled" ||
      active.draft !== active.content ||
      (active.source.kind === "workspace" && active.deletedOnDisk === true));

  useLayoutEffect(() => {
    currentWorkspace.current = workspaceId;
  }, [workspaceId]);

  function commitTabs(next: (previous: EditorTab[]) => EditorTab[]) {
    const previous = latest.current;
    latest.current = next(previous);
    recovery.track(previous, latest.current, workspacePath);
    setTabs(latest.current);
  }

  function commitGroups(next: (previous: EditorGroups) => EditorGroups) {
    latestGroups.current = next(latestGroups.current);
    setGroups(latestGroups.current);
  }

  function showDocument(key: string, group?: GroupId) {
    commitGroups((previous) => openDocument(previous, key, group));
  }

  function forgetDocuments(keys: Iterable<string>) {
    const closing = new Set(keys);
    if (closing.size)
      commitGroups((previous) => removeDocuments(previous, closing));
  }

  function revealIn(key: string, location: EditorLocation) {
    setReveal({ key, group: latestGroups.current.activeGroup, ...location });
  }

  const find = (key: string) => latest.current.find((tab) => tab.key === key);

  const autoSaveCandidate =
    autoSave && native
      ? tabs.find(
          (tab) =>
            tab.source.kind !== "untitled" &&
            tab.draft !== tab.content &&
            !tab.changedOnDisk &&
            !tab.recovered &&
            !tab.workspaceEditDraft &&
            !tab.saveError,
        )
      : undefined;

  /** Applies `patch` only if `tab` still has the revision it was read at. */
  function update(tab: EditorTab, patch: Partial<EditorTab>) {
    commitTabs((previous) =>
      previous.map((item) => {
        if (item.key !== tab.key || item.revision !== tab.revision) return item;
        const next = { ...item, ...patch };
        return patch.source
          ? {
              ...next,
              deletedOnDisk: false,
              diskComparison: undefined,
              keptDraft: false,
              uri: documentUri(next.source, next.name),
              revision: ++revisions.current,
            }
          : next;
      }),
    );
  }

  async function perform<T>(
    action: () => Promise<T>,
    mode: Operation = "foreground",
  ) {
    // A user action requested while Auto Save writes runs after it instead
    // of being dropped; it then reads the latest tabs.
    while (mode === "foreground" && pending.current === "automatic")
      await inflight.current?.catch(() => {});
    if (pending.current) return;
    pending.current = mode;
    setOperation(mode);
    if (mode === "foreground") setError(undefined);
    const run = (async () => {
      try {
        return await action();
      } catch (cause) {
        setError(workspaceErrorMessage(cause));
      } finally {
        pending.current = null;
        setOperation(null);
      }
    })();
    inflight.current = run;
    return run;
  }

  function confirmDiscard(action: DiscardAction) {
    if (!native) return window.confirm("Discard the unsaved changes?");
    return invokeWorkspace("editor_confirm_discard", { action });
  }

  /** Shows a document in a group, the active group by default. */
  function select(key: string, group?: GroupId) {
    if (pending.current) return;
    showDocument(key, group);
    setError(undefined);
  }

  function focusGroup(group: GroupId) {
    commitGroups((previous) => focusGroupView(previous, group));
  }

  function focusNextGroup(direction: 1 | -1) {
    commitGroups((previous) => focusAdjacentGroup(previous, direction));
  }

  /** Opens a group's shown document in a new group to its right. */
  function splitEditor(group?: GroupId) {
    if (pending.current) return;
    commitGroups((previous) => splitGroup(previous, group));
  }

  /** Moves the active document into the next group to the right. */
  function moveEditorToNextGroup() {
    if (pending.current) return;
    commitGroups((previous) => {
      const key = activeDocument(previous);
      return key ? moveDocumentToNextGroup(previous, key) : previous;
    });
  }

  function navigate(target: NavigationTarget, location: EditorLocation) {
    if (pending.current) return;
    if ("tab" in target) {
      select(target.tab.key);
      revealIn(target.tab.key, location);
    } else {
      void open(target.relativePath, location);
    }
  }

  function addTab(tab: NewTab) {
    const key = String(++tabSequence.current);
    commitTabs((previous) => [
      ...previous,
      {
        ...tab,
        key,
        uri:
          tab.source.kind === "untitled"
            ? `untitled:${crypto.randomUUID()}`
            : documentUri(tab.source, tab.name),
        revision: ++revisions.current,
      },
    ]);
    showDocument(key);
    return key;
  }

  function open(relativePath: string, location?: EditorLocation) {
    if (!workspaceId || pending.current) return;
    const existing = tabs.find(
      (tab) =>
        tab.source.kind === "workspace" &&
        tab.source.workspaceId === workspaceId &&
        tab.source.relativePath === relativePath,
    );
    if (existing) {
      select(existing.key);
      if (location) revealIn(existing.key, location);
      return;
    }
    return perform(async () => {
      const file = await invokeWorkspace("fs_read_file", {
        workspaceId,
        relativePath,
      });
      // The workspace was closed or replaced while reading: drop the reply.
      if (currentWorkspace.current !== workspaceId) return;
      const key = addTab(workspaceTab(file));
      if (location) revealIn(key, location);
    });
  }

  function openWorkspaceRevision(
    relativePath: string,
    version: string,
    location: EditorLocation,
  ) {
    if (!workspaceId) return Promise.resolve(undefined);
    return perform(async () => {
      const file = await invokeWorkspace("fs_read_file", {
        workspaceId,
        relativePath,
      });
      if (currentWorkspace.current !== workspaceId) return;

      const existing = latest.current.find(
        (tab) =>
          tab.source.kind === "workspace" &&
          tab.source.workspaceId === workspaceId &&
          tab.source.relativePath === relativePath,
      );
      if (
        file.version !== version ||
        (existing && (existing.savedVersion !== version || isDirty(existing)))
      ) {
        return false;
      }
      const key = existing?.key ?? addTab(workspaceTab(file));
      if (existing) showDocument(key);
      revealIn(key, location);
      return true;
    });
  }

  function openFile(recentPath?: string) {
    if (!native) return;
    return perform(async () => {
      const file = await invokeWorkspace(
        "file_open",
        recentPath ? { recentPath } : undefined,
      );
      if (!file) return;
      rememberRecent({ kind: "file", name: file.name, path: file.displayPath });
      const existing = latest.current.find(
        (tab) =>
          tab.source.kind === "selected" && tab.source.fileId === file.fileId,
      );
      if (existing) {
        showDocument(existing.key);
      } else {
        addTab(selectedTab(file));
      }
    });
  }

  function restoreDraft(entry: RecoveryDraft) {
    return perform(async () => {
      const source = entry.source;
      let tab: NewTab | undefined;
      let recoveryNote: string | undefined;
      if (source.kind === "workspace") {
        if (!workspaceId || !(await recovery.matches(entry.id, workspaceId))) {
          setError("Open the original workspace to restore this draft.");
          return;
        }
        if (currentWorkspace.current !== workspaceId) return;
        try {
          const file = await invokeWorkspace("fs_read_file", {
            workspaceId,
            relativePath: source.relativePath,
          });
          if (currentWorkspace.current !== workspaceId) return;
          const alreadyOpen = latest.current.some(
            ({ source: open }) =>
              open.kind === "workspace" &&
              open.workspaceId === workspaceId &&
              open.relativePath === source.relativePath,
          );
          if (alreadyOpen) {
            recoveryNote =
              "The original file is already open. Save As can save this recovered copy.";
          } else if (file.content === entry.draft) {
            await recovery.remove(entry.id);
            addTab(workspaceTab(file));
            return;
          } else {
            tab = {
              ...workspaceTab(file),
              source: {
                kind: "workspace",
                workspaceId,
                relativePath: source.relativePath,
                version: source.version,
              },
              changedOnDisk: file.version !== source.version,
            };
          }
        } catch (cause) {
          if (currentWorkspace.current !== workspaceId) return;
          if (!missingOnDisk.includes(String(cause))) throw cause;
          recoveryNote =
            "The original file is missing or unavailable. Save As can save this recovered copy.";
        }
      }
      const key = addTab({
        ...(tab ?? {
          name: `Recovered-${++untitledCount.current}-${entry.name}`,
          title: entry.title,
          source: { kind: "untitled" },
          content: "",
          changedOnDisk: false,
        }),
        draft: entry.draft,
        recovered: true,
        recoveryNote,
        languageOverride: entry.languageOverride,
      });
      await recovery.recovered(entry, key);
    });
  }

  function discardDraft(entry: RecoveryDraft) {
    return perform(async () => {
      if (await confirmDiscard("tab")) await recovery.remove(entry.id);
    });
  }

  function newFile() {
    if (pending.current) return;
    const name = `Untitled-${++untitledCount.current}`;
    addTab({
      name,
      title: name,
      source: { kind: "untitled" },
      content: "",
      draft: "",
      changedOnDisk: false,
    });
    setError(undefined);
  }

  function createWorkspaceFile(parent: string, name: string) {
    if (!workspaceId) return;
    return perform(async () => {
      const target = parent ? `${parent}/${name}` : name;
      if (
        latest.current.some(
          ({ source }) =>
            source.kind === "workspace" &&
            source.workspaceId === workspaceId &&
            source.relativePath === target,
        )
      )
        throw "NAME_TAKEN";
      const file = await invokeWorkspace("workspace_create_file", {
        workspaceId,
        parent,
        name,
      });
      if (currentWorkspace.current !== workspaceId) return file.relativePath;
      addTab(workspaceTab(file));
      return file.relativePath;
    });
  }

  function renameWorkspaceEntry(
    relativePath: string,
    name: string,
    expectedIdentity: string,
  ) {
    if (!workspaceId) return;
    const slash = relativePath.lastIndexOf("/");
    const target = `${relativePath.slice(0, slash + 1)}${name}`;
    const belongs = (path: string, base: string) =>
      path === base || path.startsWith(`${base}/`);
    return perform(async () => {
      if (
        latest.current.some(
          ({ source }) =>
            source.kind === "workspace" &&
            source.workspaceId === workspaceId &&
            belongs(source.relativePath, target) &&
            !belongs(source.relativePath, relativePath),
        )
      )
        throw "NAME_TAKEN";
      const next = await invokeWorkspace("workspace_rename_entry", {
        workspaceId,
        relativePath,
        name,
        expectedIdentity,
      });
      commitTabs((previous) =>
        previous.map((item) => {
          const { source } = item;
          if (
            source.kind !== "workspace" ||
            source.workspaceId !== workspaceId ||
            !belongs(source.relativePath, relativePath)
          )
            return item;
          const newPath = next + source.relativePath.slice(relativePath.length);
          const renamed = { ...source, relativePath: newPath };
          return {
            ...item,
            title: newPath,
            name: newPath.split("/").at(-1) ?? item.name,
            source: renamed,
            uri: documentUri(renamed, item.name),
            revision: ++revisions.current,
          };
        }),
      );
      return next;
    });
  }

  async function releaseFile(tab: EditorTab, otherTabs: EditorTab[]) {
    if (tab.source.kind !== "selected") return;
    const fileId = tab.source.fileId;
    if (
      otherTabs.some(
        (other) =>
          other.key !== tab.key &&
          other.source.kind === "selected" &&
          other.source.fileId === fileId,
      )
    )
      return;
    await invokeWorkspace("file_close", { fileId });
  }

  /**
   * Closes a document's tab in one group (the active one by default). The
   * document itself closes only with its last view.
   */
  function close({ key }: EditorTab, group?: GroupId) {
    return perform(async () => {
      const tab = find(key);
      if (!tab) return;
      const from = group ?? latestGroups.current.activeGroup;
      const shown = latestGroups.current.groups.some(
        ({ id, keys }) => id === from && keys.includes(key),
      );
      if (!shown) return;
      if (viewCount(latestGroups.current, key) > 1) {
        commitGroups((previous) => closeDocumentInGroup(previous, key, from));
        return;
      }
      if (isDirty(tab) && !(await confirmDiscard("tab"))) return;
      await releaseFile(tab, latest.current);
      commitTabs((previous) => previous.filter((item) => item.key !== key));
      forgetDocuments([key]);
    });
  }

  /**
   * Closes a group. Documents only it was showing close with it, after a
   * discard confirmation for each unsaved one.
   */
  function closeGroup(group?: GroupId) {
    return perform(async () => {
      const id = group ?? latestGroups.current.activeGroup;
      if (latestGroups.current.groups.length < 2) return;
      const closing = documentsOnlyIn(latestGroups.current, id).flatMap(
        (key) => find(key) ?? [],
      );
      for (const tab of closing)
        if (isDirty(tab) && !(await confirmDiscard("tab"))) return;
      const remaining = [...closing];
      try {
        while (remaining.length) {
          await releaseFile(remaining[0], latest.current);
          remaining.shift();
        }
      } finally {
        // A failed grant release keeps the group and its unreleased tabs.
        const kept = new Set(remaining.map(({ key }) => key));
        const closed = closing.flatMap(({ key }) =>
          kept.has(key) ? [] : [key],
        );
        commitTabs((previous) =>
          previous.filter(({ key }) => !closed.includes(key)),
        );
        if (!kept.size)
          commitGroups((previous) => closeGroupView(previous, id));
        forgetDocuments(closed);
      }
    });
  }

  function closeAll() {
    return perform(async () => {
      if (latest.current.some(isDirty) && !(await confirmDiscard("closeAll")))
        return;
      const remaining = [...latest.current];
      try {
        while (remaining.length) {
          await releaseFile(remaining[0], remaining);
          remaining.shift();
        }
      } finally {
        const kept = new Set(remaining.map(({ key }) => key));
        const closed = latest.current.flatMap(({ key }) =>
          kept.has(key) ? [] : [key],
        );
        commitTabs((previous) => previous.filter(({ key }) => kept.has(key)));
        forgetDocuments(closed);
      }
    });
  }

  function edit(tab: EditorTab, draft: string) {
    if (pending.current === "foreground") return;
    // An older draft can finish saving before Monaco delivers its next edit.
    // Apply the edit to the current tab without replacing its saved version.
    commitTabs((previous) =>
      previous.map((item) =>
        item.key === tab.key
          ? {
              ...item,
              draft,
              editedAt: performance.now(),
              editRevision: (item.editRevision ?? 0) + 1,
              saveError: undefined,
            }
          : item,
      ),
    );
  }

  function setLanguage(languageOverride: string | undefined) {
    if (!active) return;
    update(active, { languageOverride });
  }

  function snapshotWorkspaceDocuments(id: string) {
    const documents = new Map<string, EditorTab>();
    for (const tab of latest.current) {
      if (tab.source.kind === "workspace" && tab.source.workspaceId === id)
        documents.set(tab.source.relativePath, tab);
    }
    return documents;
  }

  function applyWorkspaceEdit(
    id: string,
    targets: readonly WorkspaceEditTarget[],
    included: ReadonlySet<string>,
    applyToModel: (
      tab: EditorTab,
      edits: readonly WorkspaceTextEdit[],
      next: string,
    ) => boolean,
  ) {
    return perform(async () => {
      const results: WorkspaceEditResult[] = [];
      for (const target of targets) {
        const { path } = target;
        const conflict = (reason: string) =>
          results.push({ path, outcome: "conflict", reason });
        if (!included.has(path)) {
          results.push({ path, outcome: "excluded" });
          continue;
        }
        const source = {
          kind: "workspace" as const,
          workspaceId: id,
          relativePath: path,
          version: target.baseVersion,
        };
        const check = () => {
          if (currentWorkspace.current !== id) return "The workspace changed.";
          const tab = snapshotWorkspaceDocuments(id).get(path);
          if (
            tab?.recovered ||
            target.tab?.recovered ||
            recovery.available.some(
              ({ source }) =>
                source.kind === "workspace" &&
                source.root === workspacePath &&
                source.relativePath === path,
            )
          )
            return "This file has a recovered draft.";
          if (tab?.changedOnDisk || target.tab?.changedOnDisk)
            return "The workspace watcher flagged a disk change.";
          if (
            target.stale ||
            tab?.uri !== target.tab?.uri ||
            tab?.revision !== target.tab?.revision ||
            tab?.editRevision !== target.tab?.editRevision
          )
            return "The editor document changed since the preview.";
          if (
            tab?.source.kind === "workspace" &&
            tab.source.version !== target.baseVersion
          )
            return "The disk version differs from the preview.";
        };
        const initialConflict = check();
        if (initialConflict) {
          conflict(initialConflict);
          continue;
        }
        try {
          const disk = await readFile(source);
          const afterReadConflict = check();
          if (afterReadConflict || disk.version !== target.baseVersion) {
            conflict(
              afterReadConflict ?? "The disk version differs from the preview.",
            );
            continue;
          }
          const tab = snapshotWorkspaceDocuments(id).get(path);
          const next = editedText(tab?.draft ?? disk.content, target.edits);
          if (next === undefined) {
            conflict("The preview text no longer matches the file.");
          } else if (tab) {
            if (!applyToModel(tab, target.edits, next)) {
              conflict("The editor model no longer matches the preview.");
              continue;
            }
            update(tab, {
              draft: next,
              editRevision: (tab.editRevision ?? 0) + 1,
              workspaceEditDraft: true,
              saveError: undefined,
            });
            results.push({ path, outcome: "draft" });
          } else {
            await writeFile(source, next);
            results.push({ path, outcome: "saved" });
          }
        } catch (cause) {
          conflict(workspaceErrorMessage(cause));
        }
      }
      return results;
    });
  }

  function saveAs(tab = active) {
    if (!tab || !native) return;
    const { key } = tab;
    return perform(async () => {
      const active = find(key);
      if (!active) return;
      const file = await invokeWorkspace("file_save_as", {
        content: active.draft,
        suggestedName: suggestedFilename(active),
      });
      if (!file) return;
      rememberRecent({ kind: "file", name: file.name, path: file.displayPath });
      update(active, {
        ...selectedTab({ ...file, content: active.draft }),
        saveError: undefined,
        recovered: false,
        workspaceEditDraft: false,
      });
      if (
        active.source.kind === "selected" &&
        active.source.fileId !== file.fileId
      ) {
        await releaseFile(active, latest.current);
      }
    });
  }

  function saveTab({ key }: EditorTab, mode: Operation = "foreground") {
    return perform(async () => {
      // Save what the tab holds now, which may postdate the request.
      const tab = find(key);
      if (!tab || tab.source.kind === "untitled") return;
      const { source, draft } = tab;
      try {
        let version: string | null;
        if (tab.deletedOnDisk && source.kind === "workspace") {
          if (mode === "automatic") return;
          if (currentWorkspace.current !== source.workspaceId) return;
          version = await invokeWorkspace("fs_write_file", {
            workspaceId: source.workspaceId,
            relativePath: source.relativePath,
            expectedVersion: source.version,
            content: draft,
            recreate: true,
          });
        } else {
          version = await writeFile(source, draft);
        }
        if (version === null) return;
        update(tab, {
          content: draft,
          savedVersion: version,
          recovered: false,
          workspaceEditDraft: false,
          source: { ...source, version },
          changedOnDisk: false,
          saveError: undefined,
        });
      } catch (cause) {
        const conflict = cause === "FILE_CONFLICT" || cause === "SAVE_RACE";
        const message = workspaceErrorMessage(cause);
        update(tab, {
          saveError:
            mode === "automatic" ? `Auto Save failed. ${message}` : message,
          ...(conflict || cause === "NOT_FOUND" ? { changedOnDisk: true } : {}),
          ...(cause === "NOT_FOUND" ? { deletedOnDisk: true } : {}),
        });
      }
    }, mode);
  }

  function save() {
    if (!active || !canSave) return;
    return active.source.kind === "untitled" ? saveAs() : saveTab(active);
  }

  function toggleAutoSave() {
    if (!native) return;
    if (!autoSave) {
      commitTabs((previous) =>
        previous.map((tab) =>
          tab.saveError ? { ...tab, saveError: undefined } : tab,
        ),
      );
    }
    setAutoSave(!autoSave);
    try {
      window.localStorage.setItem(autoSaveKey, String(!autoSave));
    } catch {
      // The preference still applies for this session.
    }
  }

  const runAutoSave = useEffectEvent((tab: EditorTab) => {
    if (autoSaveCandidate === tab) void saveTab(tab, "automatic");
  });

  useEffect(() => {
    if (busy || !autoSaveCandidate) return;
    const timeout = window.setTimeout(
      () => runAutoSave(autoSaveCandidate),
      AUTO_SAVE_DELAY_MS,
    );
    return () => window.clearTimeout(timeout);
  }, [autoSaveCandidate, busy]);

  function reload(tab = active) {
    if (!tab || tab.source.kind === "untitled") return;
    const { key } = tab;
    return perform(async () => {
      const active = find(key);
      if (!active || active.source.kind === "untitled") return;
      const source = active.source;
      if (active.draft !== active.content && !(await confirmDiscard("reload")))
        return;
      const file = await readFile(source);
      update(active, {
        content: file.content,
        draft: file.content,
        recovered: false,
        workspaceEditDraft: false,
        source: { ...source, version: file.version },
        changedOnDisk: false,
        saveError: undefined,
      });
    });
  }

  function changeWorkspace(action: () => Promise<boolean | undefined>) {
    return perform(async () => {
      const workspaceTabs = latest.current.filter(
        (tab) => tab.source.kind === "workspace",
      );
      if (workspaceTabs.some(isDirty) && !(await confirmDiscard("workspace")))
        return;
      if (await action()) {
        commitTabs((previous) =>
          previous.filter((tab) => tab.source.kind !== "workspace"),
        );
        forgetDocuments(workspaceTabs.map(({ key }) => key));
      }
    });
  }

  const onNativeClose = useEffectEvent(() => {
    if (pending.current === "automatic") {
      setExitPending(true);
      return;
    }
    setExitPending(false);
    void perform(async () => {
      if (!dirty || (await confirmDiscard("exit"))) {
        try {
          await recovery.prepareExit();
          await invokeWorkspace("editor_exit", undefined);
        } catch (cause) {
          recovery.track([], latest.current, workspacePath);
          throw cause;
        }
      }
    });
  });

  useEffect(() => {
    if (!exitPending || busy) return;
    const timeout = window.setTimeout(() => onNativeClose(), 0);
    return () => window.clearTimeout(timeout);
  }, [exitPending, busy]);

  useEffect(() => {
    function onUnload(event: BeforeUnloadEvent) {
      if (dirty) {
        event.preventDefault();
        event.returnValue = true;
      }
    }
    function onClose() {
      onNativeClose();
    }
    if (native) window.addEventListener("turing-close-requested", onClose);
    window.addEventListener("beforeunload", onUnload);
    return () => {
      window.removeEventListener("turing-close-requested", onClose);
      window.removeEventListener("beforeunload", onUnload);
    };
  }, [dirty, native]);

  async function checkDisk(tab: EditorTab, fallback = false) {
    const { source, key, revision } = tab;
    if (source.kind === "untitled") return;
    const check = Symbol();
    diskChecks.current.set(key, check);
    try {
      const status = await diskStatus(source);
      const current = find(key);
      if (
        !status ||
        diskChecks.current.get(key) !== check ||
        current?.revision !== revision ||
        (source.kind === "workspace" &&
          currentWorkspace.current !== source.workspaceId) ||
        (fallback && pending.current)
      )
        return;
      if (
        current.changedOnDisk !== status.changedOnDisk ||
        Boolean(current.deletedOnDisk) !== status.deletedOnDisk ||
        (current.diskComparison &&
          current.diskComparison.version !== status.version)
      )
        update(current, {
          changedOnDisk: status.changedOnDisk,
          deletedOnDisk: status.deletedOnDisk,
          diskComparison: undefined,
          keptDraft: false,
        });
    } finally {
      if (diskChecks.current.get(key) === check) diskChecks.current.delete(key);
    }
  }

  function compareDisk(tab: EditorTab) {
    if (tab.diskComparison) {
      update(tab, { diskComparison: undefined });
      return;
    }
    return perform(async () => {
      const current = find(tab.key);
      if (!current || current.source.kind === "untitled") return;
      const file = await readFile(current.source);
      if (
        current.source.kind === "workspace" &&
        currentWorkspace.current !== current.source.workspaceId
      )
        return;
      const latestTab = find(tab.key);
      if (!latestTab?.changedOnDisk || latestTab.deletedOnDisk) return;
      update(current, {
        diskComparison: { content: file.content, version: file.version },
      });
    });
  }

  function keepDraft(tab: EditorTab) {
    update(tab, { keptDraft: true, diskComparison: undefined });
  }

  const checkActive = useEffectEvent(async () => {
    if (active && !pending.current) await checkDisk(active, true);
  });

  async function refreshAgentFile(id: string, path: string, expected: string) {
    if (currentWorkspace.current !== id || pending.current) return;
    const tab = latest.current.find(
      ({ source }) =>
        source.kind === "workspace" &&
        source.workspaceId === id &&
        source.relativePath === path,
    );
    if (!tab || tab.source.kind !== "workspace" || isDirty(tab)) return;
    const source = tab.source;
    const refresh = Symbol();
    agentRefreshes.current.set(tab.key, refresh);
    try {
      const file = await readFile(source);
      const current = find(tab.key);
      if (
        agentRefreshes.current.get(tab.key) !== refresh ||
        currentWorkspace.current !== id ||
        pending.current ||
        !current ||
        current.revision !== tab.revision ||
        current.editRevision !== tab.editRevision ||
        isDirty(current) ||
        file.content !== expected ||
        (file.version === source.version && !current.changedOnDisk)
      )
        return;
      update(current, {
        content: file.content,
        draft: file.content,
        source: { ...source, version: file.version },
        changedOnDisk: false,
        saveError: undefined,
      });
    } catch {
      // The workspace watcher handles removed or unreadable files.
    } finally {
      if (agentRefreshes.current.get(tab.key) === refresh)
        agentRefreshes.current.delete(tab.key);
    }
  }

  async function applyDiskChanges(id: string, changes: WorkspaceChanges) {
    if (currentWorkspace.current !== id) return;
    await Promise.all(
      latest.current
        .filter(
          ({ source }) =>
            source.kind === "workspace" &&
            source.workspaceId === id &&
            touches(changes, source.relativePath),
        )
        .map((tab) => checkDisk(tab)),
    );
  }

  useEffect(() => {
    if (!activeKey || !native) return;
    function check() {
      if (!document.hidden) void checkActive();
    }
    const interval = window.setInterval(check, 4_000);
    window.addEventListener("focus", check);
    return () => {
      window.clearInterval(interval);
      window.removeEventListener("focus", check);
    };
  }, [activeKey, native]);

  return {
    tabs,
    groups,
    active,
    reveal,
    recoveryDrafts: recovery.available,
    recoveryError: recovery.error,
    restoreDraft,
    discardDraft,
    busy,
    error: error ?? active?.saveError,
    readOnly: operation === "foreground",
    canSave,
    autoSave,
    toggleAutoSave,
    select,
    navigate,
    open,
    openWorkspaceRevision,
    openFile,
    newFile,
    createWorkspaceFile,
    renameWorkspaceEntry,
    close,
    closeAll,
    closeGroup,
    focusGroup,
    focusNextGroup,
    splitEditor,
    moveEditorToNextGroup,
    edit,
    save,
    saveAs,
    setLanguage,
    reload,
    changeWorkspace,
    applyDiskChanges,
    refreshAgentFile,
    compareDisk,
    keepDraft,
    snapshotWorkspaceDocuments,
    applyWorkspaceEdit,
  };
}
