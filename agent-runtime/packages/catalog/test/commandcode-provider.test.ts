import { afterEach, describe, expect, test, vi } from "bun:test";
import { getEnvApiKey } from "@lina-agent-runtime/ai/env-api-key";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { getBundledModels } from "@lina-agent-runtime/catalog/models";
import {
	DEFAULT_MODEL_PER_PROVIDER,
	PROVIDER_DESCRIPTORS,
} from "@lina-agent-runtime/catalog/provider-models/descriptors";
import { commandCodeModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import type { FetchImpl, Model } from "@lina-agent-runtime/catalog/types";
import { listFetch, spec } from "./helpers/ucatalog2";

const originalPrimaryKey = Bun.env.COMMAND_CODE_API_KEY;
const originalLegacyKey = Bun.env.COMMANDCODE_API_KEY;

afterEach(() => {
	if (originalPrimaryKey === undefined) delete Bun.env.COMMAND_CODE_API_KEY;
	else Bun.env.COMMAND_CODE_API_KEY = originalPrimaryKey;
	if (originalLegacyKey === undefined) delete Bun.env.COMMANDCODE_API_KEY;
	else Bun.env.COMMANDCODE_API_KEY = originalLegacyKey;
	vi.restoreAllMocks();
});

const servedIds = [
	"MiniMaxAI/MiniMax-M2.5",
	"MiniMaxAI/MiniMax-M2.7",
	"MiniMaxAI/MiniMax-M3",
	"Qwen/Qwen3.6-Max-Preview",
	"Qwen/Qwen3.6-Plus",
	"Qwen/Qwen3.7-Flash",
	"Qwen/Qwen3.7-Max",
	"Qwen/Qwen3.7-Plus",
	"Qwen/Qwen3.8-27B",
	"Qwen/Qwen3.8-Flash",
	"Qwen/Qwen3.8-Max",
	"Qwen/Qwen3.8-Max-0902",
	"Qwen/Qwen3.8-Omni-Flash",
	"claude-fable-5",
	"claude-fable-5-1",
	"claude-haiku-4-5-20251001",
	"claude-opus-4-7",
	"claude-opus-4-8",
	"claude-opus-5",
	"claude-opus-5-5",
	"claude-sonnet-4-6",
	"claude-sonnet-5",
	"claude-sonnet-5-5",
	"deepseek/deepseek-v4-flash",
	"deepseek/deepseek-v4-flash-fast",
	"deepseek/deepseek-v4-flash-vision-exp",
	"deepseek/deepseek-v4-pro",
	"deepseek/deepseek-v4.1-flash",
	"deepseek/deepseek-v4.1-flash-fast",
	"google/gemini-3.1-flash-lite",
	"google/gemini-3.5-flash",
	"google/gemini-3.5-flash-lite",
	"google/gemini-3.6-flash",
	"google/gemini-3.7-flash",
	"google/gemini-3.8-flash",
	"gpt-5.3-codex",
	"gpt-5.4",
	"gpt-5.4-mini",
	"gpt-5.5",
	"gpt-5.6-luna",
	"gpt-5.6-sol",
	"gpt-5.6-terra",
	"gpt-6-astra",
	"gpt-6-luna",
	"gpt-6-sol",
	"inclusionai/ling-3.0-flash-sante:free",
	"meituan/LongCat-2.0",
	"meta/muse-spark-1.1",
	"meta/muse-spark-1.2",
	"meta/muse-spark-1.2-contributor",
	"meta/muse-spark-1.3",
	"meta/muse-spark-1.3-contributor",
	"moonshotai/Kimi-K2.5",
	"moonshotai/Kimi-K2.6",
	"moonshotai/Kimi-K2.7-Code",
	"moonshotai/Kimi-K2.7-Code-Highspeed",
	"moonshotai/Kimi-K3",
	"nvidia/nemotron-3-ultra-550b-a55b",
	"poolside/laguna-s-2.1-free",
	"sakana/fugu-ultra",
	"stealth/pixel-canary",
	"stealth/space-bunny-alpha",
	"stepfun/Step-3.5-Flash",
	"stepfun/Step-3.7-Flash",
	"stepfun/Step-5-Preview",
	"tencent/hy3-paid",
	"tencent/hy4-preview",
	"thinkingmachines/inkling",
	"thinkingmachines/inkling-small",
	"xai/grok-4.5",
	"xai/grok-4.6",
	"xai/grok-4.7",
	"xiaomi/mimo-v2.5",
	"xiaomi/mimo-v2.5-pro",
	"xiaomi/mimo-v2.6-flash",
	"xiaomi/mimo-v2.6-pro",
	"xiaomi/mimo-v2.6-pro-ultraspeed",
	"z-ai/glm-5.3-flash",
	"z-ai/glm-5.3-flashx",
	"zai-org/GLM-5",
	"zai-org/GLM-5.1",
	"zai-org/GLM-5.2",
	"zai-org/GLM-5.2-Fast",
	"zai-org/GLM-5.3",
];

type ServedRow = { id: string; name?: string; context_length?: number };

/** Built models for the given `/models` rows, without the `typesafe/jev` seed discovery adds beside them. */
async function discoverModels(rows: ReadonlyArray<string | ServedRow>) {
	const listed = rows.map(row => (typeof row === "string" ? { id: row } : row));
	const options = commandCodeModelManagerOptions({ apiKey: "user_test", fetch: listFetch(listed).fetch });
	const specs = (await options.fetchDynamicModels?.()) ?? [];
	return specs.filter(model => model.id !== "typesafe/jev").map(model => buildModel(model));
}

const byId = (models: Model[], id: string) => models.find(model => model.id === id);
const context = { messages: [{ role: "user" as const, content: "Reply OK", timestamp: 0 }] };

describe("Command Code provider support", () => {
	test("returns null from a failed discovery instead of the jev seed alone", async () => {
		const options = commandCodeModelManagerOptions({
			apiKey: "user_test",
			fetch: async () => new Response("unavailable", { status: 503 }),
		});
		expect(await options.fetchDynamicModels?.()).toBeNull();
	});

	test("preserves disjoint cache usage and timing through the chat-completions and Messages transports", async () => {
		const row = { reasoning: false, contextWindow: 1_000_000, maxTokens: 65_536 };
		const baseUrl = "https://api.commandcode.ai/provider";
		const models: Model[] = [
			buildModel(
				spec("openai-completions", "commandcode", "xiaomi/mimo-v2.5", { ...row, baseUrl: `${baseUrl}/v1` }),
			),
			buildModel(spec("anthropic-messages", "commandcode", "claude-sonnet-4-6", { ...row, baseUrl })),
		];
		let clock = 0;
		vi.spyOn(performance, "now").mockImplementation(() => ++clock);
		const sse = (...events: string[]) =>
			new Response([...events, ""].join("\n\n"), { headers: { "content-type": "text/event-stream" } });
		const fetch: FetchImpl = vi.fn(async input => {
			const url = String(input);
			if (url.endsWith("/chat/completions")) {
				return sse(
					'data: {"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}',
					'data: {"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,"prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":2}}}',
					"data: [DONE]",
				);
			}
			if (url.endsWith("/messages")) {
				return sse(
					'event: message_start\ndata: {"type":"message_start","message":{"id":"msg","type":"message","role":"assistant","model":"m","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":0,"cache_read_input_tokens":3,"cache_creation_input_tokens":2}}}',
					'event: content_block_start\ndata: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}',
					'event: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}',
					'event: content_block_stop\ndata: {"type":"content_block_stop","index":0}',
					'event: message_delta\ndata: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}',
					'event: message_stop\ndata: {"type":"message_stop"}',
				);
			}
			return new Response("unexpected route", { status: 404 });
		});
		for (const model of models) {
			const result = await streamSimple(model, context, { apiKey: "user_test", fetch }).result();
			expect(result.usage, model.id).toMatchObject({
				input: 5,
				output: 2,
				cacheRead: 3,
				cacheWrite: 2,
				totalTokens: 12,
			});
			expect(result.duration).toBeGreaterThan(0);
			expect(result.ttft).toBeGreaterThan(0);
			expect(result.ttft).toBeLessThanOrEqual(result.duration ?? 0);
		}
		expect(fetch).toHaveBeenCalledTimes(2);
	});

	test("registers discovery, defaults, and both API key environment names", () => {
		expect(PROVIDER_DESCRIPTORS.find(item => item.providerId === "commandcode")).toMatchObject({
			defaultModel: "claude-sonnet-5",
			allowUnauthenticated: true,
			dynamicModelsAuthoritative: true,
			catalogDiscovery: { label: "Command Code", allowUnauthenticated: true },
			skipCrossProviderReferenceFills: true,
		});
		expect(DEFAULT_MODEL_PER_PROVIDER.commandcode).toBe("claude-sonnet-5");
		// Fresh installs resolve the default synchronously from the bundle.
		expect(byId(getBundledModels("commandcode"), DEFAULT_MODEL_PER_PROVIDER.commandcode)).toBeDefined();

		delete Bun.env.COMMAND_CODE_API_KEY;
		Bun.env.COMMANDCODE_API_KEY = "legacy-key";
		expect(getEnvApiKey("commandcode")).toBe("legacy-key");
		Bun.env.COMMAND_CODE_API_KEY = "primary-key";
		expect(getEnvApiKey("commandcode")).toBe("primary-key");
	});

	test("keeps unknown context limits instead of copying another host", async () => {
		const models = await discoverModels([
			{ id: "mystery-model", name: "Mystery Model" },
			{ id: "broken-model", name: "Broken Model", context_length: -5 },
		]);
		expect(models).toHaveLength(2);
		for (const model of models) {
			expect(model.contextWindow).toBeNull();
			expect(model.input).toEqual(["text"]);
		}
	});

	test("routes effort-ladder ids to Responses with the right off switch", async () => {
		// supported_endpoints on 2026-10-01: these ladder ids lack /responses. Qwen3.8 stays on chat
		// because `enable_thinking: false` already disables it there; glm-5.3-flash went chat-only by 2026-10-14.
		const chatLadderIds = new Set([
			"deepseek/deepseek-v4-flash-fast",
			"google/gemini-3.7-flash",
			"Qwen/Qwen3.8-27B",
			"Qwen/Qwen3.8-Flash",
			"Qwen/Qwen3.8-Max",
			"Qwen/Qwen3.8-Max-0902",
			"Qwen/Qwen3.8-Omni-Flash",
			"stealth/space-bunny-alpha",
			"tencent/hy4-preview",
			"z-ai/glm-5.3-flash",
		]);
		// First-party OpenAI accepts `none` only on GPT-5.6; other GPT ids keep the lowest effort.
		const lowestEffortGptIds = new Set([
			"gpt-5.3-codex",
			"gpt-5.4",
			"gpt-5.4-mini",
			"gpt-5.5",
			"gpt-6-astra",
			"gpt-6-luna",
			"gpt-6-sol",
		]);
		for (const model of await discoverModels(servedIds)) {
			if (model.api === "anthropic-messages" || !model.thinking?.efforts?.length) continue;
			const onResponses = !chatLadderIds.has(model.id);
			const disableMode =
				model.compat && "reasoningDisableMode" in model.compat ? model.compat.reasoningDisableMode : undefined;
			expect({ id: model.id, api: model.api, none: disableMode === "none-effort" }).toEqual({
				id: model.id,
				api: onResponses ? "openai-responses" : "openai-completions",
				// `none-effort` on chat completions would 400; on Responses it is the off switch.
				none: onResponses && !lowestEffortGptIds.has(model.id),
			});
			if (lowestEffortGptIds.has(model.id)) expect(disableMode).toBe("lowest-effort");
			if (model.id.startsWith("Qwen/")) expect(disableMode).toBe("qwen-enable-thinking-false");
		}
	});
});
