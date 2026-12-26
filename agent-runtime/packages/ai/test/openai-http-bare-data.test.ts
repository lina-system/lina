import { describe, expect, test } from "bun:test";
import { consumeOpenAISseStream } from "@lina-agent-runtime/ai/utils/openai-http";
import type { ServerSentEvent } from "@lina-agent-runtime/utils";

function makeByteStream(payload: string, chunkSize = payload.length || 1): ReadableStream<Uint8Array> {
	const bytes = new TextEncoder().encode(payload);
	return new ReadableStream<Uint8Array>({
		start(controller) {
			for (let offset = 0; offset < bytes.length; offset += chunkSize) {
				controller.enqueue(bytes.subarray(offset, Math.min(bytes.length, offset + chunkSize)));
			}
			controller.close();
		},
	});
}

async function runConsume(payload: string, options: { observe?: boolean; chunkSize?: number } = {}) {
	const chunks: unknown[] = [];
	const observed: ServerSentEvent[] = [];
	let doneCount = 0;
	let error: unknown;
	try {
		await consumeOpenAISseStream<unknown>(makeByteStream(payload, options.chunkSize), {
			onChunk: chunk => {
				chunks.push(chunk);
			},
			errorMessage: "idle",
			onDoneSentinel: () => {
				doneCount++;
			},
			onSseEvent: options.observe ? event => observed.push(event) : undefined,
		});
	} catch (err) {
		error = err;
	}
	return { chunks, observed, doneCount, error };
}

describe("consumeOpenAISseStream bare data lines (without colon)", () => {
	test("handles standalone bare data line without colon (with and without observer)", async () => {
		const payload = 'data\n\ndata: {"ok":true}\n\ndata';
		const noObs = await runConsume(payload, { chunkSize: 1 });
		expect(noObs.error).toBeUndefined();
		expect(noObs.chunks).toEqual([{ ok: true }]);

		const withObs = await runConsume(payload, { observe: true, chunkSize: 2 });
		expect(withObs.error).toBeUndefined();
		expect(withObs.chunks).toEqual([{ ok: true }]);
		expect(withObs.observed).toEqual([
			{ event: null, data: "", raw: ["data"] },
			{ event: null, data: '{"ok":true}', raw: ['data: {"ok":true}'] },
			{ event: null, data: "", raw: ["data"] },
		]);
	});

	test("joins bare data with empty data: lines in one event (both orders, with and without observer)", async () => {
		for (const payload of ["data: \ndata\n\n", "data\ndata:\n\n", "data\r\ndata: \r\n\r\n", "data\ndata:"]) {
			const noObs = await runConsume(payload, { chunkSize: 3 });
			expect(noObs.error).toBeInstanceOf(SyntaxError);
			expect(noObs.chunks).toEqual([]);

			const withObs = await runConsume(payload, { observe: true, chunkSize: 3 });
			expect(withObs.error).toBeInstanceOf(SyntaxError);
			expect(withObs.chunks).toEqual([]);
			expect(withObs.observed).toHaveLength(1);
			expect(withObs.observed[0]?.data).toBe("\n");
		}
	});

	test("joins bare data with data: [DONE] in one event instead of matching sentinel", async () => {
		for (const [payload, expectedData] of [
			["data: [DONE]\r\ndata\r\n\r\n", "[DONE]\n"],
			["data\rdata:[DONE]\r\r", "\n[DONE]"],
		] as const) {
			const noObs = await runConsume(payload);
			expect(noObs.doneCount).toBe(0);
			expect(noObs.error).toBeInstanceOf(SyntaxError);

			const withObs = await runConsume(payload, { observe: true });
			expect(withObs.doneCount).toBe(0);
			expect(withObs.error).toBeInstanceOf(SyntaxError);
			expect(withObs.observed).toEqual([
				{
					event: null,
					data: expectedData,
					raw: payload.includes("[DONE]\r\n") ? ["data: [DONE]", "data"] : ["data", "data:[DONE]"],
				},
			]);
		}
	});

	test("preserves bare data line when combined with JSON payload and onSseEvent observer", async () => {
		const payload = 'event: message\ndata: {"id":1}\ndata\n\n';
		const withObs = await runConsume(payload, { observe: true, chunkSize: 5 });
		expect(withObs.error).toBeUndefined();
		expect(withObs.chunks).toEqual([{ id: 1 }]);
		expect(withObs.observed).toEqual([
			{
				event: "message",
				data: '{"id":1}\n',
				raw: ["event: message", 'data: {"id":1}', "data"],
			},
		]);
	});
});
