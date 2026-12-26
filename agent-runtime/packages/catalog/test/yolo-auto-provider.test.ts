import { describe, expect, test } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { createModelManager, type ModelManagerOptions } from "@lina-agent-runtime/catalog/model-manager";
import { toModelSpec } from "@lina-agent-runtime/catalog/provider-models/bundled-references";
import { simpleCompatModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { listFetch } from "./helpers/ucatalog2";

const FREE = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
// Documented on the bundled rows: flat-rate, and the documented surface rejects `store` and the developer role.
const FLAT_RATE_SURFACE = { cost: FREE, compat: { supportsStore: false, supportsDeveloperRole: false } };

/** An authoritative roster over the bundled Yolo-Auto rows and `rules/providers/yolo-auto.kdl`. */
function yoloAuto(data: unknown[]): ModelManagerOptions<"openai-completions"> {
	const provider = "yolo-auto";
	const { fetch } = listFetch(data);
	return {
		providerId: provider,
		dynamicModelsAuthoritative: true,
		cacheDbPath: ":memory:",
		fetchDynamicModels: () =>
			fetchOpenAICompatibleModels({
				api: "openai-completions",
				provider,
				baseUrl: "https://yolo-auto.com/v1",
				fetch,
			}),
	};
}

async function discover(data: unknown[]) {
	const { models } = await createModelManager(yoloAuto(data)).refresh("online");
	return new Map(models.map(model => [model.id, toModelSpec(model)]));
}

describe("Yolo-Auto provider discovery", () => {
	test("returns null on a rejected key and serves no dynamic models without one", async () => {
		const fetch = async () => new Response("Unauthorized", { status: 401 });
		expect(
			await simpleCompatModelManagerOptions("deepseek", { apiKey: "yolo-bogus", fetch }).fetchDynamicModels?.(),
		).toBeNull();
		expect(simpleCompatModelManagerOptions("deepseek").fetchDynamicModels).toBeUndefined();
	});

	test("discovers qwen3.8-27b and yolo at the documented 256K deployment cap", async () => {
		// Bare ids with no limits would otherwise resolve through the global index's largest (1M) window.
		const models = await discover([{ id: "qwen3.8-27b" }, { id: "yolo" }]);
		for (const id of ["qwen3.8-27b", "yolo"]) {
			const model = buildModel(models.get(id)!);
			expect(model).toMatchObject({
				contextWindow: 262144,
				maxTokens: 131072,
				identity: { class: "qwen", revision: "3.8.0" },
				compat: {
					...FLAT_RATE_SURFACE.compat,
					supportsReasoningEffort: true,
					thinkingFormat: "qwen-chat-template",
				},
			});
			// The opaque `yolo` alias carries the Qwen tokenizer or context accounting falls back to estimates.
			expect(model.tokenizer).toBe("qwen3");
		}
	});
});
