/**
 * What the core answers: host tools run in the core, and "may I" is decided there. Each request
 * frame carries an id; the answer frame with the same id ends the wait.
 */
import type { AgentTool } from "@oh-my-pi/pi-agent-core";
import { normalizeSchemaForMCP } from "@oh-my-pi/pi-ai/utils/schema";
import type { TSchema } from "@oh-my-pi/pi-ai";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import { AgentRegistry } from "../packages/coding-agent/src/registry/agent-registry";
import { isAgentViewSession } from "../packages/coding-agent/src/session/agent-session-handle";
import { resolveToolTier } from "../packages/coding-agent/src/tools/approval";
import { recoverConflictUriPrefix } from "../packages/coding-agent/src/tools/conflict-detect";
import { expandPath } from "../packages/coding-agent/src/tools/path-utils";
import { isReadableUrlPath } from "../packages/coding-agent/src/tools/details/read";
import {
	type AskFrame,
	type EngineFrame,
	type HostToolSpec,
	sendFrame,
	type ToolResultFrame,
	type VerdictFrame,
} from "./frames";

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

/**
 * What the call touches, as the tool itself declares it for its own approval gate: the tier, and the
 * resolved files, folders or addresses it reports (`approvalCacheTargets`). The core judges these and
 * never the tool's argument syntax, which only the tool parses as it runs.
 */
function touched(tool: AgentTool, input: Record<string, unknown>): Pick<AskFrame, "tier" | "targets"> {
	const tier = resolveToolTier(tool, input);
	const reported = tool.name === "read" ? asReadRuns(input) : input;
	// Blank targets name nothing; the engine's own gate drops them too.
	const targets = (tool.approvalCacheTargets?.(reported) ?? []).filter(target => target.length > 0);
	// A read of a public page reports no target, since the engine's own gate leaves it ungated; the core judges
	// it by its address, which the read's own classifier names.
	if (
		targets.length === 0 &&
		tool.name === "read" &&
		typeof reported.path === "string" &&
		isReadableUrlPath(reported.path)
	) {
		targets.push(reported.path);
	}
	return targets.length > 0 ? { tier, targets } : { tier };
}

/**
 * The read's `path` as its execution rewrites it before it splits a list: a `file://` address expanded whole, and a
 * `<file>:conflict://N` address cut to the conflict. Its report splits first, so it could name other files.
 */
function asReadRuns(input: Record<string, unknown>): Record<string, unknown> {
	if (typeof input.path !== "string") return input;
	const expanded = input.path.startsWith("file://") ? expandPath(input.path) : input.path;
	return { ...input, path: recoverConflictUriPrefix(expanded).path };
}

/** Every tool call of the engine's own tools waits for the core's verdict; host tools are not asked about. */
export function createAskExtension(hostToolNames: ReadonlySet<string>, verdicts: Replies<VerdictFrame>): ExtensionFactory {
	return pi => {
		pi.on("tool_call", async (event, ctx) => {
			if (hostToolNames.has(event.toolName)) return undefined;
			// The event names the tool, not the object. Each session, a subagent's too, is registered under the id
			// its runner reports as `ctx.agent`, so this is the tool of the session that makes the call. Every
			// session here is local: subagents stay on the main thread.
			const session = AgentRegistry.global().get(ctx.agent.id)?.session;
			const tool = session && isAgentViewSession(session) ? session.getToolByName(event.toolName) : undefined;
			// A throw here is a block: the runner turns a failed handler into one.
			if (!tool) throw new Error(`no tool ${event.toolName} in the session of ${ctx.agent.id}`);
			const input = event.input as unknown as Record<string, unknown>;
			const answer = await verdicts.request(id => ({
				type: "ask",
				id,
				tool: event.toolName,
				arguments: input,
				...touched(tool, input),
			}));
			if (answer.verdict === "allow") return undefined;
			return { block: true, reason: answer.reason ?? "The core did not allow this tool call." };
		});
	};
}
