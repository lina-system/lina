import { describe, expect, it } from "bun:test";
import { streamAnthropic } from "@lina-agent-runtime/ai/providers/anthropic";
import type { MessageCreateParams } from "@lina-agent-runtime/ai/providers/anthropic-wire";
import type { Context, FetchImpl } from "@lina-agent-runtime/ai/types";
import { requestBodyText } from "@lina-agent-runtime/ai/utils/request-body";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { withOfficialAnthropicEndpoint } from "./helpers";

withOfficialAnthropicEndpoint();

const RESUMPTION_BETA = "resumption-2026-10-08";

const MODEL = buildModel({
	id: "claude-sonnet-4-6",
	name: "Claude Sonnet 4.6",
	api: "anthropic-messages",
	provider: "anthropic",
	baseUrl: "https://api.anthropic.com",
	reasoning: false,
	input: ["text"],
	cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
	contextWindow: 200_000,
	maxTokens: 8_192,
});

const CONTEXT: Context = {
	messages: [{ role: "user", content: "Look it up", timestamp: 1 }],
	tools: [{ name: "lookup", description: "Lookup", parameters: { type: "object", properties: {} } }],
};

type Event = Record<string, unknown>;

function sse(events: Event[], headers: Record<string, string> = {}): Response {
	const body = `${events.map(event => `event: ${String(event.type)}\ndata: ${JSON.stringify(event)}`).join("\n\n")}\n\n`;
	return new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream", ...headers } });
}

const start = (id: string): Event => ({
	type: "message_start",
	message: { id, usage: { input_tokens: 10, output_tokens: 1 } },
});
const textStart = (index: number): Event => ({
	type: "content_block_start",
	index,
	content_block: { type: "text", text: "" },
});
const text = (index: number, value: string, replayed?: true): Event => ({
	type: "content_block_delta",
	index,
	delta: { type: "text_delta", text: value },
	...(replayed && { replayed }),
});
const stop = (index: number, incomplete?: true): Event => ({
	type: "content_block_stop",
	index,
	...(incomplete && { incomplete }),
});
const paused = (outputTokens: number, token?: string): Event => ({
	type: "message_delta",
	delta: {
		stop_reason: "max_tokens",
		stop_details: token ? { type: "max_tokens", resumption: { type: "available", token } } : null,
	},
	usage: { input_tokens: 10, output_tokens: outputTokens },
});

/** The first reply: one finished text block, then a block the pause cuts. */
const PAUSED_REPLY = [
	start("msg_1"),
	textStart(0),
	text(0, "Intro."),
	stop(0),
	textStart(1),
	text(1, "Hello "),
	stop(1, true),
];

function endpoint(replies: Array<(body: MessageCreateParams) => Response>) {
	const sent: Array<{ body: MessageCreateParams & { resumption?: unknown }; betas: string }> = [];
	const fetch: FetchImpl = async (_input, init) => {
		const body = JSON.parse(requestBodyText(init) ?? "{}") as MessageCreateParams;
		sent.push({ body, betas: new Headers(init?.headers).get("anthropic-beta") ?? "" });
		const reply = replies[sent.length - 1];
		if (!reply) throw new Error(`unexpected request #${sent.length}`);
		return reply(body);
	};
	return { fetch, sent };
}

const oauth = (fetch: FetchImpl) =>
	streamAnthropic(MODEL, CONTEXT, { apiKey: "sk-ant-oat01-test", isOAuth: true, sessionId: "sess", fetch }).result();

describe("Anthropic reply resumption", () => {
	it("ends at the pause when the continuation fails", async () => {
		const { fetch } = endpoint([
			() => sse([...PAUSED_REPLY, paused(5, "tok-1"), { type: "message_stop" }]),
			() =>
				new Response(JSON.stringify({ type: "error", error: { type: "api_error", message: "boom" } }), {
					status: 500,
				}),
		]);

		const message = await oauth(fetch);

		expect(message.stopReason).toBe("length");
		expect(message.errorMessage).toBeUndefined();
		expect(message.content.map(block => (block.type === "text" ? block.text : block.type))).toEqual([
			"Intro.",
			"Hello ",
		]);
	});

	it("ends at the pause when the server offers no token", async () => {
		const { fetch, sent } = endpoint([() => sse([...PAUSED_REPLY, paused(5), { type: "message_stop" }])]);

		const message = await oauth(fetch);

		expect(sent).toHaveLength(1);
		expect(message.stopReason).toBe("length");
		expect(message.usage.output).toBe(5);
	});

	it("never opts API-key requests in", async () => {
		const { fetch, sent } = endpoint([() => sse([...PAUSED_REPLY, paused(5, "tok-1"), { type: "message_stop" }])]);

		await streamAnthropic(MODEL, CONTEXT, { apiKey: "sk-ant-api-test", sessionId: "sess", fetch }).result();

		expect(sent).toHaveLength(1);
		expect(sent[0].body.resumption).toBeUndefined();
		expect(sent[0].betas).not.toContain(RESUMPTION_BETA);
	});
});
