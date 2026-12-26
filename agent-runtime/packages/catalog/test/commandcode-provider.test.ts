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

type ServedRow = { id: string; name?: string; context_length?: number };

/** Built models for the given `/models` rows, without the `typesafe/jev` seed discovery adds beside them. */
async function discoverModels(rows: readonly ServedRow[]) {
	const options = commandCodeModelManagerOptions({ apiKey: "user_test", fetch: listFetch(rows).fetch });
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
});
