import { expect, it } from "bun:test";
import { streamOpenAIResponses } from "@lina-agent-runtime/ai/providers/openai-responses";
import { testModel, userMessage } from "./helpers/uai7";

const spec = {
	id: "google/gemini-4-argon",
	api: "openai-responses",
	reasoning: true,
	contextWindow: 1_048_576,
	maxTokens: 65_536,
} as const;
const model = testModel({ ...spec, provider: "openrouter", baseUrl: "https://openrouter.example/api/v1" });
const context = { messages: [userMessage("Continue")] };
const responseId = "gen-malformed-response";
const usage = {
	input_tokens: 100,
	output_tokens: 604,
	total_tokens: 704,
	output_tokens_details: { reasoning_tokens: 590 },
};
const requestLog = [`POST ${model.baseUrl}/responses`];

const itemDone = (item: object) => ({ type: "response.output_item.done", output_index: 0, item });

async function run({
	target = model,
	response = {},
	prefix = [],
}: {
	target?: typeof model;
	response?: Record<string, unknown>;
	prefix?: unknown[];
} = {}) {
	const requests: string[] = [];
	const result = await streamOpenAIResponses(target, context, {
		apiKey: "test-key",
		fetch: async (input, init) => {
			const url = String(input);
			requests.push(`${init?.method ?? "GET"} ${url}`);
			if (!url.endsWith("/responses")) throw new Error(`Unexpected request: ${url}`);
			const completed = { id: responseId, status: "completed", usage, output: [], ...response };
			const body = [...prefix, { type: "response.completed", response: completed }]
				.map(event => `data: ${JSON.stringify(event)}\n\n`)
				.join("");
			return new Response(body, { headers: { "content-type": "text/event-stream" } });
		},
	}).result();
	return { result, requests };
}

it("rejects an explicit native failure before promoting an earlier tool call", async () => {
	const { result, requests } = await run({
		response: { native_finish_reason: "MALFORMED_FUNCTION_CALL" },
		prefix: [itemDone({ type: "function_call", id: "fc_1", call_id: "call_1", name: "write", arguments: "{}" })],
	});
	expect(result).toMatchObject({ stopReason: "error", responseId, usage: { output: 604 } });
	expect(result.errorMessage).toContain("MALFORMED_FUNCTION_CALL");
	expect(requests).toEqual(requestLog.slice(0, 1));
});

it.each([
	["MALFORMED_RESPONSE", 1],
	["UNEXPECTED_TOOL_CALL", 1],
	["network_error", 2],
] as const)("leaves terminal %s retry to the appropriate layer", async (reason, posts) => {
	const { result, requests } = await run({ response: { native_finish_reason: reason } });
	expect(result.stopReason).toBe("error");
	expect(result.errorMessage).toContain(reason);
	expect(requests).toEqual(Array.from({ length: posts }, () => requestLog[0]));
});

it("does not look up metadata for signed reasoning-only progress", async () => {
	const item = { type: "reasoning", id: "rs_1", summary: [] };
	const { result, requests } = await run({
		prefix: [
			{ type: "response.output_item.added", output_index: 0, item },
			itemDone({ ...item, encrypted_content: "opaque-signature" }),
		],
	});
	expect(result.stopReason).toBe("stop");
	expect(result.content).toContainEqual(
		expect.objectContaining({ type: "thinking", thinkingSignature: expect.any(String) }),
	);
	expect(requests).toEqual(requestLog.slice(0, 1));
});

it("does not send OpenRouter generation requests to other Responses providers", async () => {
	const target = testModel({ ...spec, provider: "openai", baseUrl: "https://other.example/v1" });
	const { result, requests } = await run({ target });
	expect(result.stopReason).toBe("stop");
	expect(requests).toEqual([`POST ${target.baseUrl}/responses`]);
});
