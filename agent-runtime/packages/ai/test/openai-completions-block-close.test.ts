import { describe, expect, test } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { AssistantMessageEvent, FetchImpl, Model } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

function makeModel(id: string, reasoning = false): Model<"openai-completions"> {
	return buildModel({
		id,
		name: "M",
		api: "openai-completions",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example/v1",
		reasoning,
		input: ["text", "image"],
		cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 1 },
		contextWindow: 128_000,
		maxTokens: 16_384,
	});
}

function makeSseFetch(payload: string): FetchImpl {
	const bytes = new TextEncoder().encode(payload);
	return Object.assign(
		async () =>
			new Response(
				new ReadableStream<Uint8Array>({
					start(controller) {
						controller.enqueue(bytes);
						controller.close();
					},
				}),
				{
					status: 200,
					headers: { "content-type": "text/event-stream", "x-request-id": "q1" },
				},
			),
		{ preconnect: fetch.preconnect },
	);
}

async function collectLifecycle(model: Model<"openai-completions">, sse: string) {
	const stream = streamOpenAICompletions(
		model,
		{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
		{ apiKey: "k", maxHttpAttempts: 1, fetch: makeSseFetch(sse) },
	);
	const events: AssistantMessageEvent[] = [];
	const open = new Map<number, string>();
	const closedOrder: string[] = [];
	const duplicates: string[] = [];
	const unclosedAtEnd: string[] = [];

	for await (const event of stream) {
		events.push(event);
		if (event.type === "text_start" || event.type === "thinking_start" || event.type === "toolcall_start") {
			open.set(event.contentIndex, event.type);
		} else if (event.type === "text_end" || event.type === "thinking_end" || event.type === "toolcall_end") {
			const tag = `${event.type}:${event.contentIndex}`;
			closedOrder.push(tag);
			if (open.has(event.contentIndex)) {
				open.delete(event.contentIndex);
			} else {
				duplicates.push(tag);
			}
		} else if (event.type === "done" || event.type === "error") {
			closedOrder.push(event.type);
			for (const [idx, startType] of open) unclosedAtEnd.push(`${startType}:${idx}`);
		}
	}

	const final = await stream.result();
	return { events, closedOrder, duplicates, unclosedAtEnd, final };
}

describe("openai-completions block-close lifecycle", () => {
	test("tool calls then text then unknown finish_reason closes each block once in first-close order", async () => {
		const sse =
			'data: {"created":76800,"model":"m2","choices":[{"index":1,"delta":{"tool_calls":[{"index":0,"id":"","function":{"arguments":{"q":"\\u2028<"}}},{"index":2,"id":"t1","type":"function","function":{"name":"s"}}]}}]}\r\n\r\n' +
			'data: {"object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":""},"finish_reason":null}]}\r\n\r\n' +
			'data: {"choices":[{"index":1,"delta":{"content":"{\\"a\\":\\\\`"}}]}\r\n\r\n' +
			'data: {"object":"chat.completion.chunk","model":"m1","choices":[{"index":0,"delta":{},"finish_reason":"weird"}]}\r\n\r\n' +
			": keep\r\n\r\n" +
			'data: {"object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":30,"completion_tokens":12,"total_tokens":42}}\r\n\r\n' +
			"data: [DONE]\r\n\r\n";

		const result = await collectLifecycle(makeModel("gpt-5.2", false), sse);
		expect(result.final.stopReason).toBe("error");
		expect(result.unclosedAtEnd).toEqual([]);
		expect(result.duplicates).toEqual([]);
		expect(result.closedOrder).toEqual(["text_end:2", "toolcall_end:0", "toolcall_end:1", "error"]);
	});

	test("tool calls then text or thinking then content_filter closes each block once before error", async () => {
		const textCase =
			'data: {"id":"","object":"chat.completion.chunk","created":93580,"model":"m2","choices":[{"index":1,"delta":{"role":null,"tool_calls":[{"index":1,"id":"t1","function":{"name":"bash","arguments":"{\\"q\\":\\"한\\\\n\\"}"}}]},"logprobs":null}]}\n\n' +
			'data: {  "id": "",  "object": "chat.completion.chunk",  "created": 19739,  "provider": "pv",  "choices": [   {    "index": 0,    "delta": {     "content": "\\r한글 \\\\a"    },    "finish_reason": "content_filter"   }  ] }\n\n' +
			'data: {"id":"","object":"chat.completion.chunk","system_fingerprint":null,"choices":[],"usage":{"prompt_tokens":30,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":7},"completion_tokens_details":{"reasoning_tokens":3}}}\n\n';
		const thinkingCase =
			'data: {"id":"c1","object":"chat.completion.chunk","created":64984,"provider":null,"choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"type":"function","function":{"name":"s","arguments":"ld\\"}"}}]},"logprobs":null}],"usage":{"prompt_tokens":30,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":7},"completion_tokens_details":{"reasoning_tokens":3}}}\n\n' +
			'data: {"id":"c1","object":"chat.completion.chunk","created":94837,"choices":[{"index":0,"delta":{"reasoning_details":[{"type":"reasoning.encrypted","data":"ZZ","id":"t1"}]}}]}\n\n' +
			'data: {"id":"c1","object":"chat.completion.chunk","created":57867,"model":"m1","choices":[{"index":0,"delta":{"content":""},"finish_reason":"content_filter"}]}\n\n';

		const textResult = await collectLifecycle(makeModel("claude-sonnet-4-5", false), textCase);
		expect(textResult.final.stopReason).toBe("error");
		expect(textResult.unclosedAtEnd).toEqual([]);
		expect(textResult.duplicates).toEqual([]);
		expect(textResult.closedOrder).toEqual(["text_end:1", "toolcall_end:0", "error"]);

		const thinkingResult = await collectLifecycle(makeModel("claude-sonnet-4-5", false), thinkingCase);
		expect(thinkingResult.final.stopReason).toBe("error");
		expect(thinkingResult.unclosedAtEnd).toEqual([]);
		expect(thinkingResult.duplicates).toEqual([]);
		expect(thinkingResult.closedOrder).toEqual(["thinking_end:1", "toolcall_end:0", "error"]);
	});
});
