import { describe, expect, test } from "bun:test";
import * as path from "node:path";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { jsonFetch, spec, withTempDir } from "./helpers/ucatalog2";

const CHAT = { supported_features: ["tools"], supported_endpoints: ["chat.completions"], input_modalities: ["text"] };
const provider = "kilo";
const baseUrl = "https://gateway.example/v1";
/** Bundled rows: discovery must prune the one the live roster no longer serves as a chat model. */
const roster = ["mercury-2", "mercury-3"].map(id => spec("openai-completions", provider, id, { baseUrl }));

describe("Inception model discovery", () => {
	test("removes unavailable models after discovery and preserves that roster during an outage", async () => {
		let unavailable = false;
		const { fetch } = jsonFetch(() =>
			unavailable
				? new Response(null, { status: 503 })
				: {
						data: [
							{ ...CHAT, id: "mercury-3" },
							{ id: "mercury-2", supported_endpoints: ["decisions"] },
						],
					},
		);
		await withTempDir(async dir => {
			const options = {
				providerId: provider,
				staticModels: roster,
				dynamicModelsAuthoritative: true,
				fetchDynamicModels: () =>
					fetchOpenAICompatibleModels({
						api: "openai-completions",
						provider,
						baseUrl,
						fetch,
						filterModel: ({ supported_endpoints }) =>
							Array.isArray(supported_endpoints) && supported_endpoints.includes("chat.completions"),
					}),
				cacheDbPath: path.join(dir, "models.db"),
			};
			for (const outage of [false, true]) {
				unavailable = outage;
				expect((await resolveProviderModels(options, "online")).models.map(model => model.id)).toEqual([
					"mercury-3",
				]);
			}
		});
	});
});
