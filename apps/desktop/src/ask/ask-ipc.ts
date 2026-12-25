import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AskCredentialAction,
  AskEvent,
  AskIndexAction,
  AskIndexStatus,
  AskLocalStatus,
  AskModel,
  AskRequest,
  CloudModelId,
  CloudProvider,
} from "@turing/contracts";

/** Routed by the native host: local when the local server is ready, else cloud with consent. */
export const autoAskModel = { id: "auto", label: "Auto (local first)" };

export const localAskModel: AskModel = {
  id: "llama.cpp",
  label: "llama.cpp",
  location: "local",
};

export const cloudModels: readonly (AskModel & {
  id: CloudModelId;
  provider: CloudProvider;
})[] = [
  {
    id: "openrouter-qwen3-coder",
    label: "Qwen3-Coder via OpenRouter",
    location: "cloud",
    provider: "openRouter",
  },
  {
    id: "anthropic-claude-opus-5-5",
    label: "Claude Opus 5.5",
    location: "cloud",
    provider: "anthropic",
  },
  {
    id: "anthropic-claude-fable-5-2",
    label: "Claude Fable 5.2",
    location: "cloud",
    provider: "anthropic",
  },
  {
    id: "openai-gpt-6-3-astra",
    label: "GPT-6.3 Astra",
    location: "cloud",
    provider: "openAi",
  },
];

export const providerNames: Record<CloudProvider, string> = {
  openRouter: "OpenRouter",
  anthropic: "Anthropic",
  openAi: "OpenAI",
};

export function isCloudModel(id: string): id is CloudModelId {
  return cloudModels.some((model) => model.id === id);
}

/** Display name of the provider behind a cloud model id; undefined for other ids. */
export function providerNameOf(id: string) {
  const provider = cloudModels.find((model) => model.id === id)?.provider;
  return provider && providerNames[provider];
}

export function cloudCredential(
  provider: CloudProvider,
  action: AskCredentialAction,
) {
  return invoke<boolean>("ask_cloud_credential", { provider, action });
}

export function runAsk(
  requestId: string,
  request: AskRequest,
  onEvent: (event: AskEvent) => void,
) {
  return invoke<void>("ask_run", {
    requestId,
    request,
    events: new Channel<AskEvent>(onEvent),
  });
}

export function localAskStatus(localServer: string) {
  return invoke<AskLocalStatus>("ask_local_status", { localServer });
}

export function cancelAsk(requestId: string) {
  return invoke<void>("ask_cancel", { requestId });
}

export function manageAskIndex(workspaceId: string, action: AskIndexAction) {
  return invoke<AskIndexStatus>("ask_index", { workspaceId, action });
}
