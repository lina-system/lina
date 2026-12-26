import { describe, expect, test } from "bun:test";
import { buildModel } from "../src/build";
import { getBundledModelReferenceIndex } from "../src/identity/bundled";
import { inheritReferenceThinking, resolveModelReference } from "../src/identity/reference";
import type { Api, Model, ModelSpec } from "../src/types";

/**
 * Mirrors `finalizeCustomModel` (`packages/coding-agent/src/config/custom-models.ts:139`)
 * so proxy/custom models built against `getBundledModelReferenceIndex()` preserve
 * reference-derived defaults across the full upstream catalog.
 */
function buildFromReference(id: string, api: Api, provider = "lina-0"): Model<Api> {
	const reference = resolveModelReference(id, getBundledModelReferenceIndex());
	const compat = (() => {
		const raw = reference?.compatConfig;
		if (!raw || reference.provider === provider) return raw;
		const lent: Record<string, unknown> = { ...raw };
		delete lent.supportsReasoningEffort;
		delete lent.omitReasoningEffort;
		delete lent.reasoningEffortMap;
		return lent as Model<Api>["compatConfig"];
	})();
	return buildModel({
		id,
		name: id,
		api,
		provider,
		providerType: "lina",
		baseUrl: "http://127.0.0.1:9/v1",
		reasoning: reference?.reasoning,
		thinking: inheritReferenceThinking(undefined, reference, "lina"),
		input: (reference?.input ?? ["text"]) as ("text" | "image")[],
		...(reference?.supportsTools !== undefined ? { supportsTools: reference.supportsTools } : {}),
		cost: reference?.cost ?? { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: reference?.contextWindow ?? 128000,
		maxTokens: reference?.maxTokens ?? 16384,
		omitMaxOutputTokens: reference?.omitMaxOutputTokens,
		compat,
	} as ModelSpec<Api>);
}

describe("Bundled model reference index parity regression", () => {
	test("preserves omitMaxOutputTokens from cursor reference claude-4.5-opus-high", () => {
		const ref = resolveModelReference("claude-4.5-opus-high", getBundledModelReferenceIndex());
		expect(ref?.provider).toBe("cursor");
		expect(ref?.omitMaxOutputTokens).toBe(true);
		const built = buildFromReference("claude-4.5-opus-high", "openai-completions");
		expect(built.omitMaxOutputTokens).toBe(true);
	});

	test("preserves supportsTools from chutes and google references", () => {
		const idx = getBundledModelReferenceIndex();
		const qwen = resolveModelReference("Qwen3.6-27B-TEE", idx);
		expect(qwen?.provider).toBe("chutes");
		expect(qwen?.supportsTools).toBe(true);
		expect(buildFromReference("Qwen3.6-27B-TEE", "openai-completions").supportsTools).toBe(true);

		const geminiImg = resolveModelReference("gemini-2.5-flash-image", idx);
		expect(geminiImg?.provider).toBe("google");
		expect(geminiImg?.supportsTools).toBe(false);
		expect(buildFromReference("gemini-2.5-flash-image", "openai-completions").supportsTools).toBe(false);
	});

	test("preserves qwen3.8-max reference without cross-provider whenThinking leak under openai-responses", () => {
		const idx = getBundledModelReferenceIndex();
		for (const id of ["qwen3.8-max", "alibaba-token-plan/qwen3.8-max", "cline-pass/qwen3.8-max"]) {
			const ref = resolveModelReference(id, idx);
			expect(ref?.provider).toBe("fireworks");
			expect(ref?.id).toBe("qwen3.8-max");
			expect(ref?.compatConfig).toBeUndefined();
			expect(ref?.cost).toEqual({ input: 2, output: 6, cacheRead: 0.25, cacheWrite: 0 });
			expect(ref?.supportsTools).toBe(false);

			const built = buildFromReference(id, "openai-responses");
			expect(built.compatConfig).toBeUndefined();
			expect(built.supportsTools).toBe(false);
			expect(built.cost).toEqual({ input: 2, output: 6, cacheRead: 0.25, cacheWrite: 0 });
		}
	});

	test("preserves compatConfig samplingParameters from openrouter reference", () => {
		const ref = resolveModelReference("aimlapi/deepseek/deepseek-chat-v3-0324", getBundledModelReferenceIndex());
		expect(ref?.provider).toBe("openrouter");
		expect(ref?.compatConfig).toEqual({ samplingParameters: ["temperature", "top_p", "top_k"] });
		const built = buildFromReference("aimlapi/deepseek/deepseek-chat-v3-0324", "openai-completions");
		expect((built.compat as { samplingParameters?: string[] }).samplingParameters).toEqual([
			"temperature",
			"top_p",
			"top_k",
		]);
	});

	test("preserves compatConfig reasoningContentField and supportsDeveloperRole from wafer-serverless reference", () => {
		const ref = resolveModelReference("nanogpt/deepseek/deepseek-v4.1-flash-1017", getBundledModelReferenceIndex());
		expect(ref?.provider).toBe("wafer-serverless");
		expect(ref?.compatConfig).toEqual({
			reasoningContentField: "reasoning_content",
			supportsDeveloperRole: false,
		});
		const built = buildFromReference("nanogpt/deepseek/deepseek-v4.1-flash-1017", "openai-completions");
		expect(built.compatConfig).toEqual({
			reasoningContentField: "reasoning_content",
			supportsDeveloperRole: false,
		});
		expect((built.compat as { reasoningContentField?: string }).reasoningContentField).toBe("reasoning_content");
		expect((built.compat as { supportsDeveloperRole?: boolean }).supportsDeveloperRole).toBe(false);
	});

	test("preserves alwaysSendMaxTokens and provider tie-break parity", () => {
		const idx = getBundledModelReferenceIndex();
		const mimo = resolveModelReference("XiaomiMiMo/MiMo-V2.6-Pro", idx);
		expect(mimo?.provider).toBe("deepinfra");
		expect((mimo?.compat as { alwaysSendMaxTokens?: boolean } | undefined)?.alwaysSendMaxTokens).toBe(false);
		expect(
			(mimo?.compat as { allowsSyntheticReasoningContentForToolCalls?: boolean } | undefined)
				?.allowsSyntheticReasoningContentForToolCalls,
		).toBe(true);

		const nano = resolveModelReference("cursor/gpt-5.4-nano", idx);
		expect(nano?.provider).toBe("openai");
		expect(nano?.omitMaxOutputTokens).toBeUndefined();
		expect(buildFromReference("cursor/gpt-5.4-nano", "openai-responses").omitMaxOutputTokens).toBeUndefined();
	});

	test("preserves sample suffix alias resolution", () => {
		const idx = getBundledModelReferenceIndex();
		expect(resolveModelReference("aimlapi/grok-4-fast-non-reasoning", idx)?.provider).toBe("xai");
	});
});
