import { describe, expect, test } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import {
	MODELS_DEV_PROVIDER_DESCRIPTORS,
	mapModelsDevToModels,
} from "@lina-agent-runtime/catalog/provider-models/openai-compat";

const COREWEAVE_ROW = {
	name: "GPT OSS 120B",
	api: "openai-completions",
	provider: "coreweave",
	baseUrl: "https://api.inference.wandb.ai/v1",
};

describe("CoreWeave Serverless Inference provider support", () => {
	test("maps stencil.so wandb metadata; the effort ladder comes from the gpt-oss class rules", () => {
		const model = {
			name: "GPT OSS 120B",
			tool_call: true,
			reasoning: false,
			limit: { context: 131072, output: 32768 },
			cost: { input: 0.15, output: 0.6 },
		};
		const mapped = mapModelsDevToModels(
			{ wandb: { models: { "openai/gpt-oss-120b": model } } },
			MODELS_DEV_PROVIDER_DESCRIPTORS,
		);
		const spec = mapped.find(row => row.provider === "coreweave")!;
		expect(spec).toMatchObject({
			...COREWEAVE_ROW,
			id: "openai/gpt-oss-120b",
			reasoning: true,
			contextWindow: 131072,
			maxTokens: 32768,
			cost: { input: 0.15, output: 0.6, cacheRead: 0, cacheWrite: 0 },
		});
		expect(buildModel(spec).thinking).toEqual({ mode: "effort", efforts: [Effort.Low, Effort.Medium, Effort.High] });
	});
});
