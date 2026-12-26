import { describe, expect, it } from "bun:test";
import { streamAnthropic } from "@lina-agent-runtime/ai/providers/anthropic";
import type { AnthropicCompat } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

const CONTEXT_MANAGEMENT_BETA = "context-management-2025-06-27";

async function captureRequest(compat: AnthropicCompat, thinkingEnabled: boolean) {
	const model = buildModel({
		id: "claude-sonnet-4-5",
		name: "Claude Sonnet 4.5",
		api: "anthropic-messages",
		provider: "lina-0",
		providerType: "lina",
		baseUrl: "https://gw.example",
		reasoning: true,
		input: ["text"],
		cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128_000,
		maxTokens: 16_384,
		compat,
	});
	let body: { thinking?: unknown } | undefined;
	let beta: string | null = null;
	await streamAnthropic(
		model,
		{ systemPrompt: ["sys"], messages: [{ role: "user", content: "hi", timestamp: 1 }] },
		{
			apiKey: "k",
			maxHttpAttempts: 1,
			thinkingEnabled,
			fetch: async (_url, init) => {
				if (body === undefined) {
					body = JSON.parse(String(init?.body)) as { thinking?: unknown };
					beta = new Headers(init?.headers).get("anthropic-beta");
				}
				return Response.json({ error: { type: "invalid_request_error", message: "captured" } }, { status: 400 });
			},
		},
	).result();
	if (body === undefined) throw new Error("expected a captured request");
	return { body, beta: beta ?? "" };
}

describe("planAnthropicThinking precedence", () => {
	it.each([
		{ requiresThinkingEnabled: true },
		{ requiresThinkingEnabled: true, supportsBetweenToolsThinking: true },
	] satisfies AnthropicCompat[])(
		"keeps enabled budget thinking when thinkingEnabled=false and no disabledThinking is set (%p)",
		async compat => {
			const captured = await captureRequest(compat, false);
			expect(captured.body.thinking).toEqual({
				type: "enabled",
				budget_tokens: 1024,
				display: "summarized",
			});
			expect(captured.beta).toContain(CONTEXT_MANAGEMENT_BETA);
		},
	);

	it("still honors explicit disabledThinking before requiresThinkingEnabled", async () => {
		const captured = await captureRequest({ requiresThinkingEnabled: true, disabledThinking: "disabled" }, false);
		expect(captured.body.thinking).toEqual({ type: "disabled" });
		expect(captured.beta).not.toContain(CONTEXT_MANAGEMENT_BETA);
	});
});
