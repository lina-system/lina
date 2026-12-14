import { describe, expect, it } from "bun:test";
import { getBundledModel } from "@lina-engine/catalog/models";

describe("GPT-6.3 Astra catalog entry", () => {
	it("bundles openai/gpt-6.3-astra with freeform patch support and uncached instructions", () => {
		const model = getBundledModel("openai", "gpt-6.3-astra");
		expect(model).toBeDefined();
		expect(model?.api).toBe("openai-responses");
		expect(model?.applyPatchToolType).toBe("freeform");
		expect(model?.compat.uncachedInstructions).toBe(true);
		expect(model?.cost.longContext?.inputThreshold).toBe(272_000);
	});
});
