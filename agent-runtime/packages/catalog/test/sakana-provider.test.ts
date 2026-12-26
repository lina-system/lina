import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { spec, withTempDir } from "./helpers/ucatalog2";

describe("Sakana AI provider support", () => {
	test("drops stale cached Fugu rows when bundled context metadata changes", async () => {
		const stale = spec("openai-responses", "sakana", "fugu", {
			baseUrl: "https://api.sakana.ai/v1",
			reasoning: true,
			contextWindow: 272_000,
		});
		await withTempDir(async dir => {
			const cacheDbPath = path.join(dir, "models.db");
			const seedCache = {
				providerId: "sakana",
				staticModels: [stale],
				fetchDynamicModels: async () => [stale],
				cacheDbPath,
			};
			await resolveProviderModels({ ...seedCache, dynamicModelsAuthoritative: true }, "online");

			const unavailable = {
				providerId: "sakana",
				dynamicModelsAuthoritative: true,
				dropCachedModelIdsOnStaticMismatch: ["fugu"],
				fetchDynamicModels: async () => null,
			};
			const offline = await resolveProviderModels(
				{ ...unavailable, staticModels: [{ ...stale, contextWindow: 1_000_000 }], cacheDbPath },
				"offline",
			);
			expect(offline.models.find(model => model.id === "fugu")?.contextWindow).toBe(1_000_000);
		});
	});
});
