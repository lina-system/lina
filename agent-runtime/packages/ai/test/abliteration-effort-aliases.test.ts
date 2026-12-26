import { describe, expect, test } from "bun:test";
import { buildParams } from "@lina-agent-runtime/ai/providers/openai-responses";
import type { Context, Model } from "@lina-agent-runtime/ai/types";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import type { ThinkingConfig } from "@lina-agent-runtime/catalog/types";
import { modelFixture, userContext } from "./helpers/uai9";

const context: Context = userContext("hello");

function aliased(id: string, thinking: ThinkingConfig): Model<"openai-responses"> {
	return modelFixture({
		id,
		api: "openai-responses",
		provider: "custom",
		baseUrl: "https://gateway.example/v1",
		reasoning: true,
		thinking,
	});
}

function wireEffort(model: Model<"openai-responses">, reasoning: Effort) {
	return buildParams(model, context, { reasoning }, undefined).params.reasoning?.effort;
}

// The large models accept the full effort ladder but run fewer modes, rounding
// aliases up (medium → high, xhigh → max). The request must carry the
// documented mode, not a clamped lower neighbour.
describe("Abliteration Responses effort aliases", () => {
	test("Large V2 sends high for medium and max for xhigh", () => {
		const largeV2 = aliased("abliterated-model-large-v2", {
			mode: "effort",
			efforts: [Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max],
			effortMap: { medium: "high", xhigh: "max" },
			requiresEffort: true,
		});
		expect(wireEffort(largeV2, Effort.Medium)).toBe("high");
		expect(wireEffort(largeV2, Effort.XHigh)).toBe("max");
		expect(wireEffort(largeV2, Effort.Low)).toBe("low");
	});

	test("Large sends max for xhigh", () => {
		const large = aliased("abliterated-model-large", {
			mode: "effort",
			efforts: [Effort.High, Effort.XHigh, Effort.Max],
			effortMap: { xhigh: "max" },
		});
		expect(wireEffort(large, Effort.XHigh)).toBe("max");
		expect(wireEffort(large, Effort.High)).toBe("high");
	});
});
