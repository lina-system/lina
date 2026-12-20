import { expect, it } from "bun:test";
import { type AssistantMessage, type Context, createAssistantMessageEventStream } from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";
import { assistantMessage, stubTool, useSessionHarness } from "./helpers/agent-session-9";

// A stream that died after the reply's text rendered used to end the session on the stall
// error: replay would duplicate the shown text and there was no tool call to resume from.
// The session must keep the partial turn and continue after it.
const h = useSessionHarness();

it("continues after committed text instead of stopping on a text-only stream stall", async () => {
	const { session, mock } = h.create({
		mock: {
			responses: [
				{
					content: ["Here is the first half of the answ"],
					stopReason: "error",
					errorMessage: "Anthropic stream stalled while waiting for the next event",
				},
				{ content: ["er, and the second half."], stopReason: "stop" },
			],
		},
		settings: { "compaction.enabled": false, "retry.enabled": true },
	});
	session.subscribe(() => {});

	await session.prompt("explain it");
	await session.waitForIdle();

	expect(mock.calls.length).toBe(2);
	const resumed = mock.calls[1]!.context.messages;
	const partial = resumed.findLast(message => message.role === "assistant") as AssistantMessage;
	expect(partial.content).toContainEqual({ type: "text", text: "Here is the first half of the answ" });
	expect(JSON.stringify(resumed.at(-1))).toContain("Continue exactly where it stopped");
	expect(session.agent.state.messages.at(-1)).toMatchObject({
		stopReason: "stop",
		content: expect.arrayContaining([{ type: "text", text: "er, and the second half." }]),
	});
});

it("preserves streamed text and drops unfinished tool calls on an empty watchdog timeout error", async () => {
	const partialText = "I found the file.";
	const contexts: Context[] = [];
	let toolExecutions = 0;
	const { session } = h.create({
		tools: [
			stubTool("write", async () => {
				toolExecutions++;
				return { content: [{ type: "text", text: "wrote" }] };
			}),
		],
		streamFn: (model, context) => {
			contexts.push(structuredClone(context));
			const stream = createAssistantMessageEventStream();
			if (contexts.length === 1) {
				const partial = assistantMessage(
					model,
					[
						{ type: "text", text: partialText },
						{ type: "toolCall", id: "pending", name: "write", arguments: { path: "src/" } },
					],
					{ stopReason: "stop" },
				);
				const emptyTimeoutError = assistantMessage(model, [], {
					stopReason: "error",
					errorId: AIError.create(AIError.Flag.Transient, AIError.Flag.Timeout),
					errorMessage: "Stream stalled while waiting for the next event",
				});
				queueMicrotask(() => {
					stream.push({ type: "start", partial });
					stream.push({ type: "text_start", contentIndex: 0, partial });
					stream.push({ type: "text_delta", contentIndex: 0, delta: partialText, partial });
					stream.push({ type: "text_end", contentIndex: 0, content: partialText, partial });
					stream.push({ type: "toolcall_start", contentIndex: 1, partial });
					stream.push({ type: "toolcall_delta", contentIndex: 1, delta: '{"path":"src/', partial });
					stream.push({ type: "error", reason: "error", error: emptyTimeoutError });
				});
			} else {
				const done = assistantMessage(model, [{ type: "text", text: "Here is the rest." }], {
					stopReason: "stop",
				});
				queueMicrotask(() => {
					stream.push({ type: "start", partial: done });
					stream.push({ type: "text_delta", contentIndex: 0, delta: "Here is the rest.", partial: done });
					stream.push({ type: "done", reason: "stop", message: done });
				});
			}
			return stream;
		},
		settings: { "compaction.enabled": false, "retry.enabled": true, "retry.baseDelayMs": 1 },
	});
	session.subscribe(() => {});

	await session.prompt("Explain what you found");
	await session.waitForIdle();

	expect(toolExecutions).toBe(0);
	expect(contexts).toHaveLength(2);
	const resumed = contexts[1]!.messages;
	const partial = resumed.findLast(message => message.role === "assistant") as AssistantMessage;
	expect(partial.content).toEqual([{ type: "text", text: partialText }]);
	expect(resumed.some(message => message.role === "toolResult")).toBe(false);
	expect(session.agent.state.messages.at(-1)).toMatchObject({
		stopReason: "stop",
		content: expect.arrayContaining([{ type: "text", text: "Here is the rest." }]),
	});
});
