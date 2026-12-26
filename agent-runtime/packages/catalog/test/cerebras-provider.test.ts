import { describe, expect, test } from "bun:test";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { simpleCompatModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import type { FetchImpl } from "@lina-agent-runtime/catalog/types";
import { listFetch } from "./helpers/ucatalog2";

/**
 * The shared compat manager pointed at Cerebras. Its rows are attributed to `cerebras`, so the
 * bundled rows and `rules/providers/cerebras.kdl` apply as they do for any model of that provider.
 */
async function discover(config: { apiKey: string; fetch: FetchImpl }) {
	const manager = simpleCompatModelManagerOptions("groq", { ...config, baseUrl: "https://api.cerebras.ai/v1" });
	const { models } = await resolveProviderModels(
		{
			providerId: "cerebras",
			cacheDbPath: ":memory:",
			fetchDynamicModels: async () =>
				(await manager.fetchDynamicModels?.())?.map(model => ({ ...model, provider: "cerebras" })) ?? null,
		},
		"online",
	);
	return new Map(models.map(model => [model.id, model]));
}

describe("Cerebras provider discovery", () => {
	test("discovers image capability and provider-reported limits, keeping invalid limits unknown", async () => {
		const { fetch, calls } = listFetch([
			{ id: "gemma-4-31b" },
			{ id: "llama3.1-8b" },
			{ id: "new-unbundled-model", context_length: 200_000, max_completion_tokens: 32_000 },
			{ id: "invalid-context", context_length: 0, max_completion_tokens: 32_000 },
			{ id: "invalid-output", context_length: 200_000, max_completion_tokens: 0 },
		]);
		const models = await discover({ apiKey: "cerebras-test-key", fetch });

		expect(calls).toMatchObject([
			{ url: "https://api.cerebras.ai/v1/models", authorization: "Bearer cerebras-test-key" },
		]);
		expect(Object.fromEntries(models)).toMatchObject({
			"gemma-4-31b": { provider: "cerebras", api: "openai-completions", input: ["text", "image"] },
			"llama3.1-8b": { input: ["text"] },
			"new-unbundled-model": { contextWindow: 200_000, maxTokens: 32_000 },
			"invalid-context": { contextWindow: null, maxTokens: 32_000 },
			"invalid-output": { contextWindow: 200_000, maxTokens: null },
		});
	});
});
