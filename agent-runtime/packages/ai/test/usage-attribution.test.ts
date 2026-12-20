import { describe, expect, it } from "bun:test";
import { applyAnthropicUsageExtras } from "@lina-agent-runtime/ai/providers/anthropic";
import { parseChunkUsage, streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import {
	calculateOpenAIUsageAccounting,
	populateResponsesUsageFromResponse,
} from "@lina-agent-runtime/ai/providers/openai-shared";
import type { Model } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { assistant, emptyUsage, sseResponse } from "./helpers/uai5";

const OPENAI_MODEL: Model<"openai-completions"> = buildModel({
	id: "gpt-5",
	name: "GPT-5",
	api: "openai-completions",
	provider: "openai",
	baseUrl: "https://api.openai.com",
	reasoning: true,
	input: ["text"],
	cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
	contextWindow: 200_000,
	maxTokens: 8_192,
});

const OPENROUTER_MODEL: Model<"openai-completions"> = buildModel({
	id: "deepseek/deepseek-v4-flash",
	name: "DeepSeek V4 Flash",
	api: "openai-completions",
	provider: "openrouter",
	baseUrl: "https://openrouter.ai/api/v1",
	reasoning: true,
	input: ["text"],
	cost: { input: 0.098, output: 0.196, cacheRead: 0.02, cacheWrite: 0 },
	contextWindow: 1_048_576,
	maxTokens: 384_000,
});

describe("OpenAI-compatible usage attribution", () => {
	it("distinguishes a measured zero from an absent or invalid token count", () => {
		const measured = (raw: object) => parseChunkUsage(raw, OPENAI_MODEL, undefined).measured;
		expect(parseChunkUsage({ prompt_tokens: 0 }, OPENAI_MODEL, undefined).provided).toEqual(["input"]);
		const zeros = {
			prompt_tokens: 0,
			completion_tokens: 0,
			prompt_tokens_details: { cached_tokens: 0, cache_write_tokens: 0 },
		};
		expect(parseChunkUsage(zeros, OPENAI_MODEL, undefined).provided).toEqual([
			"input",
			"output",
			"cache_read",
			"cache_write",
		]);
		for (const raw of [
			{ prompt_tokens: 0 },
			{ completion_tokens: 0 },
			{ prompt_tokens_details: { cached_tokens: 0 } },
		]) {
			expect(measured(raw)).toBe(true);
		}
		for (const raw of [
			{},
			{ total_tokens: 10 },
			{ cost: 1 },
			{ prompt_tokens: null },
			{ completion_tokens: "0" },
			{ cached_tokens: -1 },
			{ prompt_tokens: 0.5 },
		]) {
			expect(measured(raw)).toBe(false);
		}
	});

	it("keeps only the prompt cache evidence the gateway reported", () => {
		const cacheOf = (prompt_cache: unknown) =>
			parseChunkUsage({ prompt_tokens: 100, completion_tokens: 3, prompt_cache }, OPENAI_MODEL, undefined).cache;
		expect(
			cacheOf({
				provider: "upstream-a",
				eligible_prefix_tokens: 90,
				new_suffix_write_tokens: 0,
				write_micro_usd_per_mtok: 3_750_000,
				expires_at: "2030-01-02T12:04:05+09:00",
			}),
		).toStrictEqual({
			provider: "upstream-a",
			eligiblePrefixTokens: 90,
			newSuffixWriteTokens: 0,
			writeMicroUsdPerMtok: 3_750_000,
			expiresAt: Date.UTC(2030, 0, 2, 3, 4, 5),
		});
		expect(
			cacheOf({
				provider: "",
				eligible_prefix_tokens: -1,
				new_suffix_write_tokens: 1.5,
				write_micro_usd_per_mtok: 0,
				expires_at: "soon",
			}),
		).toStrictEqual({ writeMicroUsdPerMtok: 0 });
		for (const raw of [undefined, null, "cached", {}, { eligible_prefix_tokens: "90", expires_at: 1 }]) {
			expect(cacheOf(raw)).toBeUndefined();
		}
	});

	it("keeps the evidence when a later usage chunk does not repeat it", async () => {
		const chunk = (fields: object) => ({
			id: "c",
			object: "chat.completion.chunk",
			created: 0,
			model: "gpt-5",
			...fields,
		});
		const result = await streamOpenAICompletions(
			OPENAI_MODEL,
			{ messages: [{ role: "user", content: "hi", timestamp: 0 }] },
			{
				apiKey: "test-key",
				fetch: async () =>
					sseResponse([
						chunk({
							choices: [{ index: 0, delta: { content: "ok" }, finish_reason: "stop" }],
							usage: { prompt_tokens: 10, completion_tokens: 1, prompt_cache: { provider: "upstream-a" } },
						}),
						chunk({
							choices: [],
							usage: { prompt_tokens: 10, completion_tokens: 1, prompt_tokens_details: { cached_tokens: 4 } },
						}),
					]),
			},
		).result();
		expect(result.usage).toMatchObject({ cacheRead: 4, cache: { provider: "upstream-a" } });
	});

	it("merges the evidence field by field when usage chunks report parts of it", async () => {
		const chunk = (fields: object) => ({
			id: "c",
			object: "chat.completion.chunk",
			created: 0,
			model: "gpt-5",
			...fields,
		});
		const result = await streamOpenAICompletions(
			OPENAI_MODEL,
			{ messages: [{ role: "user", content: "hi", timestamp: 0 }] },
			{
				apiKey: "test-key",
				fetch: async () =>
					sseResponse([
						chunk({
							choices: [{ index: 0, delta: { content: "ok" }, finish_reason: "stop" }],
							usage: {
								prompt_tokens: 10,
								completion_tokens: 1,
								prompt_cache: {
									provider: "upstream-a",
									eligible_prefix_tokens: 8192,
									new_suffix_write_tokens: 0,
								},
							},
						}),
						chunk({
							choices: [],
							usage: {
								prompt_tokens: 10,
								completion_tokens: 1,
								prompt_tokens_details: { cached_tokens: 4 },
								prompt_cache: { provider: "upstream-b", write_micro_usd_per_mtok: 3750000 },
							},
						}),
					]),
			},
		).result();
		expect(result.usage.cache).toEqual({
			provider: "upstream-b",
			eligiblePrefixTokens: 8192,
			newSuffixWriteTokens: 0,
			writeMicroUsdPerMtok: 3750000,
		});
	});

	it("counts cache reads without inventing a prompt count or a cache write", () => {
		const parse = (raw: object) => parseChunkUsage(raw, OPENAI_MODEL, undefined);
		const partial = parse({ prompt_cache_hit_tokens: 6, prompt_cache_miss_tokens: 4 });
		expect(partial.provided).toEqual(["cache_read"]);
		expect(partial.promptTokens).toBeUndefined();
		expect(partial.totalTokens).toBe(6);
		expect(parse({ prompt_cache_miss_tokens: 4 })).toMatchObject({ provided: [], measured: false, cacheWrite: 0 });
		expect(parse({ prompt_tokens: 10, prompt_cache_miss_tokens: 4 })).toMatchObject({
			provided: ["input"],
			promptTokens: 10,
			input: 10,
			cacheWrite: 0,
		});
	});

	it("keeps the reported prompt count when cache details exceed it", () => {
		const usage = parseChunkUsage(
			{ prompt_tokens: 4, completion_tokens: 2, prompt_tokens_details: { cached_tokens: 3, cache_write_tokens: 5 } },
			OPENAI_MODEL,
			undefined,
		);
		expect(usage).toMatchObject({ promptTokens: 4, cacheRead: 3, cacheWrite: 5, totalTokens: 6 });
	});

	it("counts reasoning as a subset of completion tokens", () => {
		const usage = parseChunkUsage(
			{
				prompt_tokens: 1_000,
				completion_tokens: 100,
				prompt_tokens_details: { cached_tokens: 200 },
				completion_tokens_details: { reasoning_tokens: 40 },
			},
			OPENAI_MODEL,
			undefined,
		);
		expect(usage).toMatchObject({ output: 100, input: 800, cacheRead: 200, totalTokens: 1_100, reasoningTokens: 40 });
	});

	it.each([
		[0, 5_500, 500],
		[5_800, 0, 200],
		[200, 5_000, 800],
	] as const)("attributes OpenRouter reads=%s and writes=%s separately from input", (cacheRead, cacheWrite, input) => {
		const usage = parseChunkUsage(
			{
				prompt_tokens: 6_000,
				completion_tokens: 250,
				prompt_tokens_details: { cached_tokens: cacheRead, cache_write_tokens: cacheWrite },
			},
			OPENAI_MODEL,
			undefined,
		);
		expect(usage).toMatchObject({ input, cacheRead, cacheWrite, totalTokens: 6_250 });
	});

	it.each([
		[150, 100, 50, 350],
		[100, 100, 0, 300],
		[100, 0, 100, 300],
	] as const)(
		"counts native DeepSeek cache misses as billed input (prompt=%s hit=%s miss=%s)",
		(prompt_tokens, prompt_cache_hit_tokens, prompt_cache_miss_tokens, totalTokens) => {
			const usage = parseChunkUsage(
				{
					prompt_tokens,
					prompt_cache_hit_tokens,
					prompt_cache_miss_tokens,
					completion_tokens: 200,
				},
				OPENAI_MODEL,
				undefined,
			);
			expect(usage).toMatchObject({
				input: prompt_cache_miss_tokens,
				cacheRead: prompt_cache_hit_tokens,
				cacheWrite: 0,
				output: 200,
				totalTokens,
			});
		},
	);

	it("uses OpenRouter accounting when its usage fields accompany native DeepSeek fields", () => {
		const usage = parseChunkUsage(
			{
				prompt_tokens: 6_000,
				completion_tokens: 250,
				prompt_cache_hit_tokens: 200,
				prompt_cache_miss_tokens: 50,
				prompt_tokens_details: { cached_tokens: 200, cache_write_tokens: 5_000 },
			},
			OPENAI_MODEL,
			undefined,
		);
		expect(usage).toMatchObject({ input: 800, cacheRead: 200, cacheWrite: 5_000, totalTokens: 6_250 });
	});

	it("reads Vertex/Gemini cachedContentTokenCount as a fallback", () => {
		const usage = parseChunkUsage(
			{
				prompt_tokens: 33_006,
				completion_tokens: 110,
				total_tokens: 33_116,
				cachedContentTokenCount: 28_639,
			},
			OPENAI_MODEL,
			undefined,
		);
		expect(usage).toMatchObject({ cacheRead: 28_639, input: 4_367, totalTokens: 33_116 });
	});

	it("omits reasoningTokens when no reasoning_tokens are reported", () => {
		const usage = parseChunkUsage({ prompt_tokens: 50, completion_tokens: 25 }, OPENAI_MODEL, undefined);
		expect(usage.reasoningTokens).toBeUndefined();
	});

	it("uses OpenRouter's reported account charge instead of the catalog estimate", () => {
		const usage = parseChunkUsage(
			{
				prompt_tokens: 1_000_000,
				completion_tokens: 100_000,
				cost: 0.42,
			},
			OPENROUTER_MODEL,
			undefined,
		);

		expect(usage.cost.total).toBe(0.42);
		expect(usage.cost.input + usage.cost.output + usage.cost.cacheRead + usage.cost.cacheWrite).toBeCloseTo(0.42);
	});

	it("treats zero provider cache-write as present when native fields pass through", () => {
		const usage = calculateOpenAIUsageAccounting({
			promptTokens: 150,
			outputTokens: 25,
			cachedTokens: 100,
			reasoningTokens: 0,
			cacheWriteOpenRouter: 0,
			cacheWriteDeepSeek: 50,
			hasDeepSeekCacheHitAndMiss: true,
		});

		expect(usage).toMatchObject({ input: 50, cacheRead: 100, cacheWrite: 0, totalTokens: 175 });
	});
});

describe("openai-responses usage attribution", () => {
	it("keeps only supplied counts, including zero", () => {
		const output = assistant([], { api: "openai-responses", provider: "openai", model: "scripted" });
		populateResponsesUsageFromResponse(output, { total_tokens: 42 });
		expect(output.usage).toMatchObject({ measured: false, provided: [] });
		populateResponsesUsageFromResponse(output, { input_tokens: 0, input_tokens_details: { cached_tokens: 0 } });
		expect(output.usage).toMatchObject({ measured: true, promptTokens: 0, provided: ["input", "cache_read"] });
		populateResponsesUsageFromResponse(output, { output_tokens: 0, input_tokens_details: { cache_write_tokens: 0 } });
		expect(output.usage).toMatchObject({ measured: true, provided: ["output", "cache_write"] });
		expect(output.usage.promptTokens).toBeUndefined();
	});

	it("separates Responses orchestration tokens from conversation usage", () => {
		const output = assistant([], {
			api: "openai-responses",
			provider: "sakana",
			model: "fugu-ultra",
			stopReason: "stop",
		});

		populateResponsesUsageFromResponse(output, {
			input_tokens: 120,
			output_tokens: 80,
			total_tokens: 270,
			input_tokens_details: {
				cached_tokens: 10,
				orchestration_input_tokens: 30,
				orchestration_input_cached_tokens: 5,
			},
			output_tokens_details: {
				orchestration_output_tokens: 40,
			},
		});

		expect(output.usage).toMatchObject({
			input: 110,
			cacheRead: 10,
			output: 80,
			orchestration: { input: 25, cacheRead: 5, output: 40 },
			totalTokens: 270,
		});
	});

	it("does not label Codex orchestration input as an uncached prompt miss when primary totals include it", () => {
		const output = assistant([], {
			api: "openai-codex-responses",
			provider: "openai-codex",
			model: "gpt-5.5",
			stopReason: "toolUse",
		});

		populateResponsesUsageFromResponse(output, {
			input_tokens: 185_853,
			output_tokens: 29,
			total_tokens: 185_882,
			input_tokens_details: {
				cached_tokens: 180_224,
				orchestration_input_tokens: 5_629,
				orchestration_input_cached_tokens: 0,
			},
		});

		expect(output.usage).toMatchObject({
			input: 0,
			cacheRead: 180_224,
			output: 29,
			orchestration: { input: 5_629 },
			totalTokens: 185_882,
		});
	});

	it.each([
		{
			name: "scalar cache_write_tokens over any TTL breakdown",
			details: { cached_tokens: 100, cache_write_tokens: 70 },
			expected: 70,
		},
		{
			name: "nested TTL breakdown over the top-level one",
			details: { cached_tokens: 100, cache_write_tokens_details: { ttl_30m_tokens: 25, ttl_12h_tokens: 15 } },
			expected: 40,
		},
	])("prefers $name for cacheWrite", ({ details, expected }) => {
		const output = assistant([], { api: "openai-codex-responses", provider: "openai-codex", model: "gpt-6-sol" });

		populateResponsesUsageFromResponse(output, {
			input_tokens: 200,
			output_tokens: 50,
			total_tokens: 300,
			input_tokens_details: details,
			cache_write_tokens_details: { ttl_30m_tokens: 60, ttl_12h_tokens: 40 },
		});

		expect(output.usage.cacheWrite).toBe(expected);
	});
});

describe("Anthropic usage extras", () => {
	it.each([
		[1200, 800, { ephemeral5m: 1200, ephemeral1h: 800 }],
		[50, 0, { ephemeral5m: 50 }],
	] as const)(
		"omits empty cache TTL buckets (%s / %s)",
		(ephemeral_5m_input_tokens, ephemeral_1h_input_tokens, expected) => {
			const usage = emptyUsage();
			applyAnthropicUsageExtras(usage, { cache_creation: { ephemeral_5m_input_tokens, ephemeral_1h_input_tokens } });
			expect(usage.cttl).toEqual(expected);
		},
	);

	it.each([
		[3, 1, { webSearch: 3, webFetch: 1 }],
		[0, 0, undefined],
	] as const)("omits empty server tool counters (%s / %s)", (web_search_requests, web_fetch_requests, expected) => {
		const usage = emptyUsage();
		applyAnthropicUsageExtras(usage, { server_tool_use: { web_search_requests, web_fetch_requests } });
		expect(usage.server).toEqual(expected);
	});

	it("does not clobber a previously-populated breakdown when called with no cache_creation field (message_delta case)", () => {
		// message_start populated the 5m/1h split; message_delta lacks cache_creation
		// but reports cumulative server_tool_use. The helper must not erase the breakdown
		// already on the usage object.
		const usage = emptyUsage();
		usage.cttl = { ephemeral5m: 100, ephemeral1h: 200 };

		applyAnthropicUsageExtras(usage, {
			server_tool_use: { web_search_requests: 2, web_fetch_requests: 0 },
		});

		expect(usage.cttl).toEqual({ ephemeral5m: 100, ephemeral1h: 200 });
		expect(usage.server).toEqual({ webSearch: 2 });
	});

	it("treats null SDK fields as absent (cache_creation: null skips breakdown)", () => {
		const usage = emptyUsage();
		applyAnthropicUsageExtras(usage, {
			cache_creation: null,
			server_tool_use: null,
		});

		expect(usage.cttl).toBeUndefined();
		expect(usage.server).toBeUndefined();
	});

	it.each([
		[{ thinking_tokens: 412 }, 412],
		[{ reasoning_tokens: 128 }, 128],
		[{ thinking_tokens: 412, reasoning_tokens: 128 }, 412],
		[{ thinking_tokens: 0 }, 0],
		[{}, 99],
		[{ thinking_tokens: null }, 99],
	] as const)("captures output_tokens_details (%j) into reasoningTokens", (output_tokens_details, expected) => {
		const usage = emptyUsage();
		Object.assign(usage, { reasoningTokens: 99 });
		applyAnthropicUsageExtras(usage, { output_tokens_details });
		expect(usage.reasoningTokens).toBe(expected);
	});

	it("preserves prior reasoningTokens when output_tokens_details is omitted or null", () => {
		const usage = emptyUsage();
		usage.reasoningTokens = 320;
		applyAnthropicUsageExtras(usage, { server_tool_use: { web_search_requests: 1 } });
		expect(usage.reasoningTokens).toBe(320);
		applyAnthropicUsageExtras(usage, { output_tokens_details: null });
		expect(usage.reasoningTokens).toBe(320);
	});
});
