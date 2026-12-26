import { describe, expect, test } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { Context } from "@lina-agent-runtime/ai/types";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { inspectPayload, modelFixture } from "./helpers/uai9";

const mercury3 = modelFixture({
	id: "mercury-3",
	api: "openai-completions",
	provider: "custom",
	baseUrl: "https://gateway.example/v1",
	reasoning: true,
	contextWindow: 1_000_000,
	maxTokens: 131_072,
	thinking: {
		mode: "effort",
		efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High],
		effortMap: { minimal: "instant" },
	},
	compat: {
		supportsDeveloperRole: false,
		supportsStore: false,
		supportsReasoningEffort: true,
		maxTokensField: "max_completion_tokens",
		reasoningDisableMode: "lowest-effort",
		clampOutputToModelMax: true,
	},
});
const context: Context = {
	systemPrompt: ["You are a coding assistant."],
	messages: [{ role: "user", content: "hello", timestamp: 0 }],
};

describe("Inception chat requests", () => {
	test.each([
		{ options: { reasoning: Effort.Minimal }, wireEffort: "instant" },
		{ options: { reasoning: Effort.High }, wireEffort: "high" },
		{ options: { disableReasoning: true }, wireEffort: "instant" },
	])("serializes $options without unsupported OpenAI fields", async ({ options, wireEffort }) => {
		const { payload } = await inspectPayload<Record<string, unknown>>(observer =>
			streamOpenAICompletions(mercury3, context, {
				...observer,
				...options,
				apiKey: "inception-test-key",
				maxTokens: 131_072,
			}),
		);
		expect(payload?.reasoning_effort).toBe(wireEffort);
		expect(payload?.max_completion_tokens).toBe(131_072);
		expect(payload).not.toHaveProperty("max_tokens");
		expect(payload).not.toHaveProperty("store");
		expect(payload?.messages).toEqual([
			expect.objectContaining({ role: "system" }),
			expect.objectContaining({ role: "user" }),
		]);
	});
});
