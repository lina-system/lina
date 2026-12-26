import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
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

/** The default Anthropic transport, built per call so it picks up the replaced global fetch. */
const anthropicFetch: FetchImpl = (input, init) => transportFetch(model, undefined)(input, init);

/** Anthropic inference goes out through the global fetch, which is the one that honors a `proxy` option. */
describe("coworkFetch proxy handling", () => {
	const nativeFetch = globalThis.fetch;
	let calls: Array<{ url: string; proxy: unknown }>;

	beforeEach(() => {
		calls = [];
		globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
			calls.push({
				url: input instanceof Request ? input.url : String(input),
				proxy: (init as { proxy?: unknown } | undefined)?.proxy,
			});
			return new Response("ok");
		}) as typeof globalThis.fetch;
	});

	afterEach(() => {
		globalThis.fetch = nativeFetch;
	});

	it("delegates a proxied request to the global fetch, proxy option intact", async () => {
		const response = await anthropicFetch("https://api.anthropic.com/v1/messages", {
			method: "POST",
			headers: { "content-type": "application/json" },
			body: "{}",
			proxy: "http://127.0.0.1:24560",
		} as RequestInit);

		expect(await response.text()).toBe("ok");
		expect(calls).toHaveLength(1);
		expect(calls[0].url).toBe("https://api.anthropic.com/v1/messages");
		expect(calls[0].proxy).toBe("http://127.0.0.1:24560");
	});

	it.each([
		["Request-object input", () => anthropicFetch(new Request("https://api.anthropic.com/v1/messages"))],
		[
			"non-https targets",
			() => anthropicFetch("http://api.anthropic.com/v1/messages", { headers: { accept: "*/*" } }),
		],
	])("delegates %s to the global fetch", async (_label, send) => {
		await send();
		expect(calls).toHaveLength(1);
	});
});
