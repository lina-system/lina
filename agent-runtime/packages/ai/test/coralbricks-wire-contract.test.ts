// The Coral Chat Completions contract uses reasoning_effort, reasoning_content and free cache reads.
import { expect, it } from "bun:test";
import type { Model } from "@lina-agent-runtime/ai/types";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import type { ModelSpec } from "@lina-agent-runtime/catalog/types";
import { scriptedChat } from "./helpers/uai7";
import { modelFixture } from "./helpers/uai9";

const baseUrl = "https://inference.coralbricks.ai/v1";
const apiKey = "cb-test-key";
const glmId = "glm-5.3-fast";
const deepSeekId = "deepseek-v4.1-flash-fast";
const efforts = [Effort.Low, Effort.High, Effort.Max];

function coralModel(spec: Pick<ModelSpec<"openai-completions">, "id"> & Partial<ModelSpec<"openai-completions">>) {
	return modelFixture({
		api: "openai-completions",
		provider: "custom",
		baseUrl,
		reasoning: true,
		...spec,
		compat: { supportsDeveloperRole: false, supportsStore: false, maxTokensField: "max_tokens", ...spec.compat },
	});
}

const models: readonly Model<"openai-completions">[] = [
	coralModel({
		id: glmId,
		thinking: { mode: "effort", efforts, defaultLevel: Effort.Max, requiresEffort: true },
		compat: { reasoningDisableMode: "lowest-effort" },
	}),
	coralModel({
		id: deepSeekId,
		thinking: { mode: "effort", efforts },
		cost: { input: 0.3, output: 1.2, cacheRead: 0, cacheWrite: 0.09 },
		compat: { reasoningDisableMode: "none-effort" },
	}),
];

function model(id: string): Model<"openai-completions"> {
	const found = models.find(candidate => candidate.id === id);
	if (!found) throw new Error(`Missing CoralBricks model ${id}`);
	return found;
}

it.each([
	[glmId, { reasoning: "high" }, "high"],
	[glmId, { disableReasoning: true }, "low"],
	[deepSeekId, {}, undefined],
	[deepSeekId, { disableReasoning: true }, "none"],
] as const)("uses Coral's chat endpoint and maps %s %j to effort %j", async (id, options, effort) => {
	const { url, headers, payload, result } = await scriptedChat(model(id), { apiKey, maxTokens: 1024, ...options });
	expect(result.stopReason).toBe("stop");
	expect(url).toBe(`${baseUrl}/chat/completions`);
	expect(headers.get("authorization")).toBe("Bearer cb-test-key");
	expect(payload).toMatchObject({ model: id, max_tokens: 1024 });
	expect(payload.reasoning_effort).toBe(effort);
	for (const field of ["max_completion_tokens", "store", "thinking", "reasoning", "enable_thinking"]) {
		expect(payload).not.toHaveProperty(field);
	}
});

it("uses discovery metadata to encode thinking effort and off for models without KDL entries", async () => {
	const [optional, mandatory] = [false, true].map(requiresEffort =>
		coralModel({
			id: requiresEffort ? "coral-future-mandatory" : "coral-future-optional",
			thinking: { mode: "effort", efforts, requiresEffort },
			compat: {
				trustExplicitThinkingOnly: true,
				reasoningDisableMode: requiresEffort ? "lowest-effort" : "none-effort",
			},
		}),
	);
	if (!optional || !mandatory) throw new Error("Expected both CoralBricks models");
	for (const [target, options, effort] of [
		[optional, { reasoning: "high" }, "high"],
		[optional, { disableReasoning: true }, "none"],
		[optional, {}, undefined],
		[mandatory, { disableReasoning: true }, "low"],
	] as const) {
		const { payload, result } = await scriptedChat(target, { apiKey, ...options });
		expect(result.stopReason).toBe("stop");
		expect(payload.reasoning_effort).toBe(effort);
	}
});

it("parses streamed reasoning_content before the final text", async () => {
	const { result } = await scriptedChat(model(glmId), { apiKey, reasoning: "high" }, [
		{ reasoning_content: '1. The user asks "What is 2+2?"' },
		{ content: "4" },
	]);
	expect(result.stopReason).toBe("stop");
	expect(result.content).toEqual([
		{
			type: "thinking",
			thinking: '1. The user asks "What is 2+2?"',
			thinkingSignature: "reasoning_content",
			summary: false,
			duration: expect.any(Number),
		},
		{ type: "text", text: "4" },
	]);
});

it("counts free cached reads and bills writes at the model's cache-write rate", async () => {
	const { result } = await scriptedChat(model(deepSeekId), { apiKey }, undefined, {
		prompt_tokens: 1000,
		prompt_tokens_details: { cached_tokens: 900, cache_write_tokens: 90 },
		completion_tokens: 10,
	});
	expect(result.usage).toMatchObject({ cacheRead: 900, cacheWrite: 90, cost: { cacheRead: 0 } });
	expect(result.usage.cost.cacheWrite).toBeCloseTo(0.0000081, 9); // 90 tokens at $0.09/M.
});
