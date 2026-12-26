import { afterEach, describe, expect, it } from "bun:test";
import * as net from "node:net";
import * as AIError from "@lina-agent-runtime/ai/error";
import { transportFetch } from "@lina-agent-runtime/ai/utils/transport-fetch";
import { buildModel } from "@lina-agent-runtime/catalog/build";

const model = buildModel({
	id: "claude-test",
	name: "Claude test",
	provider: "anthropic",
	api: "anthropic-messages",
	baseUrl: "https://api.anthropic.com",
	input: ["text"],
	contextWindow: 4096,
	maxTokens: 256,
	cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
});

const cleanups: (() => void)[] = [];
afterEach(() => {
	for (const cleanup of cleanups.splice(0)) cleanup();
});

/** Local upstream that hands over the socket of its first request and writes nothing by itself. */
async function upstream() {
	const requested = Promise.withResolvers<net.Socket>();
	const server = net.createServer(socket => {
		cleanups.push(() => socket.destroy());
		socket.on("error", () => {});
		socket.once("data", () => requested.resolve(socket));
	});
	cleanups.push(() => server.close());
	const listening = Promise.withResolvers<void>();
	server.once("error", listening.reject);
	server.listen(0, "127.0.0.1", listening.resolve);
	await listening.promise;
	return {
		url: `http://127.0.0.1:${(server.address() as net.AddressInfo).port}/v1/messages`,
		requested: requested.promise,
	};
}

// A body cut off mid-stream must reach the reader as a retryable socket close,
// or the session ends with no retry.
describe("coworkFetch premature response close", () => {
	it("surfaces a mid-body connection drop as a retryable socket close", async () => {
		const { url, requested } = await upstream();
		const responding = transportFetch(model, undefined)(url, { headers: { accept: "text/event-stream" } });
		const socket = await requested;
		const event = "event: ping\ndata: {}\n\n";
		socket.write(
			`HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n${event.length.toString(16)}\r\n${event}\r\n`,
		);
		const reader = (await responding).body!.getReader();
		expect(new TextDecoder().decode((await reader.read()).value)).toContain("event: ping");
		socket.destroy();
		const error = await reader.read().catch((reason: unknown) => reason);

		expect(error).toBeInstanceOf(Error);
		expect((error as Error).message).toContain("socket connection was closed unexpectedly");
		const finalized = await AIError.finalize(error, { api: "anthropic-messages", provider: "anthropic" });
		expect(finalized.stopReason).toBe("error");
		expect(AIError.retriable(finalized.id)).toBe(true);
	});
});

// The first-event watchdog aborts a request whose upstream never sent headers.
// Its reason must surface, or the turn hangs with no retry.
describe("coworkFetch abort before response headers", () => {
	it("rejects with the abort reason when the upstream never answers", async () => {
		const { url, requested } = await upstream();
		const controller = new AbortController();
		const responding = transportFetch(model, undefined)(url, {
			method: "POST",
			headers: { accept: "text/event-stream" },
			body: "{}",
			signal: controller.signal,
		}).then(
			() => "resolved",
			(reason: unknown) => reason,
		);
		const request = await requested;
		const closed = Promise.withResolvers<void>();
		request.once("close", () => closed.resolve());
		const reason = new Error("Anthropic stream timed out while waiting for the first event");
		controller.abort(reason);
		const outcome = await responding;
		await closed.promise;

		expect(outcome).toBe(reason);
		expect(request.destroyed).toBe(true);
	});
});
