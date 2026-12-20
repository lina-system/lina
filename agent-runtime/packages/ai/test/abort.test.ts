import { describe, expect, it } from "bun:test";
import { complete, stream } from "@lina-agent-runtime/ai/stream";
import type { Api, Context, Model, OptionsForApi } from "@lina-agent-runtime/ai/types";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { e2eApiKey } from "./oauth";
import { userMessage } from "./helpers/uai7";

async function testAbortSignal<TApi extends Api>(llm: Model<TApi>, options: OptionsForApi<TApi> = {}) {
	const context: Context = {
		messages: [userMessage("What is 15 + 27? Think step by step. Then list 50 first names.", Date.now())],
	};

	let abortFired = false;
	let text = "";
	const controller = new AbortController();
	const response = stream(llm, context, { ...options, signal: controller.signal });
	for await (const event of response) {
		if (abortFired) return;
		if (event.type === "text_delta" || event.type === "thinking_delta") {
			text += event.delta;
		}
		if (text.length >= 50) {
			controller.abort();
			abortFired = true;
		}
	}
	const msg = await response.result();

	// If we get here without throwing, the abort didn't work
	expect(msg.stopReason).toBe("aborted");
	expect(msg.content.length).toBeGreaterThan(0);

	context.messages.push(msg);
	context.messages.push(userMessage("Please continue, but only generate 5 names.", Date.now()));

	const followUp = await complete(llm, context, options);
	expect(followUp.stopReason).toBe("stop");
	expect(followUp.content.length).toBeGreaterThan(0);
}

async function testImmediateAbort<TApi extends Api>(llm: Model<TApi>, options: OptionsForApi<TApi> = {}) {
	const signal = AbortSignal.abort();

	const context: Context = {
		messages: [userMessage("Hello", Date.now())],
	};

	const response = await complete(llm, context, { ...options, signal: signal });
	expect(response.stopReason).toBe("aborted");
}

describe("provider aborts", () => {
	const cases = [
		["OPENAI_API_KEY", "openai", "gpt-4o-mini", {}, "openai-completions"],
		["OPENAI_API_KEY", "openai", "gpt-5-mini"],
		[
			"ANTHROPIC_API_KEY",
			"anthropic",
			"claude-opus-4-5-20251101",
			{ thinkingEnabled: true, thinkingBudgetTokens: 2048 },
		],
		["MISTRAL_API_KEY", "mistral", "devstral-medium-latest"],
	] as const;
	for (const [env, provider, id, options, api] of cases) {
		const available = e2eApiKey(env);
		const model = () => {
			const bundled = getBundledModel(provider, id);
			return api ? { ...bundled, api } : bundled;
		};
		it.skipIf(!available)(`${id} aborts mid-stream`, () => testAbortSignal(model(), options), { retry: 3 });
		it.skipIf(!available)(`${id} handles immediate abort`, () => testImmediateAbort(model(), options), { retry: 3 });
	}
});
