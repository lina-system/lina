import { afterEach, describe, expect, test } from "bun:test";
import { clearCustomApis, registerCustomApi } from "@lina-agent-runtime/ai/api-registry";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import type { Api, Context, Model, SimpleStreamOptions } from "@lina-agent-runtime/ai/types";
import { AssistantMessageEventStream } from "@lina-agent-runtime/ai/utils/event-stream";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { type GeneratedProvider, getBundledModel } from "@lina-agent-runtime/catalog/models";
import { fetchOpenRouterChatModels } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { simplePayload as captureSimple } from "./helpers/uai4";
import { userMessage, testModel } from "./helpers/uai7";

// Whether a model accepts `temperature`/`top_p` is a property of the model
// lineage, not of the provider serving it: GPT-5+/GPT-6 and adaptive Claude
// reject them with a 400 on Bedrock, OpenRouter, and every other host. Class
// rules assign `supportsSamplingParams` on every compat record, and the
// stream entry points drop sampling options when it resolves `false`.

const context: Context = { messages: [userMessage("hi")] };

function bundled<TApi extends Api>(provider: GeneratedProvider, id: string): Model<TApi> {
	const model = getBundledModel<TApi>(provider, id);
	if (!model) throw new Error(`missing bundled model ${provider}/${id}`);
	return model;
}

const sampling = { temperature: 0, topP: 0.9, topK: 40, frequencyPenalty: 1 };
const wire = (payload: unknown): Record<string, unknown> => JSON.parse(JSON.stringify(payload));
function simplePayload(model: Model<Api>) {
	return captureSimple(model, context, {
		...sampling,
		maxTokens: 16,
		providerOptions: { bearerToken: "test-token" },
	}).then(wire);
}

afterEach(() => {
	clearCustomApis();
});

describe("sampling params are gated by model, on every provider", () => {
	test("OpenRouter Claude Opus 5.5 omits all sampling overrides", async () => {
		const payload = await simplePayload(bundled("openrouter", "anthropic/claude-opus-5.5"));
		expect(payload).not.toHaveProperty("temperature");
		expect(payload).not.toHaveProperty("top_p");
		expect(payload).not.toHaveProperty("top_k");
	});

	test("OpenRouter Claude Sonnet 4.5 sends the advertised sampling fields", async () => {
		const payload = await simplePayload(bundled("openrouter", "anthropic/claude-sonnet-4.5"));
		expect(payload).toMatchObject({ temperature: 0, top_k: 40 });
	});

	test("OpenRouter discovery restricts the request to reported model parameters", async () => {
		const specs = await fetchOpenRouterChatModels({
			fetch: async () =>
				Response.json({
					data: [{ id: "example/chat", supported_parameters: ["tools", "top_p"], context_length: 4096 }],
				}),
		});
		const spec = specs?.[0];
		if (!spec) throw new Error("OpenRouter returned no usable model");
		const payload = await simplePayload(buildModel(spec));
		expect(payload.top_p).toBe(0.9);
		expect(payload).not.toHaveProperty("temperature");
		expect(payload).not.toHaveProperty("top_k");
	});

	test("native OpenAI chat sends temperature and top_p, but not the non-standard top_k", async () => {
		const model = testModel({
			id: "gpt-4o-mini",
			api: "openai-completions",
			provider: "openai",
			baseUrl: "https://api.openai.com/v1",
		});
		const payload = await simplePayload(model);
		expect(payload).toMatchObject({ temperature: 0, top_p: 0.9 });
		expect(payload).not.toHaveProperty("top_k");
	});

	test("a custom API adapter receives no sampling options, including frequencyPenalty", () => {
		let received: SimpleStreamOptions | undefined;
		registerCustomApi("sampling-gate-test", (_model, _context, options) => {
			received = options;
			return new AssistantMessageEventStream();
		});
		const model = bundled("openai", "gpt-6-luna");
		void streamSimple({ ...model, api: "sampling-gate-test" }, context, {
			...sampling,
			presencePenalty: 1,
		});
		expect(received).toBeDefined();
		expect(received).not.toHaveProperty("temperature");
		expect(received).not.toHaveProperty("topP");
		expect(received).not.toHaveProperty("topK");
		expect(received).not.toHaveProperty("frequencyPenalty");
		expect(received).not.toHaveProperty("presencePenalty");
	});

	test("an explicit compat override re-enables sampling for a custom endpoint", async () => {
		const model = testModel({
			id: "gpt-5",
			api: "openai-completions",
			provider: "custom-proxy",
			baseUrl: "http://127.0.0.1:9/v1",
			reasoning: true,
			maxTokens: 32_000,
			compat: { supportsSamplingParams: true, samplingParameters: ["temperature", "top_k"] },
		});
		const payload = await simplePayload(model);
		expect(payload).toMatchObject({ temperature: 0, top_k: 40 });
		expect(payload).not.toHaveProperty("top_p");
	});
});
