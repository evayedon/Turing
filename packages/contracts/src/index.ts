export type SidebarView =
  "explorer" | "search" | "git" | "extensions" | "memory";

export type {
  DirectoryEntry,
  SelectedFileSnapshot,
  SelectedFileVersion,
  SearchMatch,
  SearchOptions,
  SearchResponse,
  SymbolsResponse,
  WorkspaceSymbol,
  WorkspaceSymbolKind,
  TextFile,
  WorkspaceChanges,
  WorkspaceCommands,
  WorkspaceDescriptor,
  WorkspaceError,
} from "./workspace";

export type {
  TerminalCommands,
  TerminalError,
  TerminalOutput,
  TerminalProfile,
  TerminalSize,
  TerminalStarted,
} from "./terminal";

export type {
  BranchInfo,
  FileState,
  GitCommands,
  GitDiff,
  GitError,
  GitStatus,
  LogEntry,
  StatusEntry,
} from "./git";

export type {
  ExecutionError,
  ExecutionLanguage,
  ExecutionPhase,
  ExecutionSource,
  ExecutionStarted,
  ExecutionStream,
  ExecutionUpdate,
} from "./execution";

export type {
  LanguageAction,
  LanguageCapabilities,
  LanguageCommands,
  LanguageError,
  LanguageEvent,
  LanguageFeature,
  LanguagePosition,
  LanguageServer,
  LanguageUpdate,
  WorkspaceTextEdit,
  WorkspaceFileEdit,
  RenamePreview,
  PrepareRename,
  WorkspaceEditFailure,
} from "./language";
export * from "./drafts";

export type {
  AskCredentialAction,
  AskError,
  CloudModelId,
  CloudProvider,
  AskEvent,
  AskIndexAction,
  AskIndexStatus,
  AskLocalStatus,
  AskModel,
  AskRequest,
  AskSource,
} from "./ask";

export * from "./agent";
export type * from "./mcp";

export type * from "./extensions";

export type * from "./memory";
