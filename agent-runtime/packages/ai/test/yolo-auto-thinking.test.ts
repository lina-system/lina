import { describe, expect, test } from "bun:test";
import type { Context, FetchImpl } from "@lina-agent-runtime/ai/types";
import { Effort } from "../../catalog/src/effort";
import { streamOpenAICompletions } from "../src/providers/openai-completions";
import { userMessage } from "./helpers/uai7";
import { modelFixture } from "./helpers/uai9";

const model = modelFixture({
	id: "qwen3.8-27b",
	api: "openai-completions",
	provider: "custom",
	baseUrl: "https://gateway.example/v1",
	reasoning: true,
	thinking: {
		mode: "effort",
		efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High, Effort.XHigh],
	},
	compat: {
		supportsReasoningEffort: true,
		thinkingFormat: "qwen-chat-template",
		qwenTemplateReasoningEffort: true,
	},
});

const context: Context = {
	messages: [userMessage("hello")],
};

function captureRequest(): { bodies: Record<string, unknown>[]; fetch: FetchImpl } {
	const bodies: Record<string, unknown>[] = [];
	const fetch: FetchImpl = async (_input, init) => {
		if (typeof init?.body === "string") {
			const parsed: unknown = JSON.parse(init.body);
			if (typeof parsed === "object" && parsed !== null) bodies.push(parsed as Record<string, unknown>);
		}
		const chunk = JSON.stringify({
			id: "chatcmpl-yolo",
			object: "chat.completion.chunk",
			created: 0,
			model: model.id,
			choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
		});
		return new Response(`data: ${chunk}\n\ndata: [DONE]\n\n`, {
			status: 200,
			headers: { "content-type": "text/event-stream" },
		});
	};
	return { bodies, fetch };
}

async function outgoingBody(options: {
	reasoning?: Effort;
	disableReasoning?: boolean;
}): Promise<Record<string, unknown>> {
	const { bodies, fetch } = captureRequest();
	await streamOpenAICompletions(model, context, { apiKey: "yolo-test-key", fetch, ...options }).result();
	const body = bodies[0];
	if (!body) throw new Error("Yolo-Auto request was not captured");
	return body;
}

describe("Yolo-Auto Qwen chat-template thinking wire format", () => {
	test("enables thinking and forwards the effort in chat_template_kwargs", async () => {
		const body = await outgoingBody({ reasoning: Effort.XHigh });
		expect(body.chat_template_kwargs).toEqual({ enable_thinking: true, reasoning_effort: "xhigh" });
		expect(body).not.toHaveProperty("reasoning_effort");
	});

	test("disables thinking in chat_template_kwargs", async () => {
		const body = await outgoingBody({ disableReasoning: true });
		expect(body.chat_template_kwargs).toEqual({ enable_thinking: false });
		expect(body).not.toHaveProperty("reasoning_effort");
	});
});
