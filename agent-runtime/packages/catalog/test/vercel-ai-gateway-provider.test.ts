import { describe, expect, test } from "bun:test";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { jsonFetch } from "./helpers/ucatalog2";

describe("Vercel AI Gateway provider", () => {
	test("discovers public models after an expired stored bearer is rejected", async () => {
		const { fetch, calls } = jsonFetch((_url, init) =>
			new Headers(init?.headers).has("Authorization")
				? new Response("invalid key", { status: 401 })
				: { data: [{ id: "google/gemini-4-neon", tags: ["tool-use"] }] },
		);
		const models = await fetchOpenAICompatibleModels({
			api: "openai-completions",
			provider: "kilo",
			baseUrl: "https://gateway.example/v1",
			apiKey: "revoked",
			retryWithoutApiKeyOnUnauthorized: true,
			fetch,
		});
		expect(models?.map(model => model.id)).toEqual(["google/gemini-4-neon"]);
		expect(calls.map(call => call.authorization)).toEqual(["Bearer revoked", null]);
	});
});
