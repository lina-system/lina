/**
 * Memoized proxy-reference index over the full bundled model catalog.
 *
 * Lazy: decodes `../bundled-references.json` (generated from the full catalog
 * via `encodeModelCatalog` before pruning) only on the first call to
 * {@link getBundledModelReferenceIndex}, keeping module import and startup
 * memory flat. Consumers that need non-bundled reference data use the pure
 * builder directly ({@link buildModelReferenceIndex}).
 */
import referenceData from "../bundled-references.json" with { type: "json" };
import { getCatalogProvider, getCatalogProviders, openModelCatalog } from "../model-catalog-format";
import type { Api, Model } from "../types";
import { buildModelReferenceIndex, type ModelReferenceIndex } from "./reference";

let referenceIndex: ModelReferenceIndex | undefined;

/** Proxy-reference index over the full bundled catalog. */
export function getBundledModelReferenceIndex(): ModelReferenceIndex {
	if (referenceIndex) return referenceIndex;
	const catalog = openModelCatalog(referenceData);
	const models: Model<Api>[] = [];
	for (const provider of getCatalogProviders(catalog)) {
		const providerModels = getCatalogProvider(catalog, provider);
		if (!providerModels) continue;
		for (const id in providerModels) {
			if (!Object.hasOwn(providerModels, id)) continue;
			const model = providerModels[id];
			if (model) models.push(model);
		}
	}
	referenceIndex = buildModelReferenceIndex(models);
	return referenceIndex;
}
