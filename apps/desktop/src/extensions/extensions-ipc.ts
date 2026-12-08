import { invoke } from "@tauri-apps/api/core";
import type {
  ExtensionContributions,
  ExtensionInstallPreview,
  InstalledExtension,
} from "@turing/contracts";

export const extensions = {
  list: () => invoke<InstalledExtension[]>("extensions_list"),
  pick: () => invoke<ExtensionInstallPreview | null>("extensions_pick"),
  install: (previewId: string) =>
    invoke<InstalledExtension>("extensions_install", { previewId }),
  setEnabled: (id: string, enabled: boolean) =>
    invoke<void>("extensions_set_enabled", { id, enabled }),
  remove: (id: string) => invoke<void>("extensions_remove", { id }),
  contributions: async () =>
    invoke<ExtensionContributions>("extensions_contributions"),
};
