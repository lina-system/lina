import { describe, expect, test } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { Context } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { seedModels } from "@lina-agent-runtime/catalog/compat/providers";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { expectBearerProbe, inspectPayload, loginAttempt } from "./helpers/uai9";

const mercury3 = buildModel(seedModels<"openai-completions">("inception").find(model => model.id === "mercury-3")!);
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
