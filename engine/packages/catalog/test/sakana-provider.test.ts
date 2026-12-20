import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { getEnvApiKey } from "@lina-agent-runtime/ai/env-api-key";
import { getOAuthProviders } from "@lina-agent-runtime/ai/registry/oauth";
import { seedModels } from "@lina-agent-runtime/catalog/compat/providers";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { getBundledModels } from "@lina-agent-runtime/catalog/models";
import {
	DEFAULT_MODEL_PER_PROVIDER,
	PROVIDER_DESCRIPTORS,
} from "@lina-agent-runtime/catalog/provider-models/descriptors";
import { sakanaModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { listFetch, restoreEnvAfterEach, spec, withTempDir } from "./helpers/ucatalog2";

restoreEnvAfterEach("SAKANA_API_KEY", "FUGU_API_KEY", "SAKANA_BASE_URL", "FUGU_BASE_URL");

const FUGU_IDS = ["fugu", "fugu-ultra", "fugu-ultra-20260615"];
const FUGU_SURFACE = { reasoning: true, compat: { includeEncryptedReasoning: false } };

describe("Sakana AI provider support", () => {
	test("discovers models with the FUGU_BASE_URL alias and curated Fugu metadata", async () => {
		delete Bun.env.SAKANA_BASE_URL;
		Bun.env.FUGU_BASE_URL = "https://gateway.sakana.test";
		const { fetch, calls } = listFetch([{ id: "fugu" }, { id: "fugu-ultra" }, { id: "fugu-next" }]);
		const options = sakanaModelManagerOptions({ apiKey: "sakana-key", fetch });
		expect(options.dynamicModelsAuthoritative).toBe(true);
		const models = await options.fetchDynamicModels?.();

		expect(calls).toMatchObject([
			{ url: "https://gateway.sakana.test/v1/models", authorization: "Bearer sakana-key" },
		]);
		expect(models?.map(model => model.id)).toEqual(["fugu", "fugu-next", "fugu-ultra"]);
		const next = models?.find(model => model.id === "fugu-next");
		expect(next).toMatchObject({ ...FUGU_SURFACE, thinking: { efforts: [Effort.High, Effort.Max] } });
		expect(next?.thinking?.effortMap).toBeUndefined();
	});

	test("prefers explicit model-manager base URL over environment aliases", async () => {
		Bun.env.SAKANA_BASE_URL = "https://env.sakana.test";
		const { fetch, calls } = listFetch([{ id: "fugu" }]);
		await sakanaModelManagerOptions({
			apiKey: "k",
			baseUrl: "https://config.sakana.test/api",
			fetch,
		}).fetchDynamicModels?.();
		expect(calls[0]?.url).toBe("https://config.sakana.test/api/v1/models");
	});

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

			const unavailable = sakanaModelManagerOptions({
				apiKey: "k",
				fetch: async () => new Response(null, { status: 503 }),
			});
			const offline = await resolveProviderModels(
				{ ...unavailable, staticModels: [{ ...stale, contextWindow: 1_000_000 }], cacheDbPath },
				"offline",
			);
			expect(offline.models.find(model => model.id === "fugu")?.contextWindow).toBe(1_000_000);
		});
	});
});
