import { expect, test } from "bun:test";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import { buildModel } from "@lina-agent-runtime/catalog/build";

// Regression test: with synchronous EventStream sinks,
// LeakedThinkingProjector froze the mid-stream toolCall snapshot ("wor") before
// response.function_call_arguments.done rewrote arguments to { __parseError, __rawJson },
// then returned the stale string when response.failed closed without toolcall_end.
test("streamSimple preserves __parseError arguments object on response.failed after arguments.done", async () => {
	const sse = [
		[
			"response.created",
			{
				type: "response.created",
				sequence_number: 0,
				response: { id: "r1", status: "in_progress", model: "m1", output: [] },
			},
		],
		[
			"response.output_item.added",
			{
				type: "response.output_item.added",
				sequence_number: 1,
				output_index: 0,
				item: { type: "function_call", id: "i0", call_id: "call0", name: "s", arguments: "" },
			},
		],
		[
			"response.function_call_arguments.delta",
			{
				type: "response.function_call_arguments.delta",
				sequence_number: 2,
				output_index: 0,
				item_id: "i0",
				delta: '"wor',
			},
		],
		[
			"response.function_call_arguments.delta",
			{
				type: "response.function_call_arguments.delta",
				sequence_number: 3,
				output_index: 0,
				item_id: "i0",
				delta: '{"q":',
			},
		],
		[
			"response.function_call_arguments.done",
			{
				type: "response.function_call_arguments.done",
				sequence_number: 4,
				output_index: 0,
				item_id: "i0",
				arguments: '"wor{"q":',
			},
		],
		[
			"response.failed",
			{
				type: "response.failed",
				sequence_number: 5,
				response: {
					id: "r1",
					model: "m1",
					status: "failed",
					output: [],
					error: { code: "server_error", message: "boom" },
				},
			},
		],
	]
		.map(([event, data]) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`)
		.join("");

	const model = buildModel({
		id: "gpt-5.2",
		name: "M",
		api: "openai-responses",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example/v1",
		reasoning: true,
		input: ["text"],
		cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 1 },
		contextWindow: 128000,
		maxTokens: 16384,
	});

	const stream = streamSimple(
		model,
		{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
		{
			apiKey: "k",
			maxHttpAttempts: 1,
			fetch: async () => new Response(sse, { status: 200, headers: { "content-type": "text/event-stream" } }),
		},
	);
	const result = await stream.result();
	expect(result.stopReason).toBe("error");
	expect(result.content).toHaveLength(1);
	const block = result.content[0]!;
	expect(block.type).toBe("toolCall");
	if (block.type !== "toolCall") return;
	expect(typeof block.arguments).toBe("object");
	expect(block.arguments).toMatchObject({
		__parseError: expect.stringContaining("Unexpected trailing characters"),
		__rawJson: '"wor{"q":',
	});
});
