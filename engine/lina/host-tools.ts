/**
 * What the core answers: host tools run in the core, and "may I" is decided there. Each request
 * frame carries an id; the answer frame with the same id ends the wait.
 */
import { normalizeSchemaForMCP } from "@oh-my-pi/pi-ai/utils/schema";
import type { TSchema } from "@oh-my-pi/pi-ai";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import { type EngineFrame, type HostToolSpec, sendFrame, type ToolResultFrame, type VerdictFrame } from "./frames";

/** Requests sent to the core that wait for the frame with their id. */
export class Replies<T> {
	readonly #waiting = new Map<string, PromiseWithResolvers<T>>();
	readonly #prefix: string;
	#count = 0;

	constructor(prefix: string) {
		this.#prefix = prefix;
	}

	/** Sends the request built from a fresh id and waits for the reply with that id. */
	async request(build: (id: string) => EngineFrame, signal?: AbortSignal): Promise<T> {
		signal?.throwIfAborted();
		const id = `${this.#prefix}${++this.#count}`;
		const waiting = Promise.withResolvers<T>();
		this.#waiting.set(id, waiting);
		const onAbort = () => waiting.reject(signal?.reason);
		signal?.addEventListener("abort", onAbort, { once: true });
		try {
			sendFrame(build(id));
			return await waiting.promise;
		} finally {
			signal?.removeEventListener("abort", onAbort);
			this.#waiting.delete(id);
		}
	}

	/** A reply to a request that is no longer waiting (after a stop) is dropped. */
	deliver(id: string, reply: T): void {
		this.#waiting.get(id)?.resolve(reply);
	}

	cancelAll(reason: Error): void {
		for (const waiting of this.#waiting.values()) waiting.reject(reason);
	}
}

export function createHostTools(specs: readonly HostToolSpec[], results: Replies<ToolResultFrame>): CustomTool[] {
	return specs.map(spec => ({
		name: spec.name,
		label: spec.name,
		description: spec.description,
		parameters: normalizeSchemaForMCP(spec.parameters) as TSchema,
		// The core runs a host tool itself and decides whether it may run; the engine does not ask again.
		approval: "read",
		strict: false,
		async execute(_toolCallId, params, _onUpdate, _ctx, signal) {
			const result = await results.request(
				id => ({ type: "tool_call", id, tool: spec.name, arguments: params as unknown as Record<string, unknown> }),
				signal,
			);
			return { content: [{ type: "text", text: result.text }], isError: result.is_error };
		},
	}));
}

/** Every tool call of the engine's own tools waits for the core's verdict; host tools are not asked about. */
export function createAskExtension(hostToolNames: ReadonlySet<string>, verdicts: Replies<VerdictFrame>): ExtensionFactory {
	return pi => {
		pi.on("tool_call", async event => {
			if (hostToolNames.has(event.toolName)) return undefined;
			const answer = await verdicts.request(id => ({
				type: "ask",
				id,
				tool: event.toolName,
				arguments: event.input as unknown as Record<string, unknown>,
			}));
			if (answer.verdict === "allow") return undefined;
			return { block: true, reason: answer.reason ?? "The core did not allow this tool call." };
		});
	};
}
