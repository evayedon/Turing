# COMP-001 native acceptance (frontier models)

Run this checklist on a native build with real Anthropic, OpenAI and OpenRouter
keys. Record the commit, OS version, and pass, fail, or blocked for each
scenario. Live provider calls are not run in CI, so none of these has been run.
Use a disposable Git repository. Keep keys out of recordings.

## Scenarios

1. Save a key for each provider (OpenRouter, Anthropic, OpenAI) in the Turing AI
   panel, restart, and confirm each shows as saved. Remove each key and confirm
   it shows as missing. Expected: each provider's key is independent.
2. Ask one question on each of Qwen3-Coder, Claude Opus 5.5, Claude Fable 5.2
   and GPT-6.3 Astra. Expected: the consent dialog names the provider and model,
   and each answer streams and is labelled with its model.
3. Run an Agent task on Claude Opus 5.5 that needs two tool calls (for example
   read a file, then edit it), moving from planning to execution. Expected: both
   tool calls run and the task completes with no API error about thinking blocks.
4. Open the consent dialog for Claude Fable 5.2. Expected: it includes
   "Anthropic retains requests to Claude Fable 5.2 for 30 days." The Opus 5.5
   dialog does not.
5. Save a wrong key for one provider and ask. Expected: Ask reports the provider
   as unauthorized (`PROVIDER_UNAUTHORIZED`), and the key is not shown in the
   error.
6. Generate the project brief draft on GPT-6.3 Astra. Expected: the dialog names
   OpenAI and says Turing asks it not to store the response, and a draft is
   proposed for review.
7. Run Measure on one cloud model. Expected: the replay completes using that
   model, and an unlisted recorded model is refused.

## macOS

| Scenario | Commit | OS version | Result (pass/fail/blocked) | Notes |
| -------- | ------ | ---------- | -------------------------- | ----- |
| 1        |        |            |                            |       |
| 2        |        |            |                            |       |
| 3        |        |            |                            |       |
| 4        |        |            |                            |       |
| 5        |        |            |                            |       |
| 6        |        |            |                            |       |
| 7        |        |            |                            |       |

## Windows

| Scenario | Commit | OS version | Result (pass/fail/blocked) | Notes |
| -------- | ------ | ---------- | -------------------------- | ----- |
| 1        |        |            |                            |       |
| 2        |        |            |                            |       |
| 3        |        |            |                            |       |
| 4        |        |            |                            |       |
| 5        |        |            |                            |       |
| 6        |        |            |                            |       |
| 7        |        |            |                            |       |

## Linux

| Scenario | Commit | OS version | Result (pass/fail/blocked) | Notes |
| -------- | ------ | ---------- | -------------------------- | ----- |
| 1        |        |            |                            |       |
| 2        |        |            |                            |       |
| 3        |        |            |                            |       |
| 4        |        |            |                            |       |
| 5        |        |            |                            |       |
| 6        |        |            |                            |       |
| 7        |        |            |                            |       |
