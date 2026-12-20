import { afterEach, describe, expect, test } from "bun:test";
import { getEnvApiKey } from "@lina-agent-runtime/ai/env-api-key";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { getSupportedEfforts } from "@lina-agent-runtime/catalog/model-thinking";
import { ollamaCloudModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/ollama";
import { ollamaHost } from "./helpers/tcatalog2";

const originalApiKey = Bun.env.OLLAMA_CLOUD_API_KEY;

afterEach(() => {
	if (originalApiKey === undefined) delete Bun.env.OLLAMA_CLOUD_API_KEY;
	else Bun.env.OLLAMA_CLOUD_API_KEY = originalApiKey;
});

async function discover(
	ids: readonly (string | { name?: string; model?: string })[],
	show?: (model: string) => Record<string, unknown> | Response,
) {
	const host = ollamaHost(ids, show);
	const options = ollamaCloudModelManagerOptions({ apiKey: "cloud-test-key", fetch: host.fetch });
	return { host, options, models: (await options.fetchDynamicModels?.()) ?? [] };
}

describe("ollama-cloud provider support", () => {
	test("resolves OLLAMA_CLOUD_API_KEY from environment", () => {
		Bun.env.OLLAMA_CLOUD_API_KEY = "ollama-cloud-test-key";
		expect(getEnvApiKey("ollama-cloud")).toBe("ollama-cloud-test-key");
	});

	test("discovers ollama-cloud models from native cloud endpoints", async () => {
		const { host, options, models } = await discover(
			[{ name: "gpt-oss:120b" }, { model: "qwen3:32b", name: "Qwen 3 32B" }],
			model =>
				model === "gpt-oss:120b"
					? {
							capabilities: ["completion", "thinking", "vision"],
							model_info: { "gpt-oss.context_length": 262_144 },
						}
					: { capabilities: ["completion", "vision"] },
		);
		expect(options.providerId).toBe("ollama-cloud");
		expect(host.authorizations.every(header => header === "Bearer cloud-test-key")).toBe(true);
		expect(host.fetch).toHaveBeenCalledWith(
			"https://ollama.com/api/tags",
			expect.objectContaining({ method: "GET" }),
		);
		expect(models.find(model => model.id === "gpt-oss:120b")).toMatchObject({
			provider: "ollama-cloud",
			api: "ollama-chat",
			baseUrl: "https://ollama.com",
			reasoning: true,
			contextWindow: 262_144,
			input: ["text", "image"],
		});
		expect(models.find(model => model.id === "qwen3:32b")).toMatchObject({
			name: "Qwen 3 32B",
			input: ["text", "image"],
		});
	});

	test("applies rule-owned effort ladders to discovered thinking models", async () => {
		// `/api/show` reports only the boolean `thinking` capability, so discovery must not synthesize a tier
		// vocabulary that would shadow the KDL ladder and clamp DeepSeek V4's `max` to `high` (#8334).
		// `deepseek-v4.1-flash` and the dated tags are the ids Ollama Cloud actually serves.
		const ladders: Record<string, Effort[]> = {
			"deepseek-v4.1-flash": [Effort.Low, Effort.High, Effort.Max],
			"deepseek-v4-flash:0731": [Effort.Low, Effort.High, Effort.Max],
			"deepseek-v4-pro:0813": [Effort.Low, Effort.High, Effort.Max],
			"deepseek-v4-flash": [Effort.Low, Effort.High, Effort.Max],
			"glm-5.3": [Effort.Low, Effort.High, Effort.Max],
			// GLM-5.2 stays on Ollama Cloud's two-tier high/max scale.
			"glm-5.2": [Effort.High, Effort.Max],
		};
		const { models } = await discover(Object.keys(ladders), () => ({
			capabilities: ["completion", "thinking"],
			model_info: { "deepseek.context_length": 1_048_576 },
		}));
		// No ladder may advertise `minimal`: `/api/chat` rejects it (`invalid think value: "minimal"`).
		for (const model of models) expect(getSupportedEfforts(buildModel(model)), model.id).toEqual(ladders[model.id]);
		expect(buildModel(models.find(model => model.id === "glm-5.2")!).thinking).toEqual({
			mode: "effort",
			efforts: [Effort.High, Effort.Max],
		});
	});

	test("tolerates individual /api/show failures during model discovery", async () => {
		const { models } = await discover(["model-a", "model-b"], model => {
			if (model === "model-b") throw new Error("network error");
			return { capabilities: ["completion"] };
		});
		expect(models.map(model => model.id).sort()).toEqual(["model-a", "model-b"]);
		expect(models.find(model => model.id === "model-b")?.input).toEqual(["text"]);
	});

	test("falls back to bundled metadata when /api/show metadata is unavailable", async () => {
		const { models } = await discover(["gpt-oss:120b"], () => new Response(null, { status: 500 }));
		const model = models.find(candidate => candidate.id === "gpt-oss:120b");
		expect(model).toMatchObject({ api: "ollama-chat", provider: "ollama-cloud", reasoning: true });
		expect(model?.contextWindow).toBeGreaterThan(0);
		expect(model?.maxTokens).toBeGreaterThan(0);
	});
});
