import { describe, expect, test } from "bun:test";
import {
	modelsDevCatalogFallback,
	zenmuxModelManagerOptions,
} from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { discoverById, listFetch, restoreEnvAfterEach } from "./helpers/ucatalog2";

restoreEnvAfterEach("ZENMUX_API_KEY");

const price = (value: number) => [{ value, unit: "perMTokens", currency: "USD" }];

describe("zenmux provider support", () => {
	test("discovers models without an API key and sends no Authorization header", async () => {
		delete Bun.env.ZENMUX_API_KEY;
		const { fetch, calls } = listFetch([
			{
				id: "anthropic/claude-fable-5-free",
				owned_by: "anthropic",
				pricings: { prompt: price(0), completion: price(0) },
			},
		]);
		const models = await discoverById(zenmuxModelManagerOptions({ fetch }));
		expect(calls).toMatchObject([{ url: "https://zenmux.ai/api/v1/models", authorization: null }]);
		expect(models.get("anthropic/claude-fable-5-free")).toMatchObject({
			api: "anthropic-messages",
			baseUrl: "https://zenmux.ai/api/anthropic",
			cost: { input: 0 },
		});
	});

	test("the shared fallback list sends Anthropic models to the Messages endpoint", () => {
		const row = (id: string) => ({ id, name: id, tool_call: true, limit: { context: 200_000, output: 64_000 } });
		const rows = modelsDevCatalogFallback("zenmux")!.map(
			{
				zenmux: {
					models: Object.fromEntries(["anthropic/unknown-one", "openai/unknown-two"].map(id => [id, row(id)])),
				},
			},
			"zenmux",
		);
		expect(rows.map(({ id, api, baseUrl }) => ({ id, api, baseUrl }))).toEqual([
			{ id: "anthropic/unknown-one", api: "anthropic-messages", baseUrl: "https://zenmux.ai/api/anthropic" },
			{ id: "openai/unknown-two", api: "openai-completions", baseUrl: "https://zenmux.ai/api/v1" },
		]);
	});
});
