import { describe, expect, test } from "bun:test";
import { museCodeModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";

describe("Abliteration provider support", () => {
	// Muse Code is the seeded, key-gated, authoritative Responses manager that stays.
	test("falls back to bundled seed without a key", () => {
		const options = museCodeModelManagerOptions({ fetch: async () => new Response(null, { status: 503 }) });
		expect(options.fetchDynamicModels).toBeUndefined();
		expect(options.dynamicModelsAuthoritative).toBe(true);
	});
});
