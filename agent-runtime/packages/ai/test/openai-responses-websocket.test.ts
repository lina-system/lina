import { afterEach, describe, expect, it, spyOn } from "bun:test";
import { streamOpenAIResponses, type OpenAIResponsesOptions } from "@lina-agent-runtime/ai/providers/openai-responses";
import type { AssistantMessage, Context, Model, ProviderSessionState } from "@lina-agent-runtime/ai/types";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { endpoint as createEndpoint, type EndpointSetup, sse, textEvents } from "./fixtures/openai-responses-server";

const resources: Array<() => Promise<void>> = [];
afterEach(async () => {
	for (const dispose of resources.splice(0)) await dispose();
});

/** Loopback endpoint plus a provider session and a call helper. */
function endpoint(setup?: EndpointSetup) {
	const wire = createEndpoint(undefined, setup);
	const providerSessionState = new Map<string, ProviderSessionState>();
	const model: Model<"openai-responses"> = {
		...getBundledModel("openai", "gpt-5-mini"),
		baseUrl: `http://127.0.0.1:${wire.server.port}/v1`,
	};
	const context: Context = { messages: [{ role: "user", content: "Hello", timestamp: 1 }] };
	const options = {
		apiKey: "test-key",
		sessionId: "main",
		providerSessionState,
		streamFirstEventTimeoutMs: 1000,
		streamIdleTimeoutMs: 1000,
	};
	resources.push(async () => {
		for (const state of providerSessionState.values()) state.close();
		await wire.server.stop(true);
	});
	return {
		...wire,
		providerSessionState,
		model,
		run: (extra: OpenAIResponsesOptions = {}, target = model) =>
			streamOpenAIResponses(target, context, { ...options, ...extra }).result(),
		counts: () => ({ ws: wire.requests.length, upgrades: wire.upgrades.length, http: wire.httpRequests.length }),
	};
}

const emptyCompleted = (id: string) => ({
	type: "response.completed",
	response: { id, status: "completed", output: [], usage: { input_tokens: 0, output_tokens: 0 } },
});

const textResult = (text: string) => ({ stopReason: "stop", content: [{ type: "text", text }] });

function expectText(result: AssistantMessage | undefined, text: string): void {
	expect(result).toMatchObject(textResult(text));
}

/** Real time plus an adjustable offset, restored after the test. */
function shiftClock() {
	const real = Date.now.bind(Date);
	const state = { offset: 0 };
	const clock = spyOn(Date, "now").mockImplementation(() => real() + state.offset);
	resources.push(async () => {
		clock.mockRestore();
	});
	return state;
}

const denyPayload = () => {
	throw new Error("payload denied by caller");
};
/** [name, options, stop reason, error message, upgrades]; the payload hook still runs exactly once. */
const localRejections: Array<[string, OpenAIResponsesOptions, string, string, number]> = [
	["an already-aborted signal", { signal: AbortSignal.abort() }, "aborted", "aborted", 0],
	["a throwing payload hook", { onPayload: denyPayload }, "error", "payload denied by caller", 0],
];

// These tests exercise the public provider stream against a real Bun HTTP endpoint.
describe("standard OpenAI Responses WebSocket opt-in", () => {
	it.each(localRejections)("settles %s locally", async (_name, extra, stopReason, message, upgrades) => {
		const f = endpoint();
		let payloadCalls = 0;
		const onPayload: OpenAIResponsesOptions["onPayload"] = (payload, model) => {
			payloadCalls++;
			return extra.onPayload?.(payload, model);
		};
		const result = await f.run({ ...extra, onPayload });
		expect(result).toMatchObject({ stopReason, errorMessage: expect.stringContaining(message) });
		expect(payloadCalls).toBe(1);
		expect(f.counts()).toEqual({ ws: 0, upgrades, http: 0 });
	});

	it("finishes response.done even when local handling crosses the first-event deadline", async () => {
		const clock = shiftClock();
		const wire = endpoint({
			httpResponse: () => sse([{ ...textEvents("HTTP", "resp_done").at(-1), type: "response.done" }]),
		});
		const f = { ...wire, requests: wire.httpRequests };
		const result = await f.run({
			streamIdleTimeoutMs: 5000,
			onSseEvent: event => {
				if (event.event === "response.done") clock.offset += 2000;
			},
		});
		expect(result).toMatchObject({ stopReason: "stop", responseId: "resp_done", usage: { input: 5 } });
		expect(f.requests).toHaveLength(1);
	});

	it("does not recreate a provider session the host retired while retrying an empty completion", async () => {
		const f = endpoint({
			httpResponse: (_body, index) => {
				if (index > 1) return sse(textEvents("HTTP RETRIED", "retried"));
				// The host retires the session mid-request (a model switch); the retry must not re-create it.
				f.providerSessionState.clear();
				return sse([emptyCompleted("empty_http")]);
			},
		});
		expectText(await f.run({ preferWebsockets: false, providerRetryWait: async () => {} }), "HTTP RETRIED");
		expect(f.httpRequests).toHaveLength(2);
		expect(f.providerSessionState.size).toBe(0);
	});

	it("opts out of stream obfuscation over HTTP while preserving payload hooks", async () => {
		const f = endpoint();
		const model = { ...f.model, compat: { ...f.model.compat, supportsObfuscationOptOut: true } };
		const hooks: OpenAIResponsesOptions = {
			extraBody: { custom_gateway_field: "same" },
			onPayload: payload => ({ ...(payload as object), metadata: { source: "hook" } }),
		};
		expectText(await f.run({ ...hooks, preferWebsockets: false }, model), "HTTP");
		const shared = { custom_gateway_field: "same", metadata: { source: "hook" } };
		expect(f.httpRequests[0]).toMatchObject({ ...shared, stream: true });
		expect(f.httpRequests[0]?.stream_options).toMatchObject({ include_obfuscation: false });
	});
});
