import { describe, expect, test } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import { streamSimple } from "@lina-agent-runtime/ai/stream";
import type { Context, FetchImpl, Model } from "@lina-agent-runtime/ai/types";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import type { ModelSpec } from "@lina-agent-runtime/catalog/types";
import { modelFixture } from "./helpers/uai9";

type ReasoningOptions = { reasoning?: Effort; disableReasoning?: boolean };
type ReasoningSpec = Pick<ModelSpec<"openai-completions">, "thinking" | "compat">;
const CONTEXT: Context = { messages: [{ role: "user", content: "hi", timestamp: 0 }] };
const FLASH = { id: "deepseek-ai/DeepSeek-V4-Flash", name: "DeepSeek-V4-Flash" };
const QWEN = { id: "Qwen/Qwen3.6-35B-A3B", name: "Qwen3.6 35B A3B" };

/** An effort ladder; `requiresEffort` marks reasoning the host cannot turn off. */
const ladder = (requiresEffort: boolean, ...efforts: Effort[]): ReasoningSpec["thinking"] => ({
	mode: "effort",
	efforts,
	requiresEffort,
});
const clamps = { reasoningDisableMode: "lowest-effort" } as const;
const noDial = { supportsReasoningEffort: false } as const;
/** A model that reasons only when the request switches it on. */
const switchedOn = { whenThinking: { extraBody: { reasoning: { enabled: true } } } };

function gatewayModel(
	{ thinking, compat }: ReasoningSpec = { thinking: ladder(false, Effort.High, Effort.XHigh) },
	identity = FLASH,
): Model<"openai-completions"> {
	return modelFixture({
		...identity,
		api: "openai-completions",
		provider: "custom",
		baseUrl: "https://console.arkanecloud.com/api/v2",
		reasoning: true,
		thinking,
		compat: { thinkingFormat: "openai", reasoningDisableMode: "cline-enabled-false", ...compat },
	});
}

function sse(chunks: object[]): Response {
	const payload = chunks.map(
		chunk => `data: ${JSON.stringify({ object: "chat.completion.chunk", created: 0, ...chunk })}\n\n`,
	);
	return new Response(`${payload.join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } });
}

describe("ArkaneCloud inference request routing", () => {
	test("streams OpenAI chat completions against the ArkaneCloud base with a bearer token", async () => {
		const model = gatewayModel();
		expect(model.api).toBe("openai-completions");
		let url = "";
		let authorization = "";
		let body: Record<string, unknown> = {};
		const result = await streamOpenAICompletions(model, CONTEXT, {
			apiKey: "ak_test",
			fetch: async (input, init) => {
				url = String(input);
				authorization = new Headers(init?.headers).get("Authorization") ?? "";
				body = JSON.parse(String(init?.body));
				return sse([
					{ id: "c1", choices: [{ index: 0, delta: { role: "assistant", content: "Hello" } }] },
					{
						id: "c1",
						choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
						usage: { prompt_tokens: 12, completion_tokens: 9, total_tokens: 21 },
					},
				]);
			},
		}).result();
		expect(url).toBe("https://console.arkanecloud.com/api/v2/chat/completions");
		expect(authorization).toBe("Bearer ak_test");
		expect(body.model).toBe(FLASH.id);
		expect(result.content).toEqual([{ type: "text", text: "Hello" }]);
		expect(result.stopReason).toBe("stop");
		expect(result.usage).toMatchObject({ input: 12, output: 9 });
	});

	const on = { reasoning: Effort.High } as const;
	const off = { disableReasoning: true } as const;
	// `simple` routes through `streamSimple`, whose `requiresEffort` contract owns the mandatory-reasoning clamp.
	test.each<[string, ReasoningSpec | undefined, typeof FLASH, boolean, ReasoningOptions, Record<string, unknown>]>([
		// Intensity rides the documented `reasoning_effort` field, never a reasoning object.
		["effort on a default ladder", undefined, FLASH, false, on, { reasoning_effort: "high" }],
		// The off switch is sent instead of clamping to the lowest effort (which keeps billing).
		["thinking-off on a disableable model", undefined, FLASH, false, off, { reasoning: { enabled: false } }],
		["thinking-off with no effort dial", { compat: noDial }, FLASH, false, off, { reasoning: { enabled: false } }],
		// An id outside every known family keeps the published ladder, so the clamp is the lowest advertised effort.
		[
			"thinking-off on mandatory reasoning clamps",
			{ thinking: ladder(true, Effort.High), compat: clamps },
			{ id: "arkane/mandatory-reasoner", name: "Mandatory Reasoner" },
			true,
			off,
			{ reasoning_effort: "high" },
		],
		// A `-thinking` id reads as reasoning-locked; the spec's `requiresEffort: false` must win.
		[
			"thinking-off on a disableable -thinking id",
			{ thinking: ladder(false, Effort.Low, Effort.High) },
			{ id: "Qwen/Qwen3-235B-A22B-Thinking-2507", name: "Qwen3 235B A22B Thinking 2507" },
			true,
			off,
			{ reasoning: { enabled: false } },
		],
		// Reasons by default with no accepted efforts: nothing to send.
		["effort without a dial on a default-on model", { compat: noDial }, FLASH, false, on, {}],
		[
			"effort without a dial on a default-off model",
			{ compat: { ...noDial, ...switchedOn } },
			FLASH,
			false,
			on,
			{ reasoning: { enabled: true } },
		],
		[
			"effort on a default-off Qwen model",
			{ thinking: ladder(false, Effort.High), compat: switchedOn },
			QWEN,
			false,
			on,
			{ reasoning: { enabled: true }, reasoning_effort: "high" },
		],
		// Without `thinkingFormat: "openai"`, a Qwen id would send native `enable_thinking`.
		[
			"thinking-off on a mandatory Qwen model",
			{ thinking: ladder(true, Effort.High), compat: clamps },
			QWEN,
			true,
			off,
			{ reasoning_effort: "high" },
		],
		[
			"thinking-off on mandatory reasoning without a dial",
			{ compat: { ...noDial, ...clamps } },
			FLASH,
			false,
			off,
			{},
		],
	])("%s", async (_label, reasoning, identity, simple, options, expected) => {
		const model = gatewayModel(reasoning, identity);
		let body: Record<string, unknown> = {};
		const fetch: FetchImpl = async (_input, init) => {
			body = JSON.parse(String(init?.body));
			return sse([
				{ id: "c2", choices: [{ index: 0, delta: { role: "assistant", content: "ok" }, finish_reason: "stop" }] },
			]);
		};
		const request = { apiKey: "ak_test", ...options, fetch };
		await (
			simple ? streamSimple(model, CONTEXT, request) : streamOpenAICompletions(model, CONTEXT, request)
		).result();
		const { reasoning: sentReasoning, reasoning_effort, enable_thinking } = body;
		expect({ reasoning: sentReasoning, reasoning_effort, enable_thinking }).toEqual({
			reasoning: undefined,
			reasoning_effort: undefined,
			enable_thinking: undefined,
			...expected,
		});
	});
});
