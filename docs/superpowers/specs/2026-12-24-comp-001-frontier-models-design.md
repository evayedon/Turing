# COMP-001 Frontier models: design

Status: approved by the developer on 2026-12-24 ("fixed list, go with your picks"). The
picks marked _builder's call_ below were made by Claude on the developer's behalf.

## Intent

Turing is measured against OpenAI Codex (GPT-6.3 Astra), Cursor and Claude Code (Claude Opus
5.5, Fable 5.2) (PDR §16). Today the only cloud model is Qwen3-Coder through OpenRouter. COMP-001
adds Anthropic and OpenAI as first-class providers with the developer's own keys. Every cloud
feature can then use the models that people compare against.

## Goals

- A fixed list of cloud models. Rust owns the list, and Rust refuses an ID that isn't on it:

  | Turing model id              | Provider   | API model id       | Label                                  |
  | ---------------------------- | ---------- | ------------------ | -------------------------------------- |
  | `openrouter-qwen3-coder`     | OpenRouter | `qwen/qwen3-coder` | Qwen3-Coder via OpenRouter (unchanged) |
  | `anthropic-claude-opus-5-5`  | Anthropic  | `claude-opus-5-5`  | Claude Opus 5.5                        |
  | `anthropic-claude-fable-5-2` | Anthropic  | `claude-fable-5-2` | Claude Fable 5.2                       |
  | `openai-gpt-6-3-astra`       | OpenAI     | `gpt-6.3-astra`    | GPT-6.3 Astra                          |

- Every place that uses a cloud model accepts every model on the list: Ask, Agent, the brief
  draft, lesson drafts and Measure replays.
- Each provider has its own key in the OS credential store, under service `dev.turingcore.ide`
  with accounts `ask-openrouter` (existing), `ask-anthropic` and `ask-openai`. Keys are saved,
  checked and removed for each provider in the existing cloud key UI.
- Each consent dialog names the provider and the exact model, and states that provider's data
  handling accurately (see Consent).

## Non-goals

- No model IDs typed by the developer, and no custom base URLs.
- No image input (COMP-010), no fast mode or priority tiers, and no cost-in-dollars display
  (COMP-105).
- No Anthropic or OpenAI SDK crate. The Rust SDK is beta, and Turing's hardened HTTP client has
  to stay in control: HTTPS only, no proxy, no redirects, no retries, and bounded response size.
  _Builder's call._
- No server-side refusal fallbacks to another model. A fallback would send the request to a model
  the consent dialog didn't name. _Builder's call._
- No change to the local or OpenRouter paths beyond the rename to a provider table.

## Anti-goals

- A key sent to any host other than its own provider's endpoint.
- A consent dialog that names the wrong provider or model, or promises a privacy property the
  provider doesn't give.
- An Agent loop that breaks on Anthropic because thinking blocks were dropped or rewritten between
  turns.

## Constraints

- AGENTS.md security rules. Keys are never logged and never put in errors or diagnostics. Each
  cloud request still needs the developer's per-request consent, as today.
- Endpoints are constants:
  - Anthropic: `https://api.anthropic.com/v1/messages`, with headers `x-api-key` (marked
    sensitive) and `anthropic-version`.
  - OpenAI: `https://api.openai.com/v1/chat/completions`, with `Authorization: Bearer` (marked
    sensitive).
- The existing caps stay: 1 MiB per response and 64 KiB per SSE line.
- Error codes stay stable. Add new codes only where the existing ones would mislead.

## Approaches

1. **Provider table plus two wire formats (picked).** One `cloud` provider table in Rust holds
   each model's provider, API model id, endpoint, key account and output limits. The OpenAI wire
   format already exists and serves OpenRouter and OpenAI; the only difference is the
   OpenRouter-only `provider` routing field. One new Anthropic Messages adapter handles text
   streaming for Ask and drafts, and tool calling for the Agent.
2. **Anthropic through an OpenAI-compatible shim.** Less code, but Anthropic's guidance rules this
   out for real use: it drops thinking replay and features. Rejected.
3. **Official SDK crates.** Rejected for the dependency and transport-control reasons in
   Non-goals.

## Design

- **Provider table** (`ask/cloud.rs` or a sibling module):
  - `struct CloudModel { id, provider, api_model, label }` and `enum Provider { OpenRouter,
Anthropic, OpenAi }`.
  - Each provider has an endpoint, a key account and a display name.
  - `cloud::model(id) -> Option<&'static CloudModel>` replaces the `cloud::ID` / `MODEL` /
    `ENDPOINT` constants at every call site: ask.rs, agent/model.rs, agent/service.rs,
    agent/approval.rs, memory/commands.rs and memory/draft.rs.
- **Credentials:**
  - `ask_cloud_credential` gains a `provider` argument.
  - The same validation rules apply to every provider.
  - `authorization(provider)` returns the provider's header name and value, marked sensitive.
- **OpenAI wire format:**
  - The existing `infer_messages` and `agent::model::complete`, parameterized by provider.
  - OpenRouter keeps `provider: {data_collection: "deny"}`.
  - Every cloud provider gets `store: false`, `max_completion_tokens` and
    `stream_options.include_usage`.
- **Anthropic wire format** (new module):
  - The request sends `model`, `max_tokens`, a top-level `system` (Turing's system messages
    joined), `messages`, `stream: true`, `output_config.effort`, and top-level automatic
    `cache_control: {type: "ephemeral"}` on Agent requests.
  - The request sends no `thinking` field (both models always think) and no
    `temperature`/`top_p`/`top_k`.
  - Text streaming reads `content_block_delta` events whose delta is `text_delta`, and usage from
    `message_start` and `message_delta`.
  - Agent tool calling:
    - Tools are sent as Anthropic `tools` (`name`, `description`, `input_schema`).
    - `tool_use` blocks map to `ToolCall`, and `tool_result` blocks map back.
    - Every `tool_result` for one assistant turn goes in a single user message.
    - The assistant's content blocks, thinking blocks included, are kept and replayed exactly as
      received. History is append-only.
    - `tool_choice` stays `auto`; forced tool choice is a 400 on these models.
  - The Agent request streams and accumulates the response, including `input_json_delta`.
    Long thinking turns can then outlast a single non-streamed request.
  - `stop_reason: "refusal"` becomes a new error, `ProviderRefused`, with the message "The model
    declined this request." `max_tokens` with an unfinished tool call becomes `InferenceFailed`.
  - HTTP 401/403 map to Unauthorized, 429 to RateLimited, and 500–599 or 529 to Unavailable.
    Anything else is InferenceFailed.
- **Output limits and effort** (_builder's call_):
  - Thinking and reasoning count toward the output cap, so frontier models get room. Ask and the
    drafts use 8192 output tokens at effort `medium`. The Agent uses 32000 at effort `high`.
  - OpenAI sends the same effort as `reasoning_effort`.
  - The HTTP timeout for frontier models is 10 minutes. Cancellation keeps working through the
    existing `interruptible`.
  - OpenRouter keeps today's limits.
- **Consent wording:** each dialog names `{provider} ({label})`. OpenRouter keeps its current
  sentence about excluding providers that store or train on data. The new providers say:
  - Anthropic: "Anthropic receives this request under its API data policy." For Fable 5.2, add
    "Anthropic retains requests to Claude Fable 5.2 for 30 days."
  - OpenAI: "OpenAI receives this request under its API data policy. Turing asks it not to store
    the response (store: false)."
- **Frontend:**
  - The model pickers in Ask, Agent and Memory (brief draft and Measure) list the table's models.
  - Each provider shows whether its key is saved, with Save and Remove actions.
  - A model whose key is missing stays selectable, and the request fails with the existing "key
    required" error, as today. The typed contracts list the new model ids.

## Testing

- Rust unit tests with the existing fake SSE server:
  - The Anthropic text stream: deltas, usage, refusal and errors.
  - The Anthropic tool-call turn: tool_use, then tool_result, then a replay that carries the
    thinking block unchanged.
  - The OpenAI request body: no `provider` field, `store: false`.
  - Each provider sends only its own auth header.
  - An unknown model id is refused.
  - Consent text per provider, including the Fable 30-day line.
- Frontend tests for the model lists and the per-provider key UI.
- Live calls are not run in CI. A native check with real keys is left for the developer.

## Left to the builder

- Module layout, the exact `anthropic-version` value, and whether Ask streams over the shared SSE
  reader. Check the version value against the Anthropic API docs.
- How the Agent stores provider-native assistant content next to its OpenAI-format history.
