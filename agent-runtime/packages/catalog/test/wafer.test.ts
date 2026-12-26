/**
 * Wafer Serverless exposes an OpenAI-compatible base URL (`https://pass.wafer.ai/v1`) over
 * `openai-completions`; the catalog id matches the wire id (no rewrite).
 */
import { describe, expect, it } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { jsonFetch } from "./helpers/ucatalog2";

const wafer = (id: string) => getBundledModel<"openai-completions">("wafer-serverless", id);

describe("Wafer Serverless provider", () => {
	it("ships the documented Serverless catalog with per-upstream thinking formats", () => {
		expect(wafer("GLM-5.1")).toMatchObject({
			provider: "wafer-serverless",
			baseUrl: "https://pass.wafer.ai/v1",
			compatConfig: { thinkingFormat: "zai" },
		});
		expect(wafer("Qwen3.5-397B-A17B").provider).toBe("wafer-serverless");
		// Kimi-K2.6 routes to Moonshot upstream (zai-style binary `thinking`), pinned so a credentialed regen cannot
		// strip it (the Wafer host does not match the Moonshot URL patterns). Retail rate = API cents × 0.0125.
		expect(wafer("Kimi-K2.6")).toMatchObject({
			contextWindow: 262144,
			compatConfig: { thinkingFormat: "zai" },
			cost: { input: 1.425, output: 6, cacheRead: 0.2375, cacheWrite: 0 },
		});
		// Qwen3.6 advertises 256k context and vision per the live /v1/models response.
		expect(wafer("Qwen3.6-35B-A3B")).toMatchObject({ contextWindow: 256000, input: ["text", "image"] });
		// Lowercase canonical id round-trips verbatim; `thinkingFormat` stays unset so build-time detection picks
		// "qwen" (Alibaba `enable_thinking`). DeepSeek V4 likewise auto-picks `reasoning_effort`.
		expect(wafer("qwen3.7-max")).toMatchObject({ id: "qwen3.7-max", name: "Qwen3.7 Max", reasoning: true });
		for (const id of ["qwen3.7-max", "deepseek-v4-flash", "deepseek-v4-pro"]) {
			expect(wafer(id).compatConfig?.thinkingFormat).toBeUndefined();
		}
		expect(wafer("deepseek-v4-flash")).toMatchObject({
			contextWindow: 1000000,
			reasoning: true,
			compat: { reasoningContentField: "reasoning_content" },
		});
		expect(wafer("deepseek-v4-pro")).toMatchObject({ contextWindow: 1000000, reasoning: true });
	});

	it("preserves the catalog id verbatim on the wire (no rewrite, case-sensitive)", async () => {
		const { fetch, calls } = jsonFetch(
			() => new Response("data: [DONE]\n\n", { headers: { "content-type": "text/event-stream" } }),
		);
		const context = {
			systemPrompt: ["t"],
			messages: [{ role: "user" as const, content: "hi", timestamp: Date.now() }],
		};
		for await (const _ of streamOpenAICompletions(wafer("GLM-5.1"), context, { apiKey: "wfr_test", fetch })) {
			// drain
		}
		expect(calls[0]?.url).toBe("https://pass.wafer.ai/v1/chat/completions");
		// Input is case-insensitive upstream, but a lowercased id would file usage under `glm-5.1`.
		expect(JSON.parse(String(calls[0]?.init?.body)).model).toBe("GLM-5.1");
	});
});
