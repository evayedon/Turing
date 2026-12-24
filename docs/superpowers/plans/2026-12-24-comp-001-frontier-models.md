# COMP-001 Frontier Models Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add Claude Opus 5.5, Claude Fable 5.2 (Anthropic) and GPT-6.3 Astra (OpenAI) as fixed-list cloud models with per-provider keys. Every cloud feature can use them: Ask, Agent, brief draft, lesson draft and Measure.

**Architecture:** A provider table in `ask/cloud.rs` replaces the single OpenRouter constants. OpenRouter and OpenAI share the existing OpenAI-format wire code. A new `ask/anthropic.rs` speaks the Anthropic Messages API: a streamed text reply for Ask and drafts, and a streamed tool-calling turn for the Agent. Raw `reqwest` through Turing's hardened client, with no SDK crate.

**Tech Stack:** Rust (Tauri 2, reqwest 0.13, keyring 3, serde_json), React/TypeScript, `@turing/contracts`, Vitest.

**Spec:** `docs/superpowers/specs/2026-12-24-comp-001-frontier-models-design.md`

## Global Constraints

- Model table, exactly:
  - `openrouter-qwen3-coder` → OpenRouter `qwen/qwen3-coder` "Qwen3-Coder via OpenRouter"
  - `anthropic-claude-opus-5-5` → Anthropic `claude-opus-5-5` "Claude Opus 5.5"
  - `anthropic-claude-fable-5-2` → Anthropic `claude-fable-5-2` "Claude Fable 5.2"
  - `openai-gpt-6-3-astra` → OpenAI `gpt-6.3-astra` "GPT-6.3 Astra"
- Endpoints are constants:
  - OpenRouter `https://openrouter.ai/api/v1/chat/completions`
  - Anthropic `https://api.anthropic.com/v1/messages`
  - OpenAI `https://api.openai.com/v1/chat/completions`
- Auth headers:
  - OpenRouter and OpenAI: `Authorization: Bearer <key>`.
  - Anthropic: `x-api-key: <key>` plus `anthropic-version: 2026-10-21`.
  - Every key header value is `set_sensitive(true)`. A request carries only its own provider's
    header.
- Keychain service is `dev.turingcore.ide`. Accounts are `ask-openrouter` (unchanged),
  `ask-anthropic` and `ask-openai`. Every provider uses the same key validation: trimmed,
  1–512 bytes, ASCII graphic.
- Serde provider names: `"openRouter"`, `"anthropic"`, `"openAi"`. Display names: `OpenRouter`,
  `Anthropic`, `OpenAI`.
- Output limits and effort:
  - OpenRouter keeps today's values (Ask 512, drafts 3000, Agent 4096; no effort field).
  - Anthropic and OpenAI use max(requested, 8192) for Ask, drafts and lessons at effort
    `"medium"`, and 32000 for the Agent at effort `"high"`.
  - Anthropic sends effort as `output_config.effort`; OpenAI sends it as `reasoning_effort`.
- The Anthropic request never sends `thinking`, `temperature`, `top_p`, `top_k`, `fallbacks`,
  or a forced `tool_choice`.
- `store: false` on every OpenAI-format cloud request. Only OpenRouter gets the `provider` routing
  object.
- The cloud HTTP timeout is 600 s (was 120 s). The local timeout is unchanged. The existing caps
  stay: 1 MiB per response and 64 KiB per SSE line.
- Consent privacy sentences, verbatim:
  - OpenRouter keeps the existing text.
  - Anthropic: "Anthropic receives this request under its API data policy."
  - Fable 5.2 adds: "Anthropic retains requests to Claude Fable 5.2 for 30 days."
  - OpenAI: "OpenAI receives this request under its API data policy. Turing asks it not to store
    the response (store: false)."
- New error code `providerRefused`, with the message "The model declined this request." It is
  raised when Anthropic answers `stop_reason: "refusal"`.
- Keys, prompts and memory text are never logged or put in errors (AGENTS.md).
- Reference for the Anthropic wire format (read-only):
  `/private/tmp/claude-501/bundled-skills/2.1.353/377eb237f4dcfa8913d25abe1a5eb6f8/claude-api/curl/examples.md`
  and `.../shared/tool-use-concepts.md`. If that folder is gone, use
  https://platform.claude.com/docs/en/api/messages.

## Review Focus

1. A key saved for one provider is never sent to another provider's host: pinned in Task 1
   (`each_provider_sends_only_its_own_key_header`).
2. Task evidence written before this change records the cloud model as `qwen/qwen3-coder`; a
   lesson draft from such a record must still route to OpenRouter. Pinned in Task 1
   (`old_cloud_evidence_still_resolves_to_openrouter`).
3. Anthropic streams interleave `ping` events and can end with an `error` event, for example
   `overloaded_error`. Ping is ignored; overloaded maps to `providerUnavailable` and any other
   error to `inferenceFailed`. Pinned in Task 2.
4. An Agent turn with two `tool_use` blocks must send both results in one user message, and a turn
   after the planning → execution tool change must drop the earlier thinking blocks rather than
   get a 400. Pinned in Task 3.
5. A saved Ask, Agent or Measure model choice of an id that isn't on the list falls back to the
   default instead of sending an unknown id. Pinned in Task 4.

---

### Task 1: Provider table, per-provider keys, OpenAI provider

**Files:**

- Modify: `apps/desktop/src-tauri/src/ask/cloud.rs`
  - Replace `MODEL`/`ID`/`ENDPOINT`/`ACCOUNT`.
  - Add the table, `authorization(provider)`, `request(...)`, and the credential command with a
    provider argument.
  - Consent text per model.
- Modify: `apps/desktop/src-tauri/src/ask.rs`
  - Model routing in `ask_run`; `infer_messages` and `response_error` take a target or provider.
  - Cloud timeout 600 s.
- Modify: `apps/desktop/src-tauri/src/agent/model.rs`
  - `Endpoint.cloud: Option<&'static CloudModel>`; the OpenAI-format body per provider.
- Modify: `apps/desktop/src-tauri/src/agent/service.rs` (`select_model`), `apps/desktop/src-tauri/src/agent.rs` (`CloudScope.notice`), `apps/desktop/src-tauri/src/agent/approval.rs` (show the notice).
- Modify: `apps/desktop/src-tauri/src/memory/commands.rs` (brief draft and lesson draft routing, dialog titles), `apps/desktop/src-tauri/src/memory/draft.rs` (review text names the provider), `apps/desktop/src-tauri/src/memory/measure*.rs` only where they construct a `CloudScope` or `Endpoint`.
- Test: in-file `#[cfg(test)]` modules of the files above.

**Interfaces:**

- Produces (in `crate::ask::cloud`):
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
  #[serde(rename_all = "camelCase")]
  pub enum Provider { OpenRouter, Anthropic, OpenAi }
  impl Provider {
      pub fn name(self) -> &'static str;      // "OpenRouter" | "Anthropic" | "OpenAI"
      pub fn endpoint(self) -> &'static str;
      fn account(self) -> &'static str;
  }
  pub struct CloudModel { pub id: &'static str, pub provider: Provider,
                          pub api_model: &'static str, pub label: &'static str }
  impl CloudModel {
      pub fn output_tokens(&self, requested: u32) -> u32; // OpenRouter: requested; else max(requested, 8192)
      pub fn agent_output_tokens(&self) -> u32;           // OpenRouter 4096; else 32000
      pub fn effort(&self, agent: bool) -> Option<&'static str>; // OpenRouter None; else medium/high
      pub fn notice(&self) -> &'static str;               // privacy sentence(s) per Global Constraints
  }
  pub static MODELS: [CloudModel; N];   // Task 1: OpenRouter + OpenAI rows; Task 2 adds the two Anthropic rows
  pub fn model(id: &str) -> Option<&'static CloudModel>;
  pub fn by_api_model(api: &str) -> Option<&'static CloudModel>;
  pub(crate) fn request(client: &reqwest::Client, model: &CloudModel)
      -> Result<reqwest::RequestBuilder, Error>; // POST endpoint + only this provider's auth headers + content-type
  #[tauri::command] pub async fn ask_cloud_credential(window, provider: Provider, action: CredentialAction) -> Result<bool, Error>;
  ```
- Produces (in `crate::ask`):
  ```rust
  pub(crate) enum Target<'a> { Local(Option<&'a str>), Cloud(&'static CloudModel) }
  pub(crate) async fn infer_messages(request, target: Target<'_>, messages: Vec<Value>, max_tokens: u32, emit) -> Result<Option<Usage>, Error>;
  pub(crate) fn response_error(status, provider: Option<Provider>) -> Error; // 404 → ProviderNoPrivateRoute only for OpenRouter
  ```
- Produces (in `crate::agent`): `Endpoint::cloud(model: &'static CloudModel) -> Result<Self, AgentError>`, `Endpoint::cloud_model(&self) -> Option<&'static CloudModel>`, `CloudScope { model, provider, notice: &'static str, max_calls, max_tokens }`.
- Task-evidence records keep storing the API model string. Lesson drafts resolve it with `by_api_model`. `select_model` refuses `Provider::Anthropic` with `AgentError::InvalidRequest` until Task 3.

- [ ] **Step 1: Write the failing tests**
  - `cloud::tests::table_ids_are_unique_and_lookup_refuses_unknown`:
    - `model("openai-gpt-6-3-astra").unwrap().api_model == "gpt-6.3-astra"`
    - `model("gpt-6.3-astra").is_none()`
    - `model("").is_none()`
  - `cloud::tests::each_provider_sends_only_its_own_key_header`:
    - Build `request()` for an OpenRouter and an OpenAI model with a test key injected through a
      `#[cfg(test)]` seam (no keychain).
    - Assert the URL host is the provider's host, and `authorization` is present and sensitive.
    - Assert there is no `x-api-key` header.
  - `ask::tests::openai_body_has_store_false_effort_and_no_provider_routing`:
    - Through the fake server, `infer_messages(..., Target::Cloud(openai), ..., 512, ...)` sends
      `store == false`, `max_completion_tokens == 8192`, `reasoning_effort == "medium"`,
      `stream_options.include_usage == true`, `model == "gpt-6.3-astra"`, and no `provider` key.
    - The OpenRouter body is unchanged: `provider.data_collection == "deny"`, no
      `reasoning_effort`, `max_completion_tokens == 512`.
  - `agent::model::tests::sends_openai_tools_without_openrouter_routing`:
    - Same checks for `complete()`, with `max_completion_tokens == 32000` and
      `reasoning_effort == "high"`.
  - `ask::tests::not_found_means_no_private_route_only_for_openrouter`:
    - `response_error(404, Some(OpenRouter)) == ProviderNoPrivateRoute`
    - `response_error(404, Some(OpenAi)) == InferenceFailed`
    - `response_error(529, Some(OpenAi)) == ProviderUnavailable`
  - `cloud::tests::consent_names_provider_model_and_notice`:
    - The Ask review text for OpenAI contains "OpenAI (GPT-6.3 Astra)" and the OpenAI notice
      verbatim.
    - The OpenRouter review text is byte-identical to today's.
  - `memory::commands::tests::old_cloud_evidence_still_resolves_to_openrouter`:
    - `by_api_model("qwen/qwen3-coder").unwrap().id == "openrouter-qwen3-coder"`, used by the
      lesson-draft routing.
  - `agent::approval` existing `cloud_text_states_model_provider_and_caps` extended: the dialog
    body contains `scope.notice`.

- [ ] **Step 2: Run to verify they fail**
      Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml cloud:: ask:: agent::model memory::commands`
      Expected: compile errors or failures naming the new items.

- [ ] **Step 3: Implement** the interfaces above and move every `cloud::ID`/`MODEL`/`ENDPOINT`/`authorization()` call site (ask.rs, agent/model.rs, agent/service.rs, memory/commands.rs ×2, memory/draft.rs) onto `model()`/`request()`/`Target`. Dialog titles become `format!("Send this Ask request to {}?", m.provider.name())` and similar (`approve_review` takes `title: String`). Register nothing new in `permissions/`: the command name is unchanged.

- [ ] **Step 4: Run the full Rust suite, fmt and clippy**
      Run: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml && cargo fmt --manifest-path apps/desktop/src-tauri/Cargo.toml --check && cargo clippy --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets -- -D warnings`
      Expected: all pass. Existing OpenRouter tests are unchanged except for signatures.

- [ ] **Step 5: Update the frontend caller of the changed command so the build stays green**
  - `cloudCredential(action)` in `apps/desktop/src/ask/ask-ipc.ts` sends
    `{ provider: "openRouter", action }`.
  - Add `export type CloudProvider = "openRouter" | "anthropic" | "openAi"` to
    `packages/contracts/src/ask.ts`.
  - Run `pnpm typecheck && pnpm --filter desktop test`. Expected: pass.

- [ ] **Step 6: Commit** `git commit -m "Add a cloud provider table with per-provider keys and the OpenAI provider"`

### Task 2: Anthropic text replies (Ask, brief draft, lesson draft)

**Files:**

- Create: `apps/desktop/src-tauri/src/ask/anthropic.rs`
- Modify: `apps/desktop/src-tauri/src/ask/cloud.rs` (add the two Anthropic rows, the
  `x-api-key` / `anthropic-version` headers in `request()`, and the Fable notice),
  `apps/desktop/src-tauri/src/ask.rs` (`infer_messages` dispatches `Provider::Anthropic` to
  `anthropic::body` + `anthropic::read_stream`; new `Error::ProviderRefused`),
  `apps/desktop/src-tauri/src/memory/draft.rs` (map `ProviderRefused` to the closest existing
  `MemoryError`: `Io`).
- Modify: the error-code lists that `assert_error_codes` checks, plus
  `packages/contracts/src/ask.ts` and `apps/desktop/src/ask/ask-errors.ts` (message "The model
  declined this request.").

**Interfaces:**

- Produces (in `crate::ask::anthropic`):
  ```rust
  /// OpenAI-format messages → Anthropic body. System messages join (with "\n\n") into top-level `system`.
  pub(crate) fn body(model: &CloudModel, messages: &[Value], tools: Option<&Value>, max_tokens: u32, agent: bool) -> Result<Value, Error>;
  /// Reads an SSE response; hands each text delta to `on_text`; returns the parsed turn.
  pub(crate) async fn read_stream(response: reqwest::Response, on_text: impl FnMut(String) -> Result<(), Error>) -> Result<Turn, Error>;
  pub(crate) struct Turn { pub content: Vec<Value>, pub stop_reason: String, pub usage: Usage }
  ```
  `content` holds the finished content blocks as received. Task 2 fills only text blocks; Task 3
  adds thinking, tool_use and signatures.
- Usage mapping:
  - prompt = `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`, from
    `message_start`.
  - completion = `output_tokens`, from the last `message_delta`.
- Stop and error handling:
  - `stop_reason == "refusal"` → `Error::ProviderRefused`.
  - A stream that ends without `message_stop` → `InferenceFailed`.
  - An `error` event of type `overloaded_error` → `ProviderUnavailable`; any other error event →
    `InferenceFailed`.
  - `ping` events are ignored.
  - HTTP status goes through `response_error(status, Some(Anthropic))`.

- [ ] **Step 1: Write the failing tests** (fake SSE server, frames written by hand per the curl reference):
  - `anthropic::tests::streams_text_and_usage`:
    - Frames: `message_start` (input 10, cache_read 5), `ping`, `content_block_start` text,
      two `text_delta`, `content_block_stop`, `message_delta` (stop_reason end_turn,
      output_tokens 7), `message_stop`.
    - Emitted text concatenates to the deltas. Usage is prompt 15, completion 7.
  - `anthropic::tests::request_body_and_headers`:
    - The captured request has `x-api-key` and `anthropic-version: 2026-10-21`, and no
      `authorization`.
    - Body: `model == "claude-opus-5-5"`, `stream == true`, `max_tokens == 8192`,
      `output_config.effort == "medium"`, `system` is the joined system messages, and `messages`
      holds only user and assistant roles.
    - Body has none of `thinking`, `temperature`, `top_p`, `top_k`, `tool_choice`, `fallbacks`,
      `cache_control`.
  - `anthropic::tests::refusal_is_provider_refused`: `message_delta` with `stop_reason: "refusal"` → `Err(ProviderRefused)`.
  - `anthropic::tests::overloaded_event_is_unavailable_and_missing_stop_fails`.
  - `cloud::tests::fable_consent_states_thirty_day_retention`: the Fable notice contains "Anthropic retains requests to Claude Fable 5.2 for 30 days."; the Opus notice does not.

- [ ] **Step 2: Run to verify they fail**: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml anthropic cloud::tests::fable`. Expected: FAIL.

- [ ] **Step 3: Implement.** `read_stream` reuses the line and byte caps of `infer_messages`. Factor the SSE line reader out of `infer_messages` into a helper that both use, rather than copying it.

- [ ] **Step 4: Full Rust suite, fmt, clippy, plus `pnpm typecheck && pnpm --filter desktop test`.** Expected: pass.

- [ ] **Step 5: Commit** `git commit -m "Speak the Anthropic Messages API for Ask and drafts with Claude Opus 5.5 and Fable 5.2"`

### Task 3: Anthropic tool calling for the Agent (and Measure)

**Files:**

- Modify: `apps/desktop/src-tauri/src/ask/anthropic.rs`
  - Tools conversion.
  - The `tool_use`, `input_json_delta`, `thinking`, `thinking_delta` and `signature_delta`
    blocks.
  - Message conversion for assistant `tool_calls` and `role: "tool"`.
- Modify: `apps/desktop/src-tauri/src/agent/model.rs`
  - `complete()` dispatches Anthropic.
  - `Completion.native: Option<Value>`.
- Modify: `apps/desktop/src-tauri/src/agent/task.rs`
  - Both assistant pushes (lines ~569 and ~582) store `native` under the key `"anthropic"`, with
    the tool set's fingerprint under `"anthropicTools"`.
- Modify: `apps/desktop/src-tauri/src/agent/service.rs`: `select_model` accepts Anthropic.
- Modify: `AgentError` with `ProviderRefused`; contracts `agent.ts` error codes; frontend agent error message.

**Interfaces:**

- Consumes: `anthropic::body`, `read_stream`, `Turn` (Task 2); `Endpoint::cloud_model()` (Task 1).
- Conversion rules (the algorithm the tests pin):
  1. OpenAI tools `[{type:"function", function:{name, description, parameters}}]` become
     `[{name, description, input_schema: parameters}]`, in the same order.
  2. System messages become the top-level `system`.
  3. An assistant message carrying `"anthropic"` sends that array verbatim as its `content`.
     When its `"anthropicTools"` differs from the current request's tool fingerprint, drop its
     `thinking` and `redacted_thinking` blocks. Phases only move planning → execution, so these
     are always a leading run.
  4. An assistant message without `"anthropic"` becomes text and `tool_use` blocks built from
     `content` and `tool_calls`. `arguments` is parsed as JSON; invalid JSON →
     `InferenceFailed`.
  5. Consecutive `role:"tool"` messages become one user message of
     `{type:"tool_result", tool_use_id, content}` blocks.
  6. A user text that directly follows tool results joins that same user message as a trailing
     text block.
  7. Agent requests add top-level `cache_control: {type:"ephemeral"}` and use
     `max_tokens = agent_output_tokens()` with effort `"high"`.
- Turn to `Completion`:
  - `tool_calls` come from `tool_use` blocks, with `arguments` the accumulated input JSON as a
    string (`"{}"` when empty).
  - `content` is the joined text blocks, or None when there are none.
  - `native = Some(Value::Array(turn.content))`.
  - `stop_reason "max_tokens"` with an unfinished `tool_use` → `InferenceFailed`.

- [ ] **Step 1: Write the failing tests:**
  - `anthropic::tests::tool_turn_parses_thinking_and_two_tool_uses`:
    - Frames: thinking block (empty text plus `signature_delta` "sig"), then two `tool_use`
      blocks whose input arrives in two `input_json_delta` pieces each, then `message_delta`
      with stop_reason `tool_use`.
    - The Completion has two calls with the exact JSON argument strings.
    - `native[0] == {"type":"thinking","thinking":"","signature":"sig"}`.
  - `anthropic::tests::replays_native_content_and_groups_tool_results`:
    - History: system, user, assistant with `anthropic` native (thinking + 2 tool_use), two
      tool messages, then a user instruction.
    - The body has `messages.len() == 3`, `messages[1].content == native` (byte-equal),
      `messages[2].content` is two tool_results and then the text, and `tools[0].input_schema`
      equals the OpenAI `parameters`.
  - `anthropic::tests::tool_change_drops_earlier_thinking_blocks`: the same history with a
    different tool fingerprint → `messages[1].content` has no `thinking` block, and both
    `tool_use` blocks remain.
  - `anthropic::tests::agent_body_caches_and_uses_high_effort`: `cache_control.type == "ephemeral"`, `max_tokens == 32000`, `output_config.effort == "high"`, and no `tool_choice` or `tool_choice.type == "auto"`.
  - `agent::service::tests::select_model_accepts_every_cloud_model`: every `cloud::MODELS` id
    gives `Some(CloudScope)`, and its `provider` and `notice` match the table.

- [ ] **Step 2: Run to verify they fail**: `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml anthropic agent::service`. Expected: FAIL.

- [ ] **Step 3: Implement** per the rules above. The tool fingerprint is the `tools` JSON string as sent.

- [ ] **Step 4: Full Rust suite, fmt, clippy, plus `pnpm typecheck && pnpm --filter desktop test`.** Expected: pass.

- [ ] **Step 5: Commit** `git commit -m "Run Agent tasks on Claude with tool calling and replayed thinking"`

### Task 4: Frontend model lists and per-provider keys

**Files:**

- Modify: `packages/contracts/src/ask.ts`
  - Add `export type CloudModelId = "openrouter-qwen3-coder" | "anthropic-claude-opus-5-5" |
"anthropic-claude-fable-5-2" | "openai-gpt-6-3-astra"`.
  - `AskModel` gains an optional `provider?: CloudProvider`.
- Modify: `packages/contracts/src/agent.ts`: `modelId: CloudModelId | "llama.cpp"`.
- Modify: `apps/desktop/src/ask/ask-ipc.ts`
  - Replace `cloudAskModel` with `export const cloudModels: readonly (AskModel & { id:
CloudModelId; provider: CloudProvider })[]`, in the table order with the labels from Global
    Constraints.
  - `export const providerNames: Record<CloudProvider, string>`.
  - `export function isCloudModel(id: string): id is CloudModelId`.
  - `cloudCredential(provider: CloudProvider, action)`.
- Modify: `apps/desktop/src/ask/CloudCredential.tsx`
  - Takes a `provider` prop and renders that provider's status, Save and Remove.
  - `onStatus(provider, saved)`.
- Modify:
  - `apps/desktop/src/ask/AskPanel.tsx`: an option per cloud model; one `CloudCredential` per
    provider; the cloud gate uses the selected model's provider key.
  - `apps/desktop/src/ask/ask-history.ts`: the saved-model check uses `isCloudModel`.
  - `apps/desktop/src/agent/AgentPanel.tsx` and `apps/desktop/src/agent/use-agent-task.ts`:
    every `=== "openrouter-qwen3-coder"` becomes `isCloudModel(...)`.
  - `apps/desktop/src/memory/MemoryMeasure.tsx`: the same, plus an option per cloud model.
  - The brief-draft model choice in `apps/desktop/src/memory/MemoryPanel.tsx`: find where it
    picks the draft's `modelId`, and let it pass any cloud id.
- Test: `AskPanel.test.tsx`, `AgentPanel.test.tsx`, `MemoryMeasure.test.tsx`, a new `CloudCredential.test.tsx`.

- [ ] **Step 1: Write the failing tests:**
  - AskPanel "lists every cloud model with its provider": options include "Claude Opus 5.5 (cloud)", "Claude Fable 5.2 (cloud)", "GPT-6.3 Astra (cloud)" and "Qwen3-Coder via OpenRouter (cloud)"; choosing Opus sends `modelId: "anthropic-claude-opus-5-5"`.
  - CloudCredential "saves and removes a key for its own provider only": Save calls `invoke("ask_cloud_credential", { provider: "anthropic", action: { kind: "save", key: "k" } })`.
  - AgentPanel: choosing GPT-6.3 Astra starts the task with `modelId: "openai-gpt-6-3-astra"`, and the cloud warning shows for it.
  - ask-history: a saved model id `"gpt-4"` falls back to the default model.
  - MemoryMeasure: a saved `"bogus"` model id falls back.

- [ ] **Step 2: Run to verify they fail**: `pnpm --filter desktop exec vitest run src/ask src/agent src/memory`. Expected: FAIL.

- [ ] **Step 3: Implement.** Reuse the existing `quiet-button` and option markup. Don't add a settings page: keys stay in the Ask panel's existing credential area, one row per provider.

- [ ] **Step 4: Run** `pnpm typecheck && pnpm lint && pnpm --filter desktop test && pnpm exec prettier --check .` Expected: pass.

- [ ] **Step 5: Commit** `git commit -m "Offer Claude Opus 5.5, Fable 5.2 and GPT-6.3 Astra in Ask, Agent and Memory with per-provider keys"`

### Task 5: Documentation and native check list

**Files:**

- Modify: `docs/architecture.md`: a "Cloud providers (COMP-001)" section covering the table,
  endpoints, headers, keychain accounts, consent notices, the Anthropic adapter and the
  thinking-replay rule.
- Modify: `AGENTS.md`: the AI line now reads "local llama-server on `127.0.0.1:8080`, and cloud
  models from a fixed list: Qwen3-Coder via OpenRouter, Claude Opus 5.5 and Fable 5.2 via
  Anthropic, GPT-6.3 Astra via OpenAI".
- Modify: `docs/Turing_PDR_v1.0.md` §16 COMP-001: append "Implemented 2026-12 (native check
  pending)."
- Create: `docs/testing/comp-001-acceptance.md`: numbered native scenarios, not run, for the
  developer with real keys:
  - Save and remove each key.
  - Ask on each model.
  - An Agent task on Opus 5.5 with two tool calls across planning → execution.
  - Fable consent shows the 30-day line.
  - A wrong key shows "unauthorized".
  - The brief draft on GPT-6.3 Astra.
  - Measure on one cloud model.

- [ ] **Step 1: Write the docs.** Check every name against the code from Tasks 1–4.
- [ ] **Step 2: Run** `pnpm exec prettier --check docs AGENTS.md`. Expected: pass.
- [ ] **Step 3: Commit** `git commit -m "Document the COMP-001 cloud providers and their native acceptance checks"`
