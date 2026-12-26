# ai

The streaming model client: it turns a context into a provider request and the reply into one event stream. The [README](README.md) shows the public API, but its sign-in sections describe the fork: LINA reaches models only through its gateway. Shared rules are in [agent-runtime/AGENTS.md](../../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `src/providers/` | Request adapters and their wire formats |
| `src/utils/` | Event stream, retries, timeouts, fetch, tool schemas (`src/utils/schema/`) |
| `src/error/` | Error classes, classification, final messages |
| `src/auth/`, `src/registry/` | Credential store and choice of key; provider definitions built from the catalog |
| `src/dialect/` | Tool calls and thinking written as text: shared parsers in `delimited.ts` and `xml-dialects.ts`, one `.md` template per model family |
| `src/judgment/` | Judge questions and their JSON format |
| `src/usage/` | Usage and limit reports of the providers LINA still reads |
| `src/prompts/` | Texts sent when thinking has to continue |

## Where to look

| Task | Path |
| --- | --- |
| Choice of adapter, option mapping, retry with another key | `src/stream.ts` |
| Loading an adapter, idle and first-event timeouts | `src/providers/register-builtins.ts` |
| Chat completions, Responses, Anthropic Messages | `src/providers/openai-completions.ts`, `src/providers/openai-responses.ts`, `src/providers/anthropic.ts` |
| History sent to another model | `src/providers/transform-messages.ts` |
| Replace a provider's adapter from outside | `src/provider-hooks.ts`, `src/api-registry.ts` |
| Whether an error is retried or counts as a limit | `src/error/flags.ts`, `src/error/rate-limit.ts` |
| Which calls of one message wait for each other | `src/tool-effects.ts` |
| A scripted model for tests | `src/providers/mock.ts` |

## Conventions

- **Three adapters are built in:** OpenAI completions, OpenAI Responses and Anthropic Messages. The other names in `src/api-registry.ts` are reserved, and `src/stream.ts` refuses them with `Unhandled API` unless a hook serves them. The exception is `openrouter`, which `src/stream.ts` routes itself.
- **Barrel.** `src/index.ts` exports types and shared helpers. Import the runtime functions of an adapter from `@lina-agent-runtime/ai/providers/<name>`.
- **Errors.** An adapter's catch block calls `finalize` from `src/error/finalize.ts` and applies the result with the helpers in `src/providers/assistant-stream.ts`. This sets the stop reason, status and message together.
- **HTTP.** `src/stream.ts` wraps the request's fetch once with `src/utils/transport-fetch.ts`, which adds the user agent, extra certificates, proxy and request debugging. Use the fetch from the options.
- **Tool schemas.** Read [CONSTRAINTS.md](src/utils/schema/CONSTRAINTS.md) before you change `src/utils/schema/`. A schema that cannot be made strict is sent unchanged and not marked strict.
- **Judge questions.** The kind of a question follows from the shape of its `criteria` (`src/judgment/question-file.ts`).
- **Tests** never call a real provider. Use the mock provider or `test/helpers/fetch-mock.ts`. The `test/*.live.ts` files are not named `.test.ts`, so `bun test` skips them.

## Anti-patterns

- **A new file in `src/registry/oauth/`, or a login or refresh in `src/registry/engine/` or `src/registry/hooks/`.** `agent-runtime/lina/checks/provider-login.ts` allows only the listed files, which MCP sign-in and the request path still use.
- **`login` or `refreshToken` on a provider definition.** `agent-runtime/lina/test/no-provider-login.test.ts` checks the built registry.
- **Calling the global `fetch` from an adapter.** It skips the proxy, the certificates and the abort check in `src/utils/transport-fetch.ts`.
- **Deciding by model name.** Read the resolved `compat` and `thinking` fields of the model ([catalog guide](../catalog/AGENTS.md)).
- **A static import of an adapter in `src/stream.ts`.** `src/providers/register-builtins.ts` loads `anthropic` and `openai-responses` on first use; only `openai-completions` is loaded at once.

## Commands

From this folder:

```sh
bun run check                       # lint, format and types of this package
bun test test/error-id.test.ts      # one file; `bun run test` runs all
```
