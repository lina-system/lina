import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { fixtureModel, withTempDir } from "./helpers/ucatalog1";
import { listFetch } from "./helpers/ucatalog2";

/** Kilo restates no ladder for these ids, so the model-line rules in `rules/classes/` decide. */
const provider = "kilo";
const baseUrl = "https://api.kilo.ai/api/gateway";
const glmIds = ["zai-org/GLM-5.3", "zai-org/GLM-5.3-Flash"];
const fullLadder = [Effort.Low, Effort.High, Effort.Max];

async function discover(id: string) {
	const { fetch } = listFetch([{ id, object: "model", reasoning: true }]);
	return { models: await fetchOpenAICompatibleModels({ api: "openai-completions", provider, baseUrl, fetch }) };
}

describe("Baseten provider discovery", () => {
	const cases: { id: string; efforts: readonly Effort[]; defaultLevel?: Effort }[] = [
		{ id: "moonshotai/Kimi-K3", efforts: fullLadder, defaultLevel: Effort.Max },
		{ id: "deepseek-ai/DeepSeek-V4-Flash-0731", efforts: fullLadder },
		{ id: "deepseek-ai/DeepSeek-V4.1-Flash", efforts: fullLadder },
		...glmIds.map(id => ({ id, efforts: fullLadder, defaultLevel: Effort.Max })),
	];
	test.each(cases)(
		"uses the model-specific reasoning ladder for $id (including V4 Flash, #11907)",
		async ({ id, efforts, defaultLevel }) => {
			const { models } = await discover(id);
			const model = models?.[0];
			if (!model) throw new Error(`${id} was not discovered`);
			expect(model.reasoning).toBe(true);
			expect(buildModel(model).thinking).toMatchObject({
				mode: "effort",
				efforts,
				...(defaultLevel && { defaultLevel }),
			});
		},
	);

	test("invalidates cached GLM-5.3 reasoning metadata on upgrade", async () => {
		await withTempDir(async dir => {
			const options = {
				providerId: provider,
				staticModels: [],
				dynamicModelsAuthoritative: true,
				dropCachedModelIdsOnStaticMismatch: glmIds,
				cacheDbPath: path.join(dir, "models.db"),
			};
			const models = glmIds.map(id => fixtureModel(id, "openai-completions", provider, { baseUrl }));
			await resolveProviderModels(
				{
					...options,
					dropCachedModelIdsOnStaticMismatch: undefined,
					fetchDynamicModels: async () => models.map(model => ({ ...model, reasoning: false })),
				},
				"online",
			);
			let fetches = 0;
			const upgraded = await resolveProviderModels(
				{
					...options,
					fetchDynamicModels: async () => {
						fetches++;
						return models;
					},
				},
				"online-if-uncached",
			);
			expect(fetches).toBe(1);
			for (const id of glmIds) {
				const model = upgraded.models.find(candidate => candidate.id === id);
				expect(model?.reasoning).toBe(true);
				expect(model?.thinking).toEqual({
					mode: "effort",
					efforts: fullLadder,
					defaultLevel: Effort.Max,
					requiresEffort: true,
				});
			}
		});
	});
});
