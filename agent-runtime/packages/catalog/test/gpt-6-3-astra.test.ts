import { describe, expect, it } from "bun:test";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import type { Model } from "@lina-agent-runtime/catalog/types";

describe("GPT-6.3 Astra catalog entry", () => {
	it("bundles openai/gpt-6.3-astra with freeform patch support and uncached instructions", () => {
		const raw = getBundledModel("openai", "gpt-6.3-astra");
		expect(raw).toBeDefined();
		if (!raw || raw.api !== "openai-responses") {
			throw new Error("Expected openai/gpt-6.3-astra to use openai-responses");
		}
		const model = raw as Model<"openai-responses">;
		expect(model.applyPatchToolType).toBe("freeform");
		expect(model.compat.uncachedInstructions).toBe(true);
		expect(model.cost.longContext?.inputThreshold).toBe(272_000);
	});
});
