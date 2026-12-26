import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import {
	BUNDLED_CATALOG_KEEP,
	buildGeneratedCatalogFiles,
	isAuthoritativeCatalogBatch,
	mergeReferenceCatalog,
	pruneBundledCatalogModels,
	readCatalogFile,
	selectMinimalReferenceCatalog,
	selectReplacedReferenceProviders,
	writeGeneratedCatalogFiles,
} from "../scripts/generate-models";
import { getCatalogProvider, getCatalogProviders, openModelCatalog } from "../src/model-catalog-format";
import { toModelSpec } from "../src/provider-models/bundled-references";
import type { Api, Model } from "../src/types";

const packageRoot = path.join(import.meta.dir, "..");
const modelsPath = path.join(packageRoot, "src/models.json");
const referencesPath = path.join(packageRoot, "src/bundled-references.json");

describe("generate-models offline idempotence and pruning", () => {
	test("rewrites committed src/models.json and src/bundled-references.json byte-for-byte with nothing fetched", async () => {
		const committedModelsBytes = await Bun.file(modelsPath).text();
		const committedReferencesBytes = await Bun.file(referencesPath).text();
		const committedModels = await readCatalogFile(modelsPath);
		const committedReferences = await readCatalogFile(referencesPath);

		const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "lina-gen-idempotent-"));
		try {
			await writeGeneratedCatalogFiles(tempDir, {
				models: committedModels,
				previousReferences: committedReferences,
				replacedReferenceProviders: new Set(),
			});

			const nextModelsBytes = await Bun.file(path.join(tempDir, "src/models.json")).text();
			const nextReferencesBytes = await Bun.file(path.join(tempDir, "src/bundled-references.json")).text();
			expect(nextModelsBytes).toBe(committedModelsBytes);
			expect(nextReferencesBytes).toBe(committedReferencesBytes);
		} finally {
			fs.rmSync(tempDir, { recursive: true, force: true });
		}
	});

	test("pruneBundledCatalogModels keeps only BUNDLED_CATALOG_KEEP providers and model IDs", async () => {
		const committedModels = await readCatalogFile(modelsPath);
		const deepseekFirst = Object.values(committedModels.deepseek!)[0]!;
		const syntheticExtra: Model<Api> = { ...deepseekFirst, id: "unlisted-model-id" };
		const input = {
			...committedModels,
			deepseek: { ...committedModels.deepseek!, "unlisted-model-id": syntheticExtra },
			"unlisted-provider": { "some-model": { ...deepseekFirst, provider: "unlisted-provider", id: "some-model" } },
			anthropic: {
				...committedModels.anthropic!,
				"claude-unlisted": { ...deepseekFirst, provider: "anthropic", id: "claude-unlisted" },
			},
		};

		const pruned = pruneBundledCatalogModels(input);
		expect(BUNDLED_CATALOG_KEEP.deepseek).toBe(true);
		expect(pruned.deepseek?.["unlisted-model-id"]).toBeDefined();
		expect(pruned["unlisted-provider"]).toBeUndefined();
		expect(pruned.anthropic?.["claude-unlisted"]).toBeUndefined();
		expect(Object.keys(pruned).sort()).toEqual(Object.keys(BUNDLED_CATALOG_KEEP).sort());
	});

	test("freshly fetched providers update reference rows while unfetched providers carry forward", async () => {
		const committedModels = await readCatalogFile(modelsPath);
		const committedReferences = await readCatalogFile(referencesPath);

		const unfetchedProvider = "abliteration";
		expect(committedReferences[unfetchedProvider]).toBeDefined();
		expect(committedModels[unfetchedProvider]).toBeUndefined();

		const fetchedProvider = "fireworks";
		const existingRow = Object.values(committedReferences[fetchedProvider]!)[0]!;
		const updatedRow: Model<Api> = { ...existingRow, contextWindow: (existingRow.contextWindow ?? 0) + 4096 };
		const generatedModels = {
			...committedModels,
			[fetchedProvider]: { [updatedRow.id]: updatedRow },
		};

		const merged = mergeReferenceCatalog(generatedModels, committedReferences, new Set([fetchedProvider]));
		expect(merged[unfetchedProvider]).toEqual(committedReferences[unfetchedProvider]);
		expect(merged[fetchedProvider]?.[updatedRow.id]?.contextWindow).toBe(updatedRow.contextWindow);

		const built = buildGeneratedCatalogFiles({
			models: generatedModels,
			previousReferences: committedReferences,
			replacedReferenceProviders: new Set([fetchedProvider]),
		});
		const nextRefs = openModelCatalog(JSON.parse(built.referencesJson));
		expect(getCatalogProviders(nextRefs)).toContain(unfetchedProvider);
		expect(getCatalogProvider(nextRefs, unfetchedProvider)).toEqual(committedReferences[unfetchedProvider]);
		expect(getCatalogProvider(nextRefs, fetchedProvider)?.[updatedRow.id]?.contextWindow).toBe(
			updatedRow.contextWindow,
		);

		// Re-selecting over the encoded output stays stable.
		const nextRefObj: Record<string, Record<string, Model<Api>>> = {};
		for (const p of getCatalogProviders(nextRefs)) nextRefObj[p] = getCatalogProvider(nextRefs, p)!;
		expect(Object.keys(selectMinimalReferenceCatalog(nextRefObj)).sort()).toEqual(getCatalogProviders(nextRefs));
	});

	test("single-provider run preserves bundled references when fetch fails or is non-authoritative", async () => {
		const committedModels = await readCatalogFile(modelsPath);
		const committedReferences = await readCatalogFile(referencesPath);

		// Failed authoritative catalog fetch (openrouter): pruned models.json fills generatedModels.
		const failedOpenRouter = selectReplacedReferenceProviders({
			selectedProvider: "openrouter",
			modelsDevModels: [],
			catalogProviderModelBatches: [
				{
					descriptor: { providerId: "openrouter", dynamicModelsAuthoritative: true },
					models: [],
					succeeded: false,
				},
			],
			authoritativeSpecialDiscoveryProviders: new Set(),
			kimiCodeGlobalDiscovered: false,
			generatedModels: committedModels,
			previousReferences: committedReferences,
		});
		expect(failedOpenRouter.size).toBe(0);
		const builtOpenRouter = buildGeneratedCatalogFiles({
			models: committedModels,
			previousReferences: committedReferences,
			replacedReferenceProviders: failedOpenRouter,
		});
		const nextOpenRouterRefs = openModelCatalog(JSON.parse(builtOpenRouter.referencesJson));
		expect(getCatalogProvider(nextOpenRouterRefs, "openrouter")).toEqual(committedReferences.openrouter);

		// Failed models.dev fetch for a non-authoritative catalog provider (fireworks) and partial live fetch.
		const failedFireworks = selectReplacedReferenceProviders({
			selectedProvider: "fireworks",
			modelsDevModels: [],
			catalogProviderModelBatches: [
				{
					descriptor: { providerId: "fireworks", dynamicModelsAuthoritative: undefined },
					models: [],
					succeeded: false,
				},
			],
			authoritativeSpecialDiscoveryProviders: new Set(),
			kimiCodeGlobalDiscovered: false,
			generatedModels: committedModels,
			previousReferences: committedReferences,
		});
		expect(failedFireworks.size).toBe(0);

		const sampleFireworks = toModelSpec(Object.values(committedModels.fireworks!)[0]!);
		const nonAuthFireworks = selectReplacedReferenceProviders({
			selectedProvider: "fireworks",
			modelsDevModels: [],
			catalogProviderModelBatches: [
				{
					descriptor: { providerId: "fireworks", dynamicModelsAuthoritative: undefined },
					models: [sampleFireworks],
					succeeded: true,
				},
			],
			authoritativeSpecialDiscoveryProviders: new Set(),
			kimiCodeGlobalDiscovered: false,
			generatedModels: committedModels,
			previousReferences: committedReferences,
		});
		expect(nonAuthFireworks.size).toBe(0);

		// models.dev-only provider (cerebras) and credential-scoped provider (devin) with empty modelsDev.
		expect(
			selectReplacedReferenceProviders({
				selectedProvider: "cerebras",
				modelsDevModels: [],
				catalogProviderModelBatches: [],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}).size,
		).toBe(0);
		expect(
			selectReplacedReferenceProviders({
				selectedProvider: "devin",
				modelsDevModels: [],
				catalogProviderModelBatches: [],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}).size,
		).toBe(0);

		// Live authoritative fetch with non-empty rows DOES replace selectedProvider, and live models.dev does too.
		const sampleOpenRouter = toModelSpec(Object.values(committedModels.openrouter!)[0]!);
		expect([
			...selectReplacedReferenceProviders({
				selectedProvider: "openrouter",
				modelsDevModels: [],
				catalogProviderModelBatches: [
					{
						descriptor: { providerId: "openrouter", dynamicModelsAuthoritative: true },
						models: [sampleOpenRouter],
						succeeded: true,
					},
				],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}),
		]).toEqual(["openrouter"]);

		const sampleCerebras = toModelSpec(Object.values(committedModels.cerebras!)[0]!);
		expect([
			...selectReplacedReferenceProviders({
				selectedProvider: "cerebras",
				modelsDevModels: [sampleCerebras],
				catalogProviderModelBatches: [],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}),
		]).toEqual(["cerebras"]);

		// Static-seed-complete providers without authored KDL seeds (yolo-auto, coralbricks) keep committed references.
		expect(
			selectReplacedReferenceProviders({
				selectedProvider: "yolo-auto",
				modelsDevModels: [],
				catalogProviderModelBatches: [],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}).size,
		).toBe(0);
		expect(
			selectReplacedReferenceProviders({
				selectedProvider: "coralbricks",
				modelsDevModels: [],
				catalogProviderModelBatches: [],
				authoritativeSpecialDiscoveryProviders: new Set(),
				kimiCodeGlobalDiscovered: false,
				generatedModels: committedModels,
				previousReferences: committedReferences,
			}).size,
		).toBe(0);
	});

	test("full run ignores empty 200 discovery except alibaba-token-plan and removes retired providers from both files", async () => {
		const committedModels = await readCatalogFile(modelsPath);
		const committedReferences = await readCatalogFile(referencesPath);

		const batches = [
			{ descriptor: { providerId: "synthetic", dynamicModelsAuthoritative: true }, models: [], succeeded: true },
			{ descriptor: { providerId: "umans", dynamicModelsAuthoritative: true }, models: [], succeeded: true },
			{ descriptor: { providerId: "kimi-code", dynamicModelsAuthoritative: true }, models: [], succeeded: true },
			{
				descriptor: { providerId: "kimi-code-global", dynamicModelsAuthoritative: true },
				models: [],
				succeeded: true,
			},
			{
				descriptor: { providerId: "alibaba-token-plan", dynamicModelsAuthoritative: true },
				models: [],
				succeeded: true,
			},
		];
		for (const batch of batches) {
			expect(isAuthoritativeCatalogBatch(batch)).toBe(batch.descriptor.providerId === "alibaba-token-plan");
		}
		expect(
			isAuthoritativeCatalogBatch({
				descriptor: { providerId: "alibaba-token-plan", dynamicModelsAuthoritative: true },
				models: [],
				succeeded: false,
			}),
		).toBe(false);

		const replaced = selectReplacedReferenceProviders({
			modelsDevModels: [],
			catalogProviderModelBatches: batches,
			authoritativeSpecialDiscoveryProviders: new Set(),
			kimiCodeGlobalDiscovered: false,
			generatedModels: committedModels,
			previousReferences: committedReferences,
		});
		expect(replaced.has("synthetic")).toBe(false);
		expect(replaced.has("umans")).toBe(false);
		expect(replaced.has("kimi-code")).toBe(false);
		expect(replaced.has("kimi-code-global")).toBe(false);
		expect(replaced.has("alibaba-token-plan")).toBe(true);

		const sampleRow = Object.values(committedModels.deepseek!)[0]!;
		const atpRef: Model<Api> = { ...sampleRow, provider: "alibaba-token-plan", id: "qwen3.8-max" };
		const retiredRow: Model<Api> = { ...sampleRow, provider: "wandb", id: "retired-model" };
		const modelsWithRetired: Record<string, Record<string, Model<Api>>> = {
			...committedModels,
			wandb: { "retired-model": retiredRow },
		};
		delete modelsWithRetired["alibaba-token-plan"];
		const refsWithAtpAndRetired = {
			...committedReferences,
			"alibaba-token-plan": { "qwen3.8-max": atpRef },
			wandb: { "retired-model": retiredRow },
		};

		const built = buildGeneratedCatalogFiles({
			models: modelsWithRetired,
			previousReferences: refsWithAtpAndRetired,
			replacedReferenceProviders: replaced,
		});
		const nextModels = openModelCatalog(JSON.parse(built.modelsJson));
		const nextRefs = openModelCatalog(JSON.parse(built.referencesJson));

		// Empty-200 non-alibaba-token-plan providers retain all committed reference rows.
		expect(getCatalogProvider(nextRefs, "synthetic")).toEqual(committedReferences.synthetic);
		expect(getCatalogProvider(nextRefs, "umans")).toEqual(committedReferences.umans);
		expect(getCatalogProvider(nextRefs, "kimi-code")).toEqual(committedReferences["kimi-code"]);
		// alibaba-token-plan empty-200 exception replaces/removes its reference rows.
		expect(getCatalogProvider(nextRefs, "alibaba-token-plan")).toBeUndefined();
		// Retired provider is removed from both files even when not listed in replacedReferenceProviders.
		expect(getCatalogProvider(nextModels, "wandb")).toBeUndefined();
		expect(getCatalogProvider(nextRefs, "wandb")).toBeUndefined();

		// Single-provider retired run also selects the retired provider for removal from both files.
		const retiredSelected = selectReplacedReferenceProviders({
			selectedProvider: "wandb",
			modelsDevModels: [],
			catalogProviderModelBatches: [],
			authoritativeSpecialDiscoveryProviders: new Set(),
			kimiCodeGlobalDiscovered: false,
			generatedModels: modelsWithRetired,
			previousReferences: refsWithAtpAndRetired,
		});
		expect([...retiredSelected]).toEqual(["wandb"]);
		const retiredBuilt = buildGeneratedCatalogFiles({
			models: modelsWithRetired,
			previousReferences: refsWithAtpAndRetired,
			replacedReferenceProviders: retiredSelected,
		});
		expect(getCatalogProvider(openModelCatalog(JSON.parse(retiredBuilt.modelsJson)), "wandb")).toBeUndefined();
		expect(getCatalogProvider(openModelCatalog(JSON.parse(retiredBuilt.referencesJson)), "wandb")).toBeUndefined();
	});
});
