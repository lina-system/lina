import { describe, expect, it } from "bun:test";
import { type OpenAIResponsesOptions, streamOpenAIResponses } from "@lina-agent-runtime/ai/providers/openai-responses";
import { configureProviderStoreResponses } from "@lina-agent-runtime/ai/providers/openai-responses-state";
import type { Context, FetchImpl, Model } from "@lina-agent-runtime/ai/types";
import { type ResponsesWireEvent, sse, textEvents } from "./fixtures/openai-responses-server";
import { withEnv } from "./helpers";
import { scriptedFetch, type WireItem } from "./helpers/tai4";
import { modelFixture } from "./helpers/uai9";

const SOCKET_CLOSE =
	"The socket connection was closed unexpectedly. For more information, pass `verbose: true` in the second argument to fetch()";

/** `muse-code` is the host whose rule allows stored responses; `openai` never offers them for recovery. */
function responsesModel(provider: "muse-code" | "openai"): Model<"openai-responses"> {
	return modelFixture({
		id: provider === "muse-code" ? "muse-spark-1.3" : "gpt-5",
		api: "openai-responses",
		provider,
		baseUrl: provider === "muse-code" ? "https://api.meta.ai/v1" : "https://api.openai.com/v1",
		reasoning: true,
	});
}

interface DropOptions {
	/** Answer text already visible to the client before the drop. */
	committedText?: string;
}

/**
 * SSE body that delivers the created event and partial reasoning on the first read, then fails
 * the next read like a socket dropped mid-body. Pull-driven, so the drop is ordered by the consumer.
 */
function dyingSseBody(responseId: string, { committedText }: DropOptions) {
	const reasoning = { id: "rs_1", type: "reasoning", summary: [] };
	const frames: ResponsesWireEvent[] = [
		{ type: "response.created", response: { id: responseId, status: "in_progress", output: [] } },
		{ type: "response.output_item.added", output_index: 0, item: reasoning },
		{ type: "response.reasoning_summary_text.delta", output_index: 0, item_id: "rs_1", delta: "partial plan" },
	];
	// Added message, content part, and text delta, after the reasoning item.
	if (committedText !== undefined)
		frames.push(
			...textEvents(committedText, "draft")
				.slice(1, 4)
				.map(event => ({ ...event, output_index: 1 })),
		);
	const payload = new TextEncoder().encode(frames.map(frame => `data: ${JSON.stringify(frame)}\n\n`).join(""));
	let delivered = false;
	return new ReadableStream<Uint8Array>({
		pull(controller) {
			if (delivered) return controller.error(new Error(SOCKET_CLOSE));
			delivered = true;
			controller.enqueue(payload);
		},
	});
}

const context: Context = { messages: [{ role: "user", content: "hi", timestamp: 1 }], tools: [] };
// Transient-retry backoff goes through the injectable wait seam.
const noWait = async (): Promise<void> => {};

/** Streams one turn whose POST drops mid-body. Returns the result and the request log. */
async function runDrop(provider: "muse-code" | "openai", options: Partial<OpenAIResponsesOptions> & DropOptions = {}) {
	const { committedText, ...streamOptions } = options;
	const postBodies: WireItem[] = [];
	const gets: string[] = [];
	const fetch = (async (url: unknown, init?: RequestInit) => {
		const target = String(url);
		if (target.endsWith("/responses")) {
			postBodies.push(JSON.parse(String(init?.body)));
			const body = dyingSseBody("resp_resume", { committedText });
			return new Response(body, { headers: { "content-type": "text/event-stream" } });
		}
		gets.push(target);
		return new Response("", { status: 404 });
	}) as FetchImpl;
	const result = await streamOpenAIResponses(responsesModel(provider), context, {
		fetch,
		apiKey: "test-key",
		providerRetryWait: noWait,
		...streamOptions,
	}).result();
	return { result, postBodies, gets };
}

describe("openai-responses socket-drop resume", () => {
	// A delta-only consumer cannot retract rendered text, so a drop after visible text is not replayed.
	it.each([["once answer text already reached the client", { committedText: "draft" }, 0]] as const)(
		"keeps the socket failure and the dead partial %s",
		async (_label, options, getCount) => {
			const { result, postBodies, gets } = await runDrop("muse-code", { storeResponses: true, ...options });
			expect(result.stopReason).toBe("error");
			expect(result.errorMessage).toMatch(/socket connection was closed/);
			expect(postBodies).toHaveLength(1);
			expect(gets).toHaveLength(getCount);
			// The dead partial is restored for the caller's retry policy.
			expect(result.content).toContainEqual(expect.objectContaining({ type: "thinking", thinking: "partial plan" }));
		},
	);

	// Official OpenAI stores a run only when stateful chaining forces `store: true`.
	it.each([
		["a non-storing request", {}, false],
		["stateful chaining forcing store", { sessionId: "stateful-session", providerSessionState: new Map() }, true],
	] as const)("never polls a non-storing host for %s", async (_label, options, store) => {
		const { result, postBodies, gets } = await runDrop("openai", options);
		expect(postBodies[0]).toMatchObject({ store });
		expect(result.stopReason).toBe("error");
		expect(gets).toEqual([]);
	});

	it.each([
		["stays off by default", undefined, undefined, undefined, false],
		["lets PI_MUSE_STORE_RESPONSES=0 override the host default", "0", true, undefined, false],
		["lets the option override PI_MUSE_STORE_RESPONSES", "1", undefined, false, false],
	] as const)("storage %s", async (_label, env, hostDefault, storeResponses, stored) => {
		// Privacy: storage is opt-in. Off sends `store: false`.
		configureProviderStoreResponses(hostDefault === undefined ? undefined : { "muse-code": hostDefault });
		try {
			await withEnv({ PI_MUSE_STORE_RESPONSES: env }, async () => {
				const { result, postBodies, gets } = await runDrop("muse-code", { storeResponses });
				expect(postBodies[0]).toMatchObject({ store: stored });
				expect(result.stopReason).toBe(stored ? "stop" : "error");
				expect(gets.length > 0).toBe(stored);
			});
		} finally {
			configureProviderStoreResponses(undefined);
		}
	});

	it("keeps storage off across chained stateful turns and the strict-tools fallback", async () => {
		// Chaining forces `store: true` and the strict-tools fallback re-applies it; storage left off
		// must win on every request. A storing host with strict tool schemas exercises the fallback.
		await withEnv({ PI_MUSE_STORE_RESPONSES: undefined }, async () => {
			// Reject strict tool schemas once so the fallback rebuilds the params.
			const message = "Invalid schema for function 'lookup': strict mode unsupported";
			const { fetch, bodies } = scriptedFetch(
				() => Response.json({ error: { message } }, { status: 400 }),
				() => sse(textEvents("ok", "resp_optout_1")),
				() => sse(textEvents("ok", "resp_optout_2")),
			);
			const base = responsesModel("muse-code");
			const model: Model<"openai-responses"> = { ...base, compat: { ...base.compat, supportsStrictMode: true } };
			const parameters = { type: "object", properties: { q: { type: "string" } }, required: ["q"] } as never;
			const tools: Context["tools"] = [{ name: "lookup", description: "Look something up", parameters }];
			const options = {
				fetch,
				apiKey: "test-key",
				providerRetryWait: noWait,
				statefulResponses: true,
				sessionId: "optout-session",
				providerSessionState: new Map(),
			};
			const hi = { role: "user" as const, content: "hi", timestamp: 1 };
			const first = await streamOpenAIResponses(model, { messages: [hi], tools }, options).result();
			// A second turn on the same session is where chaining would add `previous_response_id`.
			const again = { role: "user" as const, content: "again", timestamp: 2 };
			await streamOpenAIResponses(model, { messages: [hi, first, again], tools }, options).result();

			// The strict request, the non-strict fallback retry, and the second turn's request.
			const strictFlags = bodies.map(body => (body.tools as Array<{ strict?: boolean }>)[0].strict);
			expect(strictFlags[0]).toBe(true);
			expect(strictFlags.slice(1).every(strict => strict !== true)).toBe(true);
			expect(bodies.some(body => Array.isArray(body.input) && body.input.length > 1)).toBe(true);
			for (const body of bodies) {
				expect(body.store).toBe(false);
				expect(body.previous_response_id).toBeUndefined();
			}
		});
	});
});
