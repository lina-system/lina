import { describe, expect, test } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { toModelSpec } from "@lina-agent-runtime/catalog/provider-models/bundled-references";
import { simpleCompatModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { applyGeneratedModelPolicies } from "../scripts/generated-policies";
import { fixtureModel } from "./helpers/ucatalog1";

const provider = "deepinfra";
const baseUrl = "https://api.deepinfra.com/v1/openai";
const flashId = "deepseek-v4.1-flash-fast";

describe("CoralBricks built-in provider", () => {
	test("keeps live effort ladders through the generator's thinking re-bake", async () => {
		// A discovered row whose advertised ladder is the whole truth, as discovery marks it.
		const live = fixtureModel("glm-5.3-fast", "openai-completions", provider, {
			baseUrl,
			thinking: {
				mode: "effort",
				efforts: [Effort.Low, Effort.High],
				defaultLevel: Effort.High,
				requiresEffort: true,
			},
			compat: { trustExplicitThinkingOnly: true },
		});
		const specs = [toModelSpec(buildModel(live))];
		applyGeneratedModelPolicies(specs);
		expect(specs[0]?.thinking).toMatchObject({
			efforts: [Effort.Low, Effort.High],
			defaultLevel: Effort.High,
			requiresEffort: true,
		});
	});

	test("gates discovery on credentials because /v1/models is key-protected", () => {
		expect(simpleCompatModelManagerOptions("together", {}).fetchDynamicModels).toBeUndefined();
	});

	test("keeps live modality removal and zero prices authoritative through the production manager merge", async () => {
		const base = fixtureModel(flashId, "openai-completions", provider, {
			baseUrl,
			input: ["text", "image"],
			cost: { input: 0.3, output: 1.2, cacheRead: 0, cacheWrite: 0.09 },
		});
		const live = { ...base, input: ["text" as const], cost: { ...base.cost, cacheWrite: 0 } };
		const { models } = await resolveProviderModels(
			{
				providerId: provider,
				staticModels: [base],
				dynamicModelsAuthoritative: true,
				dynamicInputAuthoritative: true,
				dynamicCostAuthoritative: true,
				fetchDynamicModels: async () => [live],
				cacheDbPath: ":memory:",
			},
			"online",
		);
		const model = models.find(item => item.id === flashId);
		expect(model?.input).toEqual(["text"]);
		expect(model?.cost).toMatchObject({ input: 0.3, output: 1.2, cacheRead: 0, cacheWrite: 0 });
	});
});
