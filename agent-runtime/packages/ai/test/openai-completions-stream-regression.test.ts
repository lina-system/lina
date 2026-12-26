import { describe, expect, test } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

function makeModel(id = "deepseek-v3.2") {
	return buildModel({
		id,
		name: id,
		api: "openai-completions",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example/v1",
		reasoning: false,
		input: ["text", "image"],
		cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 1 },
		contextWindow: 128_000,
		maxTokens: 16_384,
	});
}

function makeSseFetch(payload: string, chunkSizes: number[]): FetchImpl {
	const bytes = new TextEncoder().encode(payload);
	return Object.assign(
		async () => {
			let offset = 0;
			let idx = 0;
			const body = new ReadableStream<Uint8Array>({
				pull(controller) {
					if (offset >= bytes.length) {
						controller.close();
						return;
					}
					const size = chunkSizes[idx++ % chunkSizes.length]!;
					controller.enqueue(bytes.subarray(offset, Math.min(bytes.length, offset + size)));
					offset += size;
				},
			});
			return new Response(body, {
				status: 200,
				headers: { "content-type": "text/event-stream", "x-request-id": "req-1" },
			});
		},
		{ preconnect: fetch.preconnect },
	);
}

describe("openai-completions stream regressions", () => {
	test("finalized streamSimple toolCall blocks never retain partialArgs or streamIndex", async () => {
		const model = makeModel("deepseek-v3.2");
		const sseCases = [
			'data: {"object":"chat.completion.chunk","created":12928,"model":"m1","choices":[{"index":1,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"arguments":{"q":"/"}}}]},"logprobs":null}]}\n\n',
			'data: {"id":"c1","object":"chat.completion.chunk","model":"m2","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"name":"s"}}]}}]}\n\ndata: {"id":"c1","model":"m1","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"tool_calls"}]}\n\ndata: [DONE]\n\n',
			'data: {"id":"","choices":[{"index":0,"delta":{"tool_calls":[{"index":2,"id":"t2","function":{"name":"bash","arguments":"{\\"q\\":"}}]}}]}\n\ndata: [DONE]\n\n',
		];

		for (const sse of sseCases) {
			const toolEndBlocks: Array<Record<string, unknown>> = [];
			const stream = streamSimple(
				model,
				{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
				{ apiKey: "k", maxHttpAttempts: 1, fetch: makeSseFetch(sse, [sse.length]) },
			);
			for await (const event of stream) {
				if (event.type === "toolcall_end") {
					toolEndBlocks.push(event.toolCall as unknown as Record<string, unknown>);
				}
			}
			const final = await stream.result();
			const finalToolCalls = final.content.filter(b => b.type === "toolCall") as unknown as Array<
				Record<string, unknown>
			>;
			expect(finalToolCalls.length).toBeGreaterThan(0);
			for (const block of [...toolEndBlocks, ...finalToolCalls]) {
				expect("partialArgs" in block).toBe(false);
				expect("streamIndex" in block).toBe(false);
			}
		}
	});

	test("aborting streamSimple on start yields empty content and generic abort sentinel without errorId", async () => {
		const model = makeModel("gpt-5.2");
		const sse =
			'data: {"id":"c1","object":"chat.completion.chunk","model":"m1","choices":null}\n\n' +
			'data: {"id":"c1","created":19102,"choices":[{"index":0,"delta":{"content":"</think>1"},"finish_reason":null}]}\n\n' +
			'data: {"id":"c1","object":"chat.completion.chunk","model":"m1","choices":[{"index":0,"delta":{},"finish_reason":"weird"}]}\n\n' +
			"data: [DONE]\n\n";

		for (const cuts of [[1], [64], [17, 300]]) {
			const ac = new AbortController();
			const stream = streamSimple(
				model,
				{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
				{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: makeSseFetch(sse, cuts) },
			);
			let seen = 0;
			for await (const _ of stream) {
				if (seen++ === 0) ac.abort();
			}
			const final = await stream.result();
			expect(final.stopReason).toBe("aborted");
			expect(final.content).toEqual([]);
			expect(final.errorMessage).toBe("Request was aborted");
			expect(final.errorId).toBeUndefined();
		}
	});

	test("direct streamOpenAICompletions emits text_end at most once when aborted on a single buffered chunk", async () => {
		const model = makeModel("gpt-5.2");
		const sse =
			'data: {"id":"c1","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}\n\n' +
			'data: {"id":"c1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n' +
			"data: [DONE]\n\n";
		const ac = new AbortController();
		const stream = streamOpenAICompletions(
			model,
			{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
			{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: makeSseFetch(sse, [sse.length]) },
		);
		let textEnds = 0;
		let seen = 0;
		for await (const event of stream) {
			if (event.type === "text_end") textEnds++;
			if (seen++ === 0) ac.abort();
		}
		await stream.result();
		expect(textEnds).toBeLessThanOrEqual(1);
	});

	test("fast-path tool_calls drains pending messageThoughtSignature set on an earlier chunk", async () => {
		const model = makeModel("gpt-5.2");
		const sseCases = [
			'data: {"id":"c1","choices":[{"index":0,"delta":{"thinking_signature":"sig_abc"}}]}\n\n' +
				'data: {"id":"c1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"s","arguments":"{\\"q\\":\\"x\\"}"}}]},"finish_reason":null}]}\n\n' +
				"data: [DONE]\n\n",
			'data: {"id":"c1","choices":[{"index":0,"delta":{"thought_signature":"sig_xyz"}}]}\n\n' +
				'data: {"id":"c1","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"s","arguments":"{}"}}]},"finish_reason":null}]}\n\n' +
				'data: {"id":"c1","choices":[]}\n\n' +
				"data: [DONE]\n\n",
		];
		const expected = [
			JSON.stringify({ message: { thinking_signature: "sig_abc" } }),
			JSON.stringify({ message: { thought_signature: "sig_xyz" } }),
		];

		for (let i = 0; i < sseCases.length; i++) {
			const stream = streamOpenAICompletions(
				model,
				{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
				{ apiKey: "k", maxHttpAttempts: 1, fetch: makeSseFetch(sseCases[i]!, [sseCases[i]!.length]) },
			);
			const final = await stream.result();
			const toolCall = final.content.find(b => b.type === "toolCall");
			expect(toolCall?.type).toBe("toolCall");
			if (toolCall?.type === "toolCall") {
				expect(toolCall.thoughtSignature).toBe(expected[i]);
			}
		}
	});
});
