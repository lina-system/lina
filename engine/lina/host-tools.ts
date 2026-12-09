/**
 * What the core answers: host tools run in the core, and "may I" is decided there. Each request
 * frame carries an id; the answer frame with the same id ends the wait.
 */
import * as path from "node:path";
import type { AgentTool } from "@oh-my-pi/pi-agent-core";
import { prompt } from "@oh-my-pi/pi-utils";
import { normalizeSchemaForMCP } from "@oh-my-pi/pi-ai/utils/schema";
import type { TSchema } from "@oh-my-pi/pi-ai";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import type { BashToolResultEvent } from "../packages/coding-agent/src/extensibility/shared-events";
import { resolveLocalRoot } from "../packages/coding-agent/src/internal-urls/local-root";
import { AgentRegistry } from "../packages/coding-agent/src/registry/agent-registry";
import { isAgentViewSession } from "../packages/coding-agent/src/session/agent-session-handle";
import { resolveToolTier } from "../packages/coding-agent/src/tools/approval";
import { isReadableUrlPath } from "../packages/coding-agent/src/tools/details/read";
import { earlierCalls, OBSERVED_BY } from "../packages/coding-agent/src/tools/earlier-calls";
import type { SearchGate, SearchGateRequest } from "../packages/coding-agent/src/tools/search-gate";
import { TOOL_TIMEOUTS } from "../packages/coding-agent/src/tools/tool-timeouts";
import {
	type AskFrame,
	type EngineFrame,
	type HostToolSpec,
	type MaskedFrame,
	sendFrame,
	type ToolResultFrame,
	type VerdictFrame,
} from "./frames";
import pastTheLimit from "./past-the-limit.md" with { type: "text" };
import scratchOnly from "./scratch-only.md" with { type: "text" };
import searchLeftOut from "./search-left-out.md" with { type: "text" };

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
		// The core refuses what its schema does not allow. The engine would otherwise take such an argument out, or
		// turn a list or object into its JSON text for a string, and run the call, and the model would not be told.
		refuseUnknownArgs: true,
		// The model is offered it in every request: a discoverable tool is named only by the engine's own system prompt,
		// which the core's prompt replaces.
		loadMode: "essential",
		async execute(toolCallId, params, _onUpdate, ctx, signal) {
			// The core runs the call, and a call may read what a command or write of the same reply leaves (a `file`
			// source of `secrets`), so it is ordered after them as the engine's own reads are. Calls that only read
			// start at once. A steer that skips waiting calls or a stop ends the wait before the frame is sent.
			await earlierCalls(ctx, signal, OBSERVED_BY.read);
			const result = await results.request(
				id => ({
					type: "tool_call",
					id,
					call: toolCallId,
					tool: spec.name,
					arguments: params as unknown as Record<string, unknown>,
				}),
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
	// Blank targets name nothing; the engine's own gate drops them too.
	const targets = (tool.approvalCacheTargets?.(input) ?? []).filter(target => target.length > 0);
	// A read of a public page reports no target, since the engine's own gate leaves it ungated; the core judges
	// it by its address, which the read's own classifier names.
	if (
		targets.length === 0 &&
		tool.name === "read" &&
		typeof input.path === "string" &&
		isReadableUrlPath(input.path)
	) {
		targets.push(input.path);
	}
	return targets.length > 0 ? { tier, targets } : { tier };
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
			const server = (tool as { mcpServerName?: unknown }).mcpServerName;
			const answer = await verdicts.request(id => ({
				type: "ask",
				id,
				call: event.toolCallId,
				tool: event.toolName,
				arguments: input,
				...touched(tool, input),
				...(typeof server === "string" ? { server } : {}),
			}));
			if (answer.verdict === "allow") return undefined;
			return { block: true, reason: answer.reason ?? "The core did not allow this tool call." };
		});
	};
}

/**
 * The core judged the folder a search walks, and the search then read every file below it. Before the search shows
 * anything, each file it found a match in goes to the core as the one target of an `ask` of the same call, as a read
 * of that file would, and the matches of a file the core blocks stay out of the result. The files are asked about
 * together first, since nearly every search finds none the core blocks, and a blocked group is halved until the
 * blocked files are known.
 */
export function createSearchGate(verdicts: Replies<VerdictFrame>): SearchGate {
	const blocked = async (request: SearchGateRequest, files: readonly string[]): Promise<string[]> => {
		const answer = await verdicts.request(id => ({
			type: "ask",
			id,
			call: request.call,
			tool: request.tool,
			arguments: request.input as Record<string, unknown>,
			tier: "read",
			targets: [...files],
		}));
		if (answer.verdict === "allow") return [];
		if (files.length === 1) return [...files];
		const half = files.length >> 1;
		const halves = await Promise.all([blocked(request, files.slice(0, half)), blocked(request, files.slice(half))]);
		return halves.flat();
	};
	return async request => {
		const refused = new Set(await blocked(request, [...request.files.keys()]));
		if (refused.size === 0) return { refused };
		let matches = 0;
		for (const file of refused) matches += request.files.get(file) ?? 0;
		return { refused, note: prompt.render(searchLeftOut, { matches, files: refused.size }).trim() };
	};
}

/**
 * How long a result waits for the core's `masked`. Shorter than the engine's own limit for a result handler (30 s),
 * after which the engine would hand the model the result as the tool wrote it.
 */
const MASK_WAIT_MS = 20_000;

const NOT_MASKED = "The result of this call is not shown: the core did not redact it.";

/**
 * A saved output that a result names (`local://12.log`). The engine numbers these files and gives them no other name,
 * so no other file of the session, a plan among them, is ever written back.
 */
const SAVED = /local:\/\/(\d+\.log)(?![\w\-/]|\.\w)/g;

/** The largest saved file sent whole as one `mask`: a `bash` output is saved up to 20 MiB, a frame may be 64 MiB. */
const SAVED_MAX_BYTES = 24 << 20;

const NOT_SAVED = "This output is not kept: the core did not redact it.\n";

/**
 * A tool that cannot show its output whole saves it to a file of the session as it runs, before the core masks the
 * result, and names the file in the result. Each file a result names gets the core's mask of its whole text before
 * the result reaches the model, so a private key block is masked whatever line the result was cut at. A file the core
 * did not redact keeps one sentence that says so. A file that is not text is left as it is, and so is one unchanged
 * since it was masked here.
 */
async function maskSaved(
	texts: readonly string[],
	folder: string,
	masks: Replies<MaskedFrame>,
	done: Map<string, number>,
): Promise<void> {
	const names = new Set(texts.flatMap(text => Array.from(text.matchAll(SAVED), match => match[1]!)));
	// One wait for all the files, so a result that names several still ends within the limit for a result handler.
	const wait = AbortSignal.timeout(MASK_WAIT_MS);
	for (const name of names) {
		const file = path.resolve(folder, name);
		if (!file.startsWith(folder + path.sep)) continue;
		let bytes: Uint8Array;
		try {
			const stat = await Bun.file(file).stat();
			if (!stat.isFile() || done.get(file) === stat.mtimeMs) continue;
			bytes = await Bun.file(file).bytes();
		} catch {
			continue;
		}
		let text: string;
		try {
			text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
		} catch {
			continue;
		}
		let masked = NOT_SAVED;
		if (bytes.length <= SAVED_MAX_BYTES) {
			try {
				const answer = await masks.request(id => ({ type: "mask", id, texts: [text] }), wait);
				if (answer.texts.length === 1) masked = answer.texts[0]!;
			} catch {}
		}
		if (masked !== text) await Bun.write(file, masked);
		done.set(file, (await Bun.file(file).stat()).mtimeMs);
	}
}

/**
 * Every result of the engine's own tools reaches the model as the core redacted it, a subagent's too. A host
 * tool's result is the core's own text. A result the core did not redact is replaced whole.
 */
export function createMaskExtension(
	hostToolNames: ReadonlySet<string>,
	masks: Replies<MaskedFrame>,
	given: boolean,
): ExtensionFactory {
	const maskedFiles = new Map<string, number>();
	return pi => {
		pi.on("tool_result", async (event, ctx) => {
			if (hostToolNames.has(event.toolName)) return undefined;
			const texts = event.content.flatMap(part => (part.type === "text" ? [part.text] : []));
			if (texts.length === 0) return undefined;
			// A tool's details stay in the session's lines, which the core stores: a command's trace can hold what it
			// printed, and a read's what the file held, a value the session's commands were `given` among it. So each
			// string in them is masked with the texts, as a text of its own: in the JSON of the details a value would
			// be escaped and no longer match. Without given values only a command's details are, as before.
			const details = event.toolName === "bash" || given ? event.details : undefined;
			const leaves = details === undefined ? [] : strings(details);
			const sent = [...texts, ...leaves];
			// Together, so both waits fit in the engine's limit for a result handler.
			const saved = maskSaved(sent, resolveLocalRoot(ctx.sessionManager), masks, maskedFiles);
			try {
				const [answer] = await Promise.all([
					masks.request(id => ({ type: "mask", id, texts: sent }), AbortSignal.timeout(MASK_WAIT_MS)),
					saved,
				]);
				if (answer.texts.length !== sent.length) throw new Error("masked does not answer every text");
				let next = 0;
				const masked = () => answer.texts[next++]!;
				return {
					content: event.content.map(part => (part.type === "text" ? { ...part, text: masked() } : part)),
					...(details !== undefined && { details: withStrings(details, masked) }),
				};
			} catch {
				return {
					content: [{ type: "text", text: NOT_MASKED }],
					...(details !== undefined && { details: {} }),
					isError: true,
				};
			}
		});
	};
}

/** Each string `value` holds under a string key, depth first: the order {@link withStrings} puts them back in. */
function strings(value: unknown, found: string[] = []): string[] {
	if (typeof value === "string") found.push(value);
	else if (Array.isArray(value)) for (const item of value) strings(item, found);
	else if (value !== null && typeof value === "object") for (const item of Object.values(value)) strings(item, found);
	return found;
}

/**
 * `value` with each of its strings under a string key replaced by the next of `next`, in the order {@link strings}
 * takes them. What an object holds under a symbol, as a read's originals for its `read` frame, which never reaches a
 * session line, stays as it is.
 */
function withStrings(value: unknown, next: () => string): unknown {
	if (typeof value === "string") return next();
	if (Array.isArray(value)) return value.map(item => withStrings(item, next));
	if (value !== null && typeof value === "object") {
		const replaced: Record<string | symbol, unknown> = Object.fromEntries(
			Object.entries(value).map(([key, item]) => [key, withStrings(item, next)]),
		);
		for (const key of Object.getOwnPropertySymbols(value)) replaced[key] = (value as Record<symbol, unknown>)[key];
		return replaced;
	}
	return value;
}

/** What the model reads when the core's tool limit ended a command, as a call the limit ends on the core's own loop. */
const PAST_THE_LIMIT = pastTheLimit.trim();

/**
 * The `timeout` a `bash` call runs with under the tool limit, or `undefined` to run it as asked: one above the limit,
 * or 0 (no deadline), becomes the limit, and so does none when the engine's own default is longer. A shorter one
 * stays the model's.
 */
export function limitedTimeout(asked: unknown, limit: number): number | undefined {
	if (asked === undefined) return TOOL_TIMEOUTS.bash.default > limit ? limit : undefined;
	if (typeof asked !== "number") return undefined;
	return asked === 0 || asked > limit ? limit : undefined;
}

/**
 * The core's tool limit (`open.tool_limit`) bounds every `bash` command of the session and of its subagents, and
 * nothing else. The call runs with the bounded `timeout`; every `tool_call` handler sees the model's own arguments,
 * so the `ask` the core judges shows what the model asked. A command the limit ended says only that it timed out:
 * its result also says that the limit ended it and where long work goes.
 */
export function createToolLimitExtension(limit: number): ExtensionFactory {
	return pi => {
		if (limit === 0) return;
		pi.on("tool_call", event => {
			if (event.toolName !== "bash") return undefined;
			const timeout = limitedTimeout(event.input.timeout, limit);
			return timeout === undefined ? undefined : { input: { ...event.input, timeout } };
		});
		pi.on("tool_result", event => {
			if (event.toolName !== "bash") return undefined;
			const { details } = event as BashToolResultEvent;
			if (!details?.timedOut || details.timeoutSeconds !== limit) return undefined;
			return { content: [...event.content, { type: "text", text: PAST_THE_LIMIT }] };
		});
	};
}

/** What the model reads when a command's write was refused: where it may write, and what to do with the rest. */
const SCRATCH_ONLY = scratchOnly.trim();

/**
 * Where the core holds a command's writes to its scratch folder (`LINA_WRITE_ROOT`), a refused write shows as the
 * operating system's "Permission denied", which names no reason. The result of such a command says the reason too.
 */
export function createScratchNoteExtension(): ExtensionFactory {
	return pi => {
		if (!process.env.LINA_WRITE_ROOT) return;
		pi.on("tool_result", event => {
			if (event.toolName !== "bash") return undefined;
			const refused = event.content.some(part => part.type === "text" && part.text.includes("Permission denied"));
			return refused ? { content: [...event.content, { type: "text", text: SCRATCH_ONLY }] } : undefined;
		});
	};
}
