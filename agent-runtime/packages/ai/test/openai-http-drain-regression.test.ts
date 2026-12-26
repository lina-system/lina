import { describe, expect, it } from "bun:test";
import { streamOpenAICompletions } from "@lina-agent-runtime/ai/providers/openai-completions";
import type { Tool } from "@lina-agent-runtime/ai/types";
import { consumeOpenAISseStream } from "@lina-agent-runtime/ai/utils/openai-http";
import type { ServerSentEvent } from "@lina-agent-runtime/utils";
import { mockFetch } from "./helpers/fetch-mock";
import { deltaChunk, gpt4oMini, userContext } from "./helpers/tai8";

const encoder = new TextEncoder();

function sseBytes(data: unknown): Uint8Array {
	const payload = typeof data === "string" ? data : JSON.stringify(data);
	return encoder.encode(`data: ${payload}\n\n`);
}

function createManualStream(): {
	stream: ReadableStream<Uint8Array>;
	enqueue: (text: string) => void;
	close: () => void;
	cancelled: Promise<void>;
} {
	let controller!: ReadableStreamDefaultController<Uint8Array>;
	const cancelled = Promise.withResolvers<void>();
	const stream = new ReadableStream<Uint8Array>({
		start(c) {
			controller = c;
		},
		cancel() {
			cancelled.resolve();
		},
	});
	return {
		stream,
		enqueue(text: string) {
			controller.enqueue(encoder.encode(text));
		},
		close() {
			controller.close();
		},
		cancelled: cancelled.promise,
	};
}

describe("consumeOpenAISseStream post-early-stop drain", () => {
	it.each([true, false])(
		"ends drain at idleTimeoutMs when shorter than graceMs (awaitDrainOnReturn=%s)",
		async awaitDrainOnReturn => {
			const manual = createManualStream();
			let finishedAt: number | undefined;
			let idleCalls = 0;
			let graceCalls = 0;
			const idleFired = Promise.withResolvers<number>();
			const startedAt = Date.now();
			manual.enqueue('data: {"id":1}\n\n');

			await consumeOpenAISseStream<{ id: number }>(manual.stream, {
				onChunk: () => {
					finishedAt = Date.now();
					return false;
				},
				idleTimeoutMs: 120,
				graceMs: 2_500,
				finishedAtMs: () => finishedAt,
				awaitDrainOnReturn,
				errorMessage: "idle",
				onIdle: () => {
					idleCalls++;
					idleFired.resolve(Date.now() - startedAt);
				},
				onGraceEnd: () => {
					graceCalls++;
				},
			});

			const elapsedMs = await Promise.race([idleFired.promise, Bun.sleep(1_000).then(() => -1)]);
			expect(elapsedMs).toBeGreaterThanOrEqual(80);
			expect(elapsedMs).toBeLessThan(1_000);
			expect(idleCalls).toBe(1);
			expect(graceCalls).toBe(0);
		},
	);

	it.each([true, false])(
		"ends drain at graceMs when shorter than idleTimeoutMs (awaitDrainOnReturn=%s)",
		async awaitDrainOnReturn => {
			const manual = createManualStream();
			let finishedAt: number | undefined;
			let idleCalls = 0;
			let graceCalls = 0;
			const graceFired = Promise.withResolvers<number>();
			const startedAt = Date.now();
			manual.enqueue('data: {"id":1}\n\n');

			await consumeOpenAISseStream<{ id: number }>(manual.stream, {
				onChunk: () => {
					finishedAt = Date.now();
					return false;
				},
				idleTimeoutMs: 2_500,
				graceMs: 120,
				finishedAtMs: () => finishedAt,
				awaitDrainOnReturn,
				errorMessage: "idle",
				onIdle: () => {
					idleCalls++;
				},
				onGraceEnd: () => {
					graceCalls++;
					graceFired.resolve(Date.now() - startedAt);
				},
			});

			const elapsedMs = await Promise.race([graceFired.promise, Bun.sleep(1_000).then(() => -1)]);
			expect(elapsedMs).toBeGreaterThanOrEqual(80);
			expect(elapsedMs).toBeLessThan(1_000);
			expect(graceCalls).toBe(1);
			expect(idleCalls).toBe(0);
		},
	);

	it.each([
		{ awaitDrainOnReturn: true, withSignal: true },
		{ awaitDrainOnReturn: false, withSignal: false },
	])(
		"forwards trailing SSE events and [DONE] to onSseEvent during drain (awaitDrainOnReturn=$awaitDrainOnReturn, withSignal=$withSignal)",
		async ({ awaitDrainOnReturn, withSignal }) => {
			const manual = createManualStream();
			const receivedChunks: number[] = [];
			const observed: ServerSentEvent[] = [];
			let doneCount = 0;
			let finishedAt: number | undefined;
			const doneSeen = Promise.withResolvers<void>();
			const startedAt = Date.now();

			manual.enqueue('data: {"id":1}\n\n');
			const consumePromise = consumeOpenAISseStream<{ id: number }>(manual.stream, {
				onChunk: chunk => {
					receivedChunks.push(chunk.id);
					finishedAt = Date.now();
					return false;
				},
				abortSignal: withSignal ? new AbortController().signal : undefined,
				idleTimeoutMs: 2_500,
				graceMs: 2_500,
				finishedAtMs: () => finishedAt,
				awaitDrainOnReturn,
				errorMessage: "idle",
				onSseEvent: event => {
					observed.push(event);
				},
				onDoneSentinel: () => {
					doneCount++;
					doneSeen.resolve();
				},
			});

			setTimeout(() => {
				manual.enqueue('data: {"id":2}\n\ndata: [DONE]\n\n');
				manual.close();
			}, 30);

			await consumePromise;
			await Promise.race([doneSeen.promise, Bun.sleep(1_000)]);
			expect(Date.now() - startedAt).toBeLessThan(1_000);
			expect(receivedChunks).toEqual([1]);
			expect(doneCount).toBe(1);
			expect(observed.map(e => e.data)).toEqual(['{"id":1}', '{"id":2}', "[DONE]"]);
		},
	);

	it.each([true, false])(
		"forwards bundled [DONE] in same TCP chunk as early stop (withSignal=%s)",
		async withSignal => {
			const stream = new ReadableStream<Uint8Array>({
				start(controller) {
					controller.enqueue(encoder.encode('data: {"id":1}\n\ndata: [DONE]\n\n'));
					controller.close();
				},
			});
			const receivedChunks: number[] = [];
			const observed: ServerSentEvent[] = [];
			let doneCount = 0;
			let finishedAt: number | undefined;

			await consumeOpenAISseStream<{ id: number }>(stream, {
				onChunk: chunk => {
					receivedChunks.push(chunk.id);
					finishedAt = Date.now();
					return false;
				},
				abortSignal: withSignal ? new AbortController().signal : undefined,
				idleTimeoutMs: 2_500,
				graceMs: 2_500,
				finishedAtMs: () => finishedAt,
				awaitDrainOnReturn: true,
				errorMessage: "idle",
				onSseEvent: event => {
					observed.push(event);
				},
				onDoneSentinel: () => {
					doneCount++;
				},
			});

			expect(receivedChunks).toEqual([1]);
			expect(doneCount).toBe(1);
			expect(observed.map(e => e.data)).toEqual(['{"id":1}', "[DONE]"]);
		},
	);

	it.each([true, false])(
		"openai-completions aborts request at idle timeout during drain (waitForTerminalDrain=%s)",
		async waitForTerminalDrain => {
			const startedAt = Date.now();
			const abortedAt = Promise.withResolvers<number>();
			let cancelled = false;
			const finishWithCacheUsage = {
				...deltaChunk({}, "stop"),
				usage: {
					prompt_tokens: 10,
					completion_tokens: 5,
					total_tokens: 15,
					prompt_tokens_details: { cached_tokens: 4 },
				},
			};

			const resultPromise = streamOpenAICompletions(gpt4oMini, userContext("hi"), {
				apiKey: "test-key",
				maxHttpAttempts: 1,
				streamIdleTimeoutMs: 180,
				streamFirstEventTimeoutMs: 150,
				waitForTerminalDrain,
				fetch: mockFetch((_url, init) => {
					const body = new ReadableStream<Uint8Array>({
						start(controller) {
							controller.enqueue(sseBytes(deltaChunk({ content: "hi" })));
							controller.enqueue(sseBytes(finishWithCacheUsage));
							init?.signal?.addEventListener(
								"abort",
								() => {
									abortedAt.resolve(Date.now() - startedAt);
									try {
										controller.error(init.signal?.reason ?? new Error("aborted"));
									} catch {
										// Already closed/cancelled.
									}
								},
								{ once: true },
							);
						},
						cancel() {
							cancelled = true;
						},
					});
					return new Response(body, {
						status: 200,
						headers: { "content-type": "text/event-stream" },
					});
				}),
			}).result();

			const result = await resultPromise;
			const resultElapsedMs = Date.now() - startedAt;
			expect(result.stopReason).toBe("stop");
			if (waitForTerminalDrain) {
				expect(resultElapsedMs).toBeLessThan(1_200);
			} else {
				expect(resultElapsedMs).toBeLessThan(500);
			}

			const abortMs = await Promise.race([abortedAt.promise, Bun.sleep(1_200).then(() => -1)]);
			expect(abortMs).toBeGreaterThanOrEqual(120);
			expect(abortMs).toBeLessThan(1_200);
			expect(cancelled).toBe(false);
		},
	);
});

describe("openai-completions tool schema __proto__ preservation", () => {
	it("preserves an own __proto__ property in emitted tool parameters", async () => {
		const rawSchema = JSON.parse(
			'{"type":"object","properties":{"__proto__":{"type":"string"},"ok":{"type":"boolean"}},"required":["__proto__","ok"],"additionalProperties":false}',
		) as Tool["parameters"];
		// strict: false bypasses normalize.ts strict-mode rewriting (where original
		// also drops __proto__) and verifies cloneJsonValue preserves own __proto__.
		const tool: Tool = {
			name: "proto_tool",
			description: "Tool with __proto__ schema property",
			strict: false,
			parameters: rawSchema,
		};
		let rawBody = "";

		const result = await streamOpenAICompletions(
			gpt4oMini,
			{
				messages: [{ role: "user", content: "hi", timestamp: 1 }],
				tools: [tool],
			},
			{
				apiKey: "test-key",
				maxHttpAttempts: 1,
				fetch: mockFetch((_url, init) => {
					rawBody = String(init?.body ?? "");
					const body = new ReadableStream<Uint8Array>({
						start(controller) {
							controller.enqueue(sseBytes(deltaChunk({ content: "ok" }, "stop")));
							controller.enqueue(sseBytes("[DONE]"));
							controller.close();
						},
					});
					return new Response(body, {
						status: 200,
						headers: { "content-type": "text/event-stream" },
					});
				}),
			},
		).result();

		expect(result.stopReason).toBe("stop");
		const parsedBody = JSON.parse(rawBody) as {
			tools: Array<{ function: { name: string; parameters: { properties: Record<string, unknown> } } }>;
		};
		const properties = parsedBody.tools[0]!.function.parameters.properties;
		expect(Object.hasOwn(properties, "__proto__")).toBe(true);
		expect(Object.getPrototypeOf(properties)).toBe(Object.prototype);
		expect(properties["__proto__"]).toEqual({ type: "string" });
		expect(properties.ok).toEqual({ type: "boolean" });
	});
});
