import { describe, expect, it } from "bun:test";
import { convertMessages } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { AssistantMessage } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { type ModelManagerOptions, resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { getBundledModels } from "@lina-agent-runtime/catalog/models";
import { toModelSpec } from "@lina-agent-runtime/catalog/provider-models/bundled-references";
import type { Model } from "@lina-agent-runtime/catalog/types";
import { listFetch, spec } from "./helpers/ucatalog2";

const MIMO_V26_IDS = ["mimo-v2.6-flash", "mimo-v2.6-pro", "mimo-v2.6-pro-ultraspeed"];
const MIMO_V26_CONTRACT = {
	contextWindow: 1_048_576,
	maxTokens: 131_072,
	reasoning: true,
	thinking: { mode: "effort", efforts: ["minimal", "low", "medium", "high"] },
	input: ["text", "image"],
};
const regionUrl = (region: string) => `https://token-plan-${region}.xiaomimimo.com/v1`;

describe("Xiaomi Token Plan provider", () => {
	it("enriches bare MiMo V2.6 discovery rows and bundles every curated V2.6 model", async () => {
		const { fetch } = listFetch(MIMO_V26_IDS.map(id => ({ id, owned_by: "xiaomi" })));
		const opts: ModelManagerOptions<"openai-completions"> = {
			providerId: "xiaomi-token-plan-cn",
			dynamicModelsAuthoritative: true,
			cacheDbPath: ":memory:",
			fetchDynamicModels: () =>
				fetchOpenAICompatibleModels({
					api: "openai-completions",
					provider: "xiaomi-token-plan-cn",
					baseUrl: regionUrl("cn"),
					fetch,
				}),
		};
		const models = (await resolveProviderModels(opts, "online")).models.map(toModelSpec);

		expect(opts.providerId).toBe("xiaomi-token-plan-cn");
		expect(models.map(model => model.id)).toEqual(MIMO_V26_IDS);
		for (const discovered of models) {
			expect(buildModel(discovered)).toMatchObject({
				...MIMO_V26_CONTRACT,
				baseUrl: regionUrl("cn"),
				compat: { requiresReasoningContentForToolCalls: true },
			});
		}
		const bundled = getBundledModels("xiaomi-token-plan-cn");
		for (const id of MIMO_V26_IDS) expect(bundled.find(model => model.id === id)).toMatchObject(MIMO_V26_CONTRACT);
	});

	it("replays MiMo reasoning_content on Token Plan tool-call turns", () => {
		const model = buildModel(
			spec("openai-completions", "xiaomi-token-plan-sgp", "mimo-v2.5-pro", {
				baseUrl: regionUrl("sgp"),
				reasoning: true,
			}),
		) as Model<"openai-completions">;
		const reasoning = "I need to inspect the file before answering.";
		const message: AssistantMessage = {
			role: "assistant",
			content: [
				{ type: "thinking", thinking: reasoning, thinkingSignature: "reasoning_content" },
				{ type: "toolCall", id: "call_read", name: "read", arguments: { path: "README.md" } },
			],
			api: model.api,
			provider: model.provider,
			model: model.id,
			usage: {
				input: 0,
				output: 0,
				cacheRead: 0,
				cacheWrite: 0,
				totalTokens: 0,
				cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
			},
			stopReason: "toolUse",
			timestamp: 1_700_000_000_000,
		};
		expect(model.compat).toMatchObject({
			thinkingFormat: "zai",
			requiresReasoningContentForToolCalls: true,
			allowsSyntheticReasoningContentForToolCalls: false,
		});
		const assistant = convertMessages(model, { messages: [message] }, model.compat).find(m => m.role === "assistant");
		expect(assistant).toMatchObject({ reasoning_content: reasoning });
	});
});
