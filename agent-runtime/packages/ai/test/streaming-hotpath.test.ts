import { describe, expect, it } from "bun:test";
import { ThinkingInbandScanner } from "@lina-agent-runtime/ai/dialect/thinking";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { FetchImpl, Tool } from "@lina-agent-runtime/ai/types";
import { AssistantMessageEventStream, EventStream } from "@lina-agent-runtime/ai/utils/event-stream";
import { buildModel } from "@lina-agent-runtime/catalog/build";

describe("ThinkingInbandScanner.tryConsumePlainProse", () => {
	it("matches full feed() escape and indent state across plain and boundary inputs", () => {
		const chunks = ["hello ", "\\", "\\", "\n  ", "world", "\t", "line\\", "x", "<think>", "a", "</think>", "`code`"];
		const fast = new ThinkingInbandScanner({ impliedOpen: true });
		const ref = new ThinkingInbandScanner({ impliedOpen: true });
		for (const chunk of chunks) {
			const refEvents = ref.feed(chunk);
			if (fast.tryConsumePlainProse(chunk)) {
				expect(refEvents).toEqual([{ type: "text", text: chunk }]);
			} else {
				expect(fast.feed(chunk)).toEqual(refEvents);
			}
		}
		expect(fast.flush()).toEqual(ref.flush());
	});
});

describe("EventStream.setSink", () => {
	it("drains queued events synchronously and forwards subsequent pushes, end, and fail", () => {
		const stream = new EventStream<number, number>(
			() => false,
			v => v,
		);
		stream.push(1);
		stream.push(2);
		const seen: string[] = [];
		stream.setSink({
			onEvent: v => seen.push(`ev:${v}`),
			onEnd: (res, has) => seen.push(`end:${has}:${String(res)}`),
			onFail: err => seen.push(`fail:${String(err)}`),
		});
		stream.push(3);
		stream.end(99);
		expect(seen).toEqual(["ev:1", "ev:2", "ev:3", "end:true:99"]);

		const failing = new EventStream<number, number>(
			() => false,
			v => v,
		);
		const failSeen: string[] = [];
		failing.setSink({
			onEvent: v => failSeen.push(`ev:${v}`),
			onEnd: () => failSeen.push("end"),
			onFail: err => failSeen.push(`fail:${err instanceof Error ? err.message : String(err)}`),
		});
		failing.fail(new Error("boom"));
		expect(failSeen).toEqual(["fail:boom"]);

		const msgStream = new AssistantMessageEventStream();
		expect(typeof msgStream[Symbol.asyncIterator]().next).toBe("function");
	});
});

describe("convertTools WeakMap cache isolation", () => {
	it("keeps cached schemas isolated from spread copies and onPayload mutations", async () => {
		const model = buildModel({
			id: "m",
			name: "M",
			api: "openai-completions",
			provider: "lina-0",
			providerType: "lina",
			baseUrl: "https://gw.example/v1",
			reasoning: false,
			input: ["text"],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 128_000,
			maxTokens: 4096,
		});
		const baseSchema = {
			type: "object",
			additionalProperties: false,
			required: ["query"],
			properties: { query: { type: "string" }, limit: { type: "number" } },
		};
		const baseTool: Tool = { name: "search", description: "first", parameters: baseSchema as Tool["parameters"] };
		const bodies: Array<{
			tools?: Array<{ function: { name: string; description: string; parameters: Record<string, unknown> } }>;
		}> = [];
		const mockFetch: FetchImpl = Object.assign(
			async (_input: string | URL | Request, init?: RequestInit) => {
				bodies.push(JSON.parse(String(init?.body ?? "{}")));
				return new Response(
					'data: {"id":"1","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n',
					{ headers: { "content-type": "text/event-stream" } },
				);
			},
			{ preconnect: fetch.preconnect },
		);

		const run = (tools: Tool[], onPayload?: (p: unknown) => unknown) =>
			streamOpenAICompletions(
				model,
				{ messages: [{ role: "user", content: "hi", timestamp: 1 }], tools },
				{ apiKey: "k", fetch: mockFetch, onPayload },
			).result();

		await run([baseTool], p => {
			const payload = p as { tools?: Array<{ function: { parameters: { required?: string[] } } }> };
			payload.tools?.[0]?.function.parameters.required?.push("mutated");
			return undefined;
		});
		await run([{ ...baseTool, name: "renamed", description: "second" }]);
		await run([{ ...baseTool, parameters: { ...baseSchema, required: ["query", "limit"] } as Tool["parameters"] }]);

		expect(bodies[1]?.tools?.[0]?.function.name).toBe("renamed");
		expect(bodies[1]?.tools?.[0]?.function.description).toBe("second");
		expect(bodies[1]?.tools?.[0]?.function.parameters.required).not.toContain("mutated");
		expect(bodies[2]?.tools?.[0]?.function.parameters.required).toEqual(["query", "limit"]);
	});
});
