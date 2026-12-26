import { expect, it } from "bun:test";
import { streamSimple } from "@lina-agent-runtime/ai";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

function singleChunkFetch(sse: string): FetchImpl {
	const bytes = new TextEncoder().encode(sse);
	return Object.assign(
		async () =>
			new Response(
				new ReadableStream<Uint8Array>({
					start(controller) {
						controller.enqueue(bytes);
						controller.close();
					},
				}),
				{ status: 200, headers: { "content-type": "text/event-stream" } },
			),
		{ preconnect: fetch.preconnect },
	);
}

it("streamSimple aborts instead of returning toolUse when single-chunk completions SSE ends mid-iteration", async () => {
	const sse =
		'data: {"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"","reasoning_text":"```\\n\\n","reasoning":"plan"}}]}\n\n' +
		'data: {"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":30,"completion_tokens":5}}\n\n' +
		"data: [DONE]\n\n";
	const model = buildModel({
		id: "deepseek-v3.2",
		name: "M",
		api: "openai-completions",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example/v1",
		reasoning: true,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128_000,
		maxTokens: 4096,
	});
	const ac = new AbortController();
	const stream = streamSimple(
		model,
		{ systemPrompt: ["sys"], messages: [{ role: "user", content: "go", timestamp: 1 }] },
		{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: singleChunkFetch(sse) },
	);
	let seen = 0;
	for await (const _event of stream) {
		if (seen++ === 3) ac.abort();
	}
	const result = await stream.result();
	expect(result.stopReason).toBe("aborted");
});

it("streamSimple aborts instead of returning stop when single-chunk anthropic SSE ends mid-iteration", async () => {
	const sse =
		'event: message_start\r\ndata:{"type":"message_start","message":{"id":"msg1","type":"message","role":"assistant","model":"m1","content":[],"stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1}}}\r\n\r\n' +
		'event: content_block_start\r\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu0","name":"s","input":{}}}\r\n\r\n' +
		'event: content_block_stop\r\ndata: {"type":"content_block_stop","index":0}\r\n\r\n' +
		'event: message_delta\r\ndata: {"type":"message_delta","delta":{"stop_reason":"pause_turn","stop_sequence":null},"usage":{"output_tokens":29}}\r\n\r\n' +
		'event: message_stop\r\ndata: {"type":"message_stop"}\r\n\r\n';
	const model = buildModel({
		id: "claude-sonnet-4-5",
		name: "M",
		api: "anthropic-messages",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example",
		reasoning: true,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128_000,
		maxTokens: 4096,
	});
	// Run twice so the second call hits the cached lazy provider module path.
	for (let run = 0; run < 2; run++) {
		const ac = new AbortController();
		const stream = streamSimple(
			model,
			{ systemPrompt: ["sys"], messages: [{ role: "user", content: "go", timestamp: 1 }] },
			{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: singleChunkFetch(sse) },
		);
		let seen = 0;
		for await (const _event of stream) {
			if (seen++ === 2) ac.abort();
		}
		const result = await stream.result();
		expect(result.stopReason).toBe("aborted");
	}
});

it("streamSimple aborts instead of returning stop when single-chunk responses SSE ends mid-iteration", async () => {
	const sse =
		'event: response.created\ndata: {"type":"response.created","sequence_number":0,"response":{"id":"r1","status":"in_progress","model":"m1","output":[]}}\n\n' +
		'event: response.output_item.added\ndata: {"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":"i0","role":"assistant","content":[],"status":"in_progress"}}\n\n' +
		'event: response.content_part.added\ndata: {"type":"response.content_part.added","sequence_number":2,"output_index":0,"item_id":"i0","content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}\n\n' +
		'event: response.output_text.delta\ndata: {"type":"response.output_text.delta","sequence_number":3,"output_index":0,"item_id":"i0","content_index":0,"delta":"hi"}\n\n' +
		'event: response.output_text.done\ndata: {"type":"response.output_text.done","sequence_number":4,"output_index":0,"item_id":"i0","content_index":0,"text":"hi"}\n\n' +
		'event: response.output_item.done\ndata: {"type":"response.output_item.done","sequence_number":5,"output_index":0,"item":{"type":"message","id":"i0","role":"assistant","content":[{"type":"output_text","text":"hi","annotations":[]}],"status":"completed"}}\n\n' +
		'event: response.completed\ndata: {"type":"response.completed","sequence_number":6,"response":{"id":"r1","model":"m1","status":"completed","output":[{"type":"message","id":"i0","role":"assistant","content":[{"type":"output_text","text":"hi","annotations":[]}],"status":"completed"}]}}\n\n' +
		"data: [DONE]\n\n";
	const model = buildModel({
		id: "gpt-5.2",
		name: "M",
		api: "openai-responses",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example/v1",
		reasoning: true,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128_000,
		maxTokens: 4096,
	});
	for (let run = 0; run < 2; run++) {
		const ac = new AbortController();
		const stream = streamSimple(
			model,
			{ systemPrompt: ["sys"], messages: [{ role: "user", content: "go", timestamp: 1 }] },
			{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: singleChunkFetch(sse) },
		);
		let seen = 0;
		for await (const _event of stream) {
			if (seen++ === 2) ac.abort();
		}
		const result = await stream.result();
		expect(result.stopReason).toBe("aborted");
	}
});
