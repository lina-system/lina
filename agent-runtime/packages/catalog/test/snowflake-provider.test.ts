import { expect, test } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { spec } from "./helpers/ucatalog2";

// Claude ladders come from the lineage rules in rules/classes/anthropic.kdl:
// Opus 4.7+/Sonnet 5 accept xhigh and max; Opus 4.6 and Sonnet 4.6 reject xhigh.
test.each([
	["claude-opus-5-5", [Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max]],
	["claude-sonnet-5", [Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max]],
	["claude-opus-4-6", [Effort.Low, Effort.Medium, Effort.High, Effort.Max]],
	["claude-sonnet-4-6", [Effort.Low, Effort.Medium, Effort.High]],
])("%s resolves the effort ladder Cortex accepts", (id, efforts) => {
	expect(buildModel(spec("anthropic-messages", "anthropic", id, { reasoning: true })).thinking?.efforts).toEqual(
		efforts,
	);
});

test("a GPT-5.2+ row keeps the OpenAI lineage ladder instead of the pre-5.2 restatement", () => {
	const gpt51 = spec("openai-completions", "openrouter", "openai-gpt-5.1", { reasoning: true });
	expect(buildModel({ ...gpt51, id: "openai-gpt-5.2" }).thinking?.efforts).toEqual([
		Effort.Low,
		Effort.Medium,
		Effort.High,
		Effort.XHigh,
	]);
});
