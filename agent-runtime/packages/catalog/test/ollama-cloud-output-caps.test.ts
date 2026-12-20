import { expect, test } from "bun:test";
import { ollamaCloudModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/ollama";
import { ollamaHost } from "./helpers/tcatalog2";

test.each([
	// No unsafe cross-provider maxTokens inheritance.
	["kimi-k2.5", undefined, 128_000, 8_192],
	// Ollama Cloud rejects output budgets above 65536, so a 1M window must not surface as max output (#7266).
	["deepseek-v4-flash:0731", { "deepseek.context_length": 1_048_576 }, 1_048_576, 65_536],
	// A capped model whose window is below the ceiling caps by the window.
	["deepseek-v4-flash:mini", { "deepseek.context_length": 32_768 }, 32_768, 32_768],
	["deepseek-v4-flash", { "deepseek4.context_length": 1_048_576 }, 1_048_576, 65_536],
])(
	"ollama-cloud discovery of %s resolves its window and output cap",
	async (id, modelInfo, contextWindow, maxTokens) => {
		const host = ollamaHost([id], () => ({ capabilities: ["completion"], model_info: modelInfo }));
		const models = await ollamaCloudModelManagerOptions({
			apiKey: "cloud-test-key",
			fetch: host.fetch,
		}).fetchDynamicModels?.();
		expect(models?.find(model => model.id === id)).toMatchObject({
			provider: "ollama-cloud",
			contextWindow,
			maxTokens,
			// Discovered cloud rows always omit max output tokens.
			omitMaxOutputTokens: true,
		});
	},
);
