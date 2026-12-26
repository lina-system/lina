import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { museCodeModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { listFetch, withTempDir } from "./helpers/ucatalog2";

// Muse Code is an authoritative manager whose cache namespace is scoped to the credential.
const BASE_URL = "https://api.meta.ai/v1";
const HAIKU = { id: "anthropic/claude-haiku-4.5" };
const MISTRAL = { id: "mistralai/mistral-medium-3" };

describe("Otari discovery", () => {
	test("a second workspace key never reads the first workspace's cached roster", async () => {
		await withTempDir(async dir => {
			const cacheDbPath = path.join(dir, "shared.db");
			const a = await resolveProviderModels(
				{ ...museCodeModelManagerOptions({ apiKey: "key-a", fetch: listFetch([HAIKU]).fetch }), cacheDbPath },
				"online",
			);
			expect(a.models.map(model => model.id)).toEqual([HAIKU.id]);

			// Within A's TTL, B's normal startup must still fetch its own roster.
			const { fetch, calls } = listFetch([{ id: MISTRAL.id }]);
			const b = await resolveProviderModels(
				{ ...museCodeModelManagerOptions({ apiKey: "key-b", fetch }), cacheDbPath },
				"online-if-uncached",
			);
			expect(calls).toMatchObject([{ url: `${BASE_URL}/models`, authorization: "Bearer key-b" }]);
			expect(b.models.map(model => model.id)).toEqual([MISTRAL.id]);
		});
	});
});
