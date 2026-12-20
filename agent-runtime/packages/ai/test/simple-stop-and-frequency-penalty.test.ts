import { describe, expect, it } from "bun:test";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import type { Api, Context, Model, SimpleStreamOptions } from "@lina-agent-runtime/ai/types";
import {
	anthropicChunks,
	type CapturedRequest,
	captureFetch,
	completionsChunks,
	responsesChunks,
} from "./helpers/factory-droid";
import { testModel, userMessage } from "./helpers/uai7";

const CONTEXT: Context = {
	messages: [userMessage("hi", 1)],
};

const STUB = "x";

async function projected(model: Model<Api>, chunks: string[], options: SimpleStreamOptions) {
	const requests: CapturedRequest[] = [];
	const capture = captureFetch(requests, chunks);
	await streamSimple(model, CONTEXT, {
		apiKey: STUB,
		...options,
		fetch: capture,
	}).result();
	expect(requests).toHaveLength(1);
	return requests[0]!.body;
}

describe("simple request stopSequences and frequencyPenalty projection", () => {
	it.each([
		[
			"OpenAI reasoning",
			testModel({
				id: "gpt-5",
				api: "openai-completions",
				provider: "custom-proxy",
				baseUrl: "http://127.0.0.1:9/v1",
				reasoning: true,
				maxTokens: 32_000,
			}),
			"END",
		],
		[
			"xAI reasoning",
			testModel({
				id: "grok-3-mini",
				api: "openai-completions",
				provider: "xai",
				baseUrl: "https://api.x.ai/v1",
				reasoning: true,
				contextWindow: 131_072,
			}),
			undefined,
		],
		[
			"OpenAI Responses",
			testModel({
				id: "gpt-4o-mini",
				api: "openai-responses",
				provider: "openai",
				baseUrl: "https://api.openai.com/v1",
				contextWindow: 128_000,
				maxTokens: 16_384,
			}),
			undefined,
		],
	] as const)("retains stop/penalty capability filtering for %s", async (_name, model, stop) => {
		const chunks = model.api === "openai-responses" ? responsesChunks("ok") : completionsChunks("ok", model.id);
		const body = await projected(model, chunks, { stopSequences: ["END"], frequencyPenalty: 0.8 });
		if (stop) expect(body.stop).toBe(stop);
		else expect(body).not.toHaveProperty("stop");
		expect(body).not.toHaveProperty("frequency_penalty");
	});
});
