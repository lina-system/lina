import { describe, expect, test } from "bun:test";
import { zenmuxModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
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
});
