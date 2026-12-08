export type ExtensionError =
  | "INVALID_MANIFEST"
  | "UNSUPPORTED_VERSION"
  | "UNKNOWN_COMMAND"
  | "UNKNOWN_TOKEN"
  | "CONTRAST_TOO_LOW"
  | "INVALID_SOURCE"
  | "UNSAFE_ENTRY"
  | "TOO_LARGE"
  | "NOT_FOUND"
  | "APPROVAL_DECLINED"
  | "IO";

export interface ExtensionCommand {
  title: string;
  command: string;
}

export interface ExtensionTheme {
  label: string;
  tokens: Record<string, string>;
}

export interface ExtensionSnippet {
  language: string;
  prefix: string;
  body: string[];
  description: string | null;
}

export interface ExtensionManifest {
  manifestVersion: 1;
  id: string;
  version: string;
  displayName: string;
  capabilities: {
    commands: ExtensionCommand[] | null;
    themes: ExtensionTheme[] | null;
    snippets: ExtensionSnippet[] | null;
  };
}

export interface ExtensionInstallPreview {
  previewId: string;
  manifest: ExtensionManifest;
  updateOf: string | null;
  changed: string[];
}

export interface InstalledExtension {
  id: string;
  version: string;
  displayName: string;
  enabled: boolean;
  capabilities: string[];
}

export interface ExtensionContributions {
  commands: [displayName: string, command: ExtensionCommand][];
  themes: [extensionId: string, theme: ExtensionTheme][];
  snippets: ExtensionSnippet[];
}
