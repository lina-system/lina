import { describe, expect, test } from "bun:test";
import { getBundledModel, getBundledModels } from "@lina-agent-runtime/catalog/models";
import { resolveModelCacheProviderId } from "@lina-agent-runtime/catalog/provider-models/cache-provider-id";
import {
	DEFAULT_MODEL_PER_PROVIDER,
	PROVIDER_DESCRIPTORS,
} from "@lina-agent-runtime/catalog/provider-models/descriptors";

// Providers whose default model was already absent from the upstream bundled models.json.
const UPSTREAM_ABSENT_DEFAULTS = new Set(["openai-codex"]);

describe("provider settings and default-model parity regression", () => {
	test("restores original DEFAULT_MODEL_PER_PROVIDER entries for kilo, together, and yolo-auto", () => {
		expect(DEFAULT_MODEL_PER_PROVIDER.kilo).toBe("anthropic/claude-opus-5");
		expect(DEFAULT_MODEL_PER_PROVIDER.together).toBe("moonshotai/Kimi-K2.7-Code");
		expect(DEFAULT_MODEL_PER_PROVIDER["yolo-auto"]).toBe("qwen3.8-27b");
	});

	test("every provider in DEFAULT_MODEL_PER_PROVIDER with bundled rows ships its default model", () => {
		const missing: string[] = [];
		for (const [provider, defaultId] of Object.entries(DEFAULT_MODEL_PER_PROVIDER)) {
			if (UPSTREAM_ABSENT_DEFAULTS.has(provider)) continue;
			if (getBundledModels(provider).length === 0) continue;
			if (!getBundledModel(provider, defaultId)) {
				missing.push(`${provider}/${defaultId}`);
			}
		}
		expect(missing).toEqual([]);
	});

	test("restores catalogDiscovery, allowUnauthenticated, and dynamicModelsAuthoritative on kept descriptors", () => {
		const byId = new Map(PROVIDER_DESCRIPTORS.map(d => [d.providerId, d]));

		expect(byId.get("cloudflare-ai-gateway")?.catalogDiscovery).toEqual({
			label: "Cloudflare AI Gateway",
			envVars: ["CLOUDFLARE_AI_GATEWAY_API_KEY"],
		});
		expect(byId.get("commandcode")?.allowUnauthenticated).toBe(true);
		expect(byId.get("commandcode")?.dynamicModelsAuthoritative).toBe(true);
		expect(byId.get("commandcode")?.catalogDiscovery).toEqual({
			label: "Command Code",
			allowUnauthenticated: true,
			envVars: ["COMMAND_CODE_API_KEY", "COMMANDCODE_API_KEY"],
		});
		expect(byId.get("factory-droid")?.allowUnauthenticated).toBe(true);
		expect(byId.get("factory-droid")?.dynamicModelsAuthoritative).toBe(true);
		expect(byId.get("kilo")?.catalogDiscovery).toEqual({
			label: "Kilo Gateway",
			allowUnauthenticated: true,
			envVars: ["KILO_API_KEY"],
		});
		expect(byId.get("meta")?.catalogDiscovery).toEqual({
			label: "Meta Model API",
			envVars: ["MODEL_API_KEY", "META_API_KEY"],
		});
		expect(byId.get("nanogpt")?.catalogDiscovery).toEqual({
			label: "NanoGPT",
			envVars: ["NANO_GPT_API_KEY"],
		});
		expect(byId.get("together")?.catalogDiscovery).toEqual({
			label: "Together",
			envVars: ["TOGETHER_API_KEY"],
		});
	});

	test("restores runtime model-manager option contracts for firepass, commandcode, and umans", async () => {
		const byId = new Map(PROVIDER_DESCRIPTORS.map(d => [d.providerId, d]));

		// Fire Pass fpk_* keys do not authorize /v1/models; bundled catalog is canonical.
		const firepassOpts = byId.get("firepass")!.createModelManagerOptions({ apiKey: "fpk_test" });
		expect(firepassOpts.fetchDynamicModels).toBeUndefined();

		// Command Code scopes cacheProviderId and marks dynamic models authoritative.
		const commandcodeOpts = byId.get("commandcode")!.createModelManagerOptions({ apiKey: "cc_test" });
		expect(commandcodeOpts.dynamicModelsAuthoritative).toBe(true);
		expect(commandcodeOpts.cacheProviderId).toBe(
			resolveModelCacheProviderId("commandcode", {
				apiKey: "cc_test",
				baseUrl: "https://api.commandcode.ai/provider/v1",
			}),
		);

		// Umans marks dynamic models authoritative, drops stale cached IDs, and fetches /models/info.
		const seenUrls: string[] = [];
		const umansOpts = byId.get("umans")!.createModelManagerOptions({
			apiKey: "um_test",
			fetch: async input => {
				seenUrls.push(String(input));
				return Response.json({
					"umans-kimi-k2.7": {
						display_name: "Kimi K2.7",
						capabilities: {
							reasoning: { supported: true, levels: ["low", "high", "max"], can_disable: false },
							supports_vision: true,
							context_window: 262144,
							recommended_max_tokens: 32768,
						},
					},
				});
			},
		});
		expect(umansOpts.dynamicModelsAuthoritative).toBe(true);
		expect(umansOpts.dropCachedModelIdsOnStaticMismatch).toEqual(["umans-glm-5.1", "umans-glm-5.2"]);
		const discovered = await umansOpts.fetchDynamicModels?.();
		expect(seenUrls).toEqual(["https://api.code.umans.ai/v1/models/info"]);
		expect(discovered).toHaveLength(1);
		expect(discovered?.[0]).toMatchObject({
			id: "umans-kimi-k2.7",
			api: "anthropic-messages",
			provider: "umans",
			input: ["text", "image"],
			contextWindow: 262144,
			maxTokens: 32768,
		});
	});
});
