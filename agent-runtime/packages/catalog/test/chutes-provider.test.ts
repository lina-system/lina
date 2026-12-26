import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { createModelManager } from "@lina-agent-runtime/catalog/model-manager";
import { getBundledModels } from "@lina-agent-runtime/catalog/models";
import { listFetch, withTempDir } from "./helpers/ucatalog2";

describe("Chutes provider discovery", () => {
	test("a live row drops bundled reasoning and vision, fresh and from cache", async () => {
		const provider = "openrouter";
		const bundled = getBundledModels(provider).find(
			model => model.api === "openrouter" && model.reasoning && model.input.includes("image"),
		)!;
		expect(bundled.thinking).toBeDefined();
		const { fetch } = listFetch([{ id: bundled.id, reasoning: false }]);
		await withTempDir(async dir => {
			const { api, baseUrl } = bundled;
			const options = {
				providerId: provider,
				dynamicModelsAuthoritative: true,
				dynamicReasoningAuthoritative: true,
				dynamicInputAuthoritative: true,
				fetchDynamicModels: () => fetchOpenAICompatibleModels({ api, provider, baseUrl, apiKey: "k", fetch }),
				cacheDbPath: path.join(dir, "models.db"),
			};
			for (const strategy of ["online", "offline"] as const) {
				const { models } = await createModelManager(options).refresh(strategy);
				const model = models.find(entry => entry.id === bundled.id);
				expect(model).toMatchObject({ reasoning: false, input: ["text"] });
				expect(model?.thinking).toBeUndefined();
			}
		});
	});
});
