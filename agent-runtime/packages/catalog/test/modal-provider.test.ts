import { describe, expect, test } from "bun:test";
import { simpleCompatModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";

const ENDPOINT = "https://acme--ep-app.modal.run";

describe("modal provider discovery", () => {
	test("skips discovery without a proxy token, even with a dedicated endpoint", () => {
		expect(simpleCompatModelManagerOptions("nvidia", { baseUrl: ENDPOINT }).fetchDynamicModels).toBeUndefined();
	});
});
