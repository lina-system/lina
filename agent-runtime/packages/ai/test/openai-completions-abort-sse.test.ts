import { expect, it } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

it("aborts before emitting toolUse when the consumer aborts mid-chunk during for-await", async () => {
	const sse =
		'data: {"id":"","object":"chat.completion.chunk","model":"m1","choices":[{"index":0,"delta":{"content":"hi","reasoning_text":"plan"},"finish_reason":null}]}\n\n' +
		'data: {"id":"","created":14211,"model":"m1","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"function_call"}]}\n\n' +
		'data: {"id":"","created":83084,"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":1}}\n\n' +
		"data: [DONE]\n\n";
	const bytes = new TextEncoder().encode(sse);
	const mockFetch: FetchImpl = Object.assign(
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
	const model = buildModel({
		id: "gpt-5.2",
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
	const stream = streamOpenAICompletions(
		model,
		{ systemPrompt: ["sys"], messages: [{ role: "user", content: "go", timestamp: 1 }] },
		{ apiKey: "k", maxHttpAttempts: 1, signal: ac.signal, fetch: mockFetch },
	);
	let seen = 0;
	for await (const _event of stream) {
		if (seen++ === 1) ac.abort();
	}
	const result = await stream.result();
	expect(result.stopReason).toBe("aborted");
});
