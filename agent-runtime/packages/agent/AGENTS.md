# agent

The agent loop, published in the workspace as `@lina-agent-runtime/agent-core`: it calls the model, runs the tools, and shortens long histories. The [README](README.md) explains messages, events and the public API. Shared rules are in [agent-runtime/AGENTS.md](../../AGENTS.md).

## Where to look

| Task | Path |
| --- | --- |
| Turn order, tool batches, steering, aborts | `src/agent-loop.ts` |
| State, queues and subscriptions around the loop | `src/agent.ts` |
| Tool, event and loop option types | `src/types.ts` |
| Checking a call's arguments | `src/tool-arguments.ts` |
| Running a tool while its call still streams | `src/speculative-execution.ts` |
| Input added to a reply that is still streaming | `src/live-steering.ts` |
| Pausing every loop of the process | `src/pause.ts` |
| Keeping the prompt prefix stable | `src/append-only-context.ts` |
| Counting tokens | `src/tokenizer.ts`, `src/compaction/transcript-tokens.ts` |
| Output cap that fits the window | `src/output-budget.ts` |
| When and where to compact, and the summary | `src/compaction/compaction.ts` |
| Compaction done by the provider | `src/compaction/openai.ts`, `src/compaction/anthropic.ts` |
| Dropping old tool output without a model | `src/compaction/pruning.ts`, `src/compaction/shake.ts` |
| Traces and run totals | `src/telemetry.ts`, `src/run-collector.ts` |

## Conventions

- **Messages.** The loop works on `AgentMessage` and converts to provider messages only for the model call. App-specific kinds are added by declaration merging on `CustomAgentMessages`.
- **Direction.** This package uses `ai`, `catalog`, `natives`, `utils` and `wire`. It never imports `coding-agent`: hosts pass behaviour in through `AgentLoopConfig` and `AgentTool`.
- **Storage.** Compaction works on the entries it is given and returns a result. Reading and saving session files is the session's job, in `agent-runtime/packages/coding-agent/src/session/`.
- **Tool defaults.** A tool without `approval` counts as `exec`. A call without `effect` uses its approval tier to decide which earlier calls it waits for.
- **Side data on a message or result** uses a symbol key (`src/tool-context.ts`), so it is never written to the session.
- **Cancelled compaction** is a `CompactionCancelledError`. Test it with `instanceof`, not by its message.
- **Prompts** are in `src/prompts/` and `src/compaction/prompts/`.
- **Tests** use the scripted model from `@lina-agent-runtime/ai/providers/mock`.

## Anti-patterns

- **Changing a message in place without `invalidateMessageCache`.** Token counts and converted messages are cached by object, so the next request would use the old content. `test/message-cache.test.ts` checks pruning and shaking.
- **Caching a count of an unfinished reply.** Its usage is provisional while it streams. Ask `isEstimateCacheable` first.
- **Changing bytes early in the request** (system prompt, tool list, old messages) without need. The provider's prompt cache is lost from that point on. `test/append-only-context.test.ts` covers the stable prefix.
- **Marking a tool `interruptible` when it does work.** The loop may abort such a call to deliver a message. It is only for calls that wait and stop cleanly on their signal.
- **Pricing an image in a second place.** The local count and the remote fit check must agree (`src/image-tokens.ts`). When they differed, sessions were refused before they were compacted.

## Commands

From this folder:

```sh
bun run check                          # lint, format and types of this package
bun test test/message-cache.test.ts    # one file; `bun run test` runs all
```
