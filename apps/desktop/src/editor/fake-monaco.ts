/**
 * Test double for `monaco-editor` with real model/view separation: models
 * hold text, version and an undo stack; editors hold a cursor and scroll
 * position and render a focusable textarea. Load it with
 * `vi.mock("monaco-editor", () => import("./fake-monaco"))`.
 */

import type { editor as Monaco } from "monaco-editor";

type Position = { lineNumber: number; column: number };
type ContentEvent = {
  versionId: number;
  changes: { rangeOffset: number; rangeLength: number; text: string }[];
  isFlush: boolean;
  isEolChange: boolean;
};
type ViewState = { position: Position; scrollTop: number };

const editors: FakeEditor[] = [];
const models: FakeModel[] = [];
const markers = new Map<FakeModel, Map<string, Monaco.IMarkerData[]>>();
const markerListeners = new Set<(resources: FakeUri[]) => void>();

export const providers = new Map<string, Set<string>>();

export class FakeUri {
  constructor(
    readonly scheme: string,
    readonly authority: string,
    readonly path: string,
    readonly query = "",
  ) {}
  with({ query }: { query: string }) {
    return new FakeUri(this.scheme, this.authority, this.path, query);
  }
  toString() {
    const query = this.query ? `?${this.query}` : "";
    return `${this.scheme}://${this.authority}${this.path}${query}`;
  }
}

export class FakeModel {
  version = 1;
  disposed = false;
  private content = new Set<(event: ContentEvent) => void>();
  private undoStack: string[] = [];
  private redoStack: string[] = [];

  constructor(
    public value: string,
    public language: string,
    readonly uri: FakeUri,
  ) {}

  getValue() {
    return this.value;
  }
  getVersionId() {
    return this.version;
  }
  getLanguageId() {
    return this.language;
  }
  getEOL() {
    return "\n";
  }
  getPositionAt(offset: number) {
    const lines = this.value.slice(0, offset).split("\n");
    return {
      lineNumber: lines.length,
      column: (lines.at(-1)?.length ?? 0) + 1,
    };
  }
  pushStackElement() {}
  pushEditOperations(
    _selection: null,
    operations: {
      range: {
        startLineNumber: number;
        startColumn: number;
        endLineNumber: number;
        endColumn: number;
      };
      text: string;
    }[],
  ) {
    const offset = (line: number, column: number) => {
      const lines = this.value.split("\n");
      return (
        lines
          .slice(0, line - 1)
          .reduce((sum, text) => sum + text.length + 1, 0) +
        column -
        1
      );
    };
    let text = this.value;
    for (const { range, text: replacement } of [...operations].reverse()) {
      const start = offset(range.startLineNumber, range.startColumn);
      const end = offset(range.endLineNumber, range.endColumn);
      text = text.slice(0, start) + replacement + text.slice(end);
    }
    this.type(text);
  }
  /** Programmatic replacement, which resets the undo stack like Monaco. */
  setValue(value: string) {
    this.value = value;
    this.undoStack = [];
    this.redoStack = [];
    this.changed(0, 0, "", true);
  }
  /** A user edit made through any view of this model. */
  type(value: string) {
    this.replace(0, this.value.length, value);
  }
  replace(offset: number, length: number, text: string) {
    this.undoStack.push(this.value);
    this.redoStack = [];
    this.value =
      this.value.slice(0, offset) + text + this.value.slice(offset + length);
    this.changed(offset, length, text);
  }
  canUndo() {
    return this.undoStack.length > 0;
  }
  canRedo() {
    return this.redoStack.length > 0;
  }
  undo() {
    const previous = this.undoStack.pop();
    if (previous === undefined) return;
    this.redoStack.push(this.value);
    const length = this.value.length;
    this.value = previous;
    this.changed(0, length, previous);
  }
  redo() {
    const next = this.redoStack.pop();
    if (next === undefined) return;
    this.undoStack.push(this.value);
    const length = this.value.length;
    this.value = next;
    this.changed(0, length, next);
  }
  onDidChangeContent(listener: (event: ContentEvent) => void) {
    return subscribe(this.content, listener);
  }
  validatePosition(position: Position) {
    return position;
  }
  isDisposed() {
    return this.disposed;
  }
  dispose() {
    this.disposed = true;
    for (const editor of editors)
      if (editor.model === this) editor.model = null;
  }
  private changed(
    rangeOffset: number,
    rangeLength: number,
    text: string,
    isFlush = false,
  ) {
    this.version += 1;
    const event = {
      versionId: this.version,
      changes: [{ rangeOffset, rangeLength, text }],
      isFlush,
      isEolChange: false,
    };
    for (const editor of editors)
      if (editor.model === this) editor.notifyContent();
    for (const listener of this.content) listener(event);
  }
}

type Listener = () => void;

function subscribe<T>(listeners: Set<T>, listener: T) {
  listeners.add(listener);
  return { dispose: () => listeners.delete(listener) };
}

export class FakeEditor {
  model: FakeModel | null = null;
  position: Position = { lineNumber: 1, column: 1 };
  scrollTop = 0;
  disposed = false;
  readonly input: HTMLTextAreaElement;
  readonly options: Record<string, unknown> = {};
  readonly triggered: string[] = [];
  private cursor = new Set<Listener>();
  private actions = new Map<string, { isSupported: () => boolean }>();

  constructor(readonly container: HTMLElement) {
    this.input = document.createElement("textarea");
    this.input.setAttribute("aria-label", "File editor");
    container.append(this.input);
  }

  getModel() {
    return this.model;
  }
  setModel(model: FakeModel | null) {
    this.model = model;
    this.position = { lineNumber: 1, column: 1 };
    this.scrollTop = 0;
    this.input.value = model?.value ?? "";
  }
  saveViewState(): ViewState {
    return { position: { ...this.position }, scrollTop: this.scrollTop };
  }
  restoreViewState(state: ViewState) {
    this.position = { ...state.position };
    this.scrollTop = state.scrollTop;
  }
  getPosition() {
    return this.position;
  }
  setPosition(position: Position) {
    this.position = { ...position };
    for (const listener of this.cursor) listener();
  }
  revealPositionInCenter(position: Position) {
    this.scrollTop = position.lineNumber * 10;
  }
  onDidChangeCursorPosition(listener: Listener) {
    return subscribe(this.cursor, listener);
  }
  notifyContent() {
    this.input.value = this.model?.value ?? "";
  }
  addAction({ id, precondition }: { id: string; precondition: string }) {
    this.actions.set(id, {
      isSupported: () =>
        precondition
          .split(" && ")
          .every(
            (key) =>
              key.startsWith("!") ||
              !!providers.get(this.model?.language ?? "")?.has(key),
          ),
    });
    return { dispose: () => this.actions.delete(id) };
  }
  getAction(id: string) {
    return this.actions.get(id);
  }
  trigger(_source: string, id: string) {
    this.triggered.push(id);
    if (id === "undo") this.model?.undo();
    if (id === "redo") this.model?.redo();
  }
  updateOptions(options: Record<string, unknown>) {
    Object.assign(this.options, options);
  }
  focus() {
    this.input.focus();
  }
  dispose() {
    this.disposed = true;
    this.input.remove();
    const index = editors.indexOf(this);
    if (index >= 0) editors.splice(index, 1);
  }
}

/** Every editor and model created since the last reset, in order. */
export const created = {
  editors: [] as FakeEditor[],
  models: [] as FakeModel[],
};

export function resetFakeMonaco() {
  editors.length = 0;
  models.length = 0;
  markers.clear();
  markerListeners.clear();
  providers.clear();
  created.editors.length = 0;
  created.models.length = 0;
  modes.length = 0;
}

export const MarkerSeverity = { Error: 8, Warning: 4, Info: 2, Hint: 1 };

export const Uri = {
  from: ({
    scheme,
    authority = "",
    path,
  }: {
    scheme: string;
    authority?: string;
    path: string;
  }) => new FakeUri(scheme, authority, path),
};

export const editor = {
  defineTheme() {},
  createDiffEditor() {
    return {
      setModel() {},
      dispose() {},
      layout() {},
    };
  },
  create(container: HTMLElement, options: Record<string, unknown>) {
    const instance = new FakeEditor(container);
    instance.updateOptions(options);
    editors.push(instance);
    created.editors.push(instance);
    return instance;
  },
  createModel(value: string, language: string, uri: FakeUri) {
    const model = new FakeModel(value, language, uri);
    models.push(model);
    created.models.push(model);
    return model;
  },
  getModel(uri: FakeUri) {
    return (
      models.find(
        (model) => !model.disposed && model.uri.toString() === uri.toString(),
      ) ?? null
    );
  },
  setModelLanguage(model: FakeModel, language: string) {
    model.language = language;
  },
  onDidChangeMarkers(listener: (resources: FakeUri[]) => void) {
    return subscribe(markerListeners, listener);
  },
  getModelMarkers({
    resource,
    owner,
    take,
  }: {
    resource: FakeUri;
    owner: string;
    take: number;
  }) {
    const model = this.getModel(resource);
    return model ? (markers.get(model)?.get(owner) ?? []).slice(0, take) : [];
  },
  setModelMarkers(
    model: FakeModel,
    owner: string,
    items: Monaco.IMarkerData[],
  ) {
    const byOwner = markers.get(model) ?? new Map();
    byOwner.set(
      owner,
      items.map((item) => ({ ...item, owner })),
    );
    markers.set(model, byOwner);
    for (const listener of markerListeners) listener([model.uri]);
  },
  registerEditorOpener() {
    return { dispose() {} };
  },
};

const modes: { id: string }[] = [];
export const languages = {
  getLanguages: () => modes,
  register(mode: { id: string }) {
    modes.push(mode);
  },
  setMonarchTokensProvider() {},
  setLanguageConfiguration() {},
};
