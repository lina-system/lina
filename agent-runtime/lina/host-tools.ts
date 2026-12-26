/** Host tools and core approval/redaction extensions over wire frames. */
import { isUtf8 } from "node:buffer";
import type { Dirent } from "node:fs";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import type { TSchema } from "@lina-agent-runtime/ai";
import { normalizeSchemaForMCP } from "@lina-agent-runtime/ai/utils/schema";
import { isEnoent, prompt } from "@lina-agent-runtime/utils";
import type { CustomTool } from "../packages/coding-agent/src/extensibility/custom-tools/types";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import type { BashToolResultEvent, ToolResultEvent } from "../packages/coding-agent/src/extensibility/shared-events";
import { resolveLocalUrlToPath } from "../packages/coding-agent/src/internal-urls/local-protocol";
import { type LocalProtocolOptions, resolveLocalRoot } from "../packages/coding-agent/src/internal-urls/local-root";
import { AgentRegistry } from "../packages/coding-agent/src/registry/agent-registry";
import { isAgentViewSession } from "../packages/coding-agent/src/session/agent-session-handle";
import type { ArtifactManagerApi, KeepText } from "../packages/coding-agent/src/session/artifacts";
import { resolveToolTier } from "../packages/coding-agent/src/tools/approval";
import { approvalCacheKeyForPath } from "../packages/coding-agent/src/tools/approval-cache";
import { isReadableUrlPath, type ReadToolDetails } from "../packages/coding-agent/src/tools/details/read";
import { kReadOriginals, type WithReadOriginals } from "../packages/coding-agent/src/tools/details/read-originals";
import { readDetailsLinkPath } from "../packages/coding-agent/src/tools/read";
import {
	earlierCalls,
	isFileTouching,
	OBSERVED_BY,
	touchesArtifactsDir,
} from "../packages/coding-agent/src/tools/earlier-calls";
import { holdJudged, releaseJudged } from "../packages/coding-agent/src/tools/judged-targets";
import type { SearchGate, SearchGateRequest } from "../packages/coding-agent/src/tools/search-gate";
import { TOOL_TIMEOUTS } from "../packages/coding-agent/src/tools/tool-timeouts";
import { type Discovery, isToolSearch, kDiscovery } from "./tool-search";
import {
	type EngineFrame,
	type HostToolSpec,
	type MaskedFrame,
	type MaskQuote,
	sendFrame,
	type ToolResultFrame,
	type VerdictFrame,
} from "./frames";
import type { WithMcpOriginal } from "./mcp";
import type { Parts } from "./parts";
import type { SessionFolderGuard } from "./session-guard";
import type { SubagentGate } from "./subagents";
import pastTheLimit from "./past-the-limit.md" with { type: "text" };
import scratchOnly from "./scratch-only.md" with { type: "text" };
import searchLeftOut from "./search-left-out.md" with { type: "text" };
import subagentDepth from "./subagent-depth.md" with { type: "text" };
import taskTurnSpent from "./task-turn-spent.md" with { type: "text" };

export class Replies<T> {
	readonly #waiting = new Map<string, PromiseWithResolvers<T>>();
	readonly #prefix: string;
	#count = 0;
	constructor(prefix: string) {
		this.#prefix = prefix;
	}

	async request(build: (id: string) => EngineFrame, signal?: AbortSignal): Promise<T> {
		signal?.throwIfAborted();
		const id = `${this.#prefix}${++this.#count}`,
			waiting = Promise.withResolvers<T>();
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
	deliver(id: string, reply: T): void {
		this.#waiting.get(id)?.resolve(reply);
	}
	cancelAll(reason: Error): void {
		for (const waiting of this.#waiting.values()) waiting.reject(reason);
	}
}

/** The core's tools; a subagent's calls of them are marked, so the core holds them to what a subagent may use. */
export function createHostTools(
	specs: readonly HostToolSpec[],
	results: Replies<ToolResultFrame>,
	subagent?: true,
): CustomTool[] {
	return specs.map(spec => ({
		name: spec.name,
		label: spec.name,
		description: spec.description,
		parameters: normalizeSchemaForMCP(spec.parameters) as TSchema,
		approval: "read",
		strict: false,
		refuseUnknownArgs: true,
		loadMode: spec.load_mode,
		async execute(toolCallId, params, _onUpdate, ctx, signal) {
			await earlierCalls(ctx, signal, OBSERVED_BY.read);
			const result = await results.request(
				id => ({
					type: "tool_call",
					id,
					call: toolCallId,
					tool: spec.name,
					arguments: params as unknown as Record<string, unknown>,
					...(subagent && { subagent }),
				}),
				signal,
			);
			return {
				content: [
					{ type: "text", text: result.text },
					...(result.note === undefined ? [] : [{ type: "text" as const, text: result.note }]),
				],
				isError: result.is_error,
			};
		},
	}));
}

const LOCAL = "local://";

/** The file a `local://` target names, which the core's read rules can judge; any other target, or one that leaves the root, as given. */
function localFile(options: LocalProtocolOptions, target: string): string {
	if (!target.startsWith(LOCAL)) return target;
	try {
		const file = resolveLocalUrlToPath(target, options);
		return file === resolveLocalRoot(options) ? target : approvalCacheKeyForPath(file);
	} catch {
		// A name the handler refuses: `read` also sends its whole list as one name, whose parts it names besides.
		const root = resolveLocalRoot(options);
		const file = path.resolve(root, target.slice(LOCAL.length));
		return file.startsWith(root + path.sep) ? approvalCacheKeyForPath(file) : target;
	}
}

export function createAskExtension(
	hostToolNames: ReadonlySet<string>,
	verdicts: Replies<VerdictFrame>,
	gate: SubagentGate,
): ExtensionFactory {
	return pi => {
		// A subagent and the session can carry the same call id, so a call is keyed by its agent as well.
		const key = (agent: string, call: string) => `${agent}\0${call}`;
		// The core's note on an allowed call follows that call's result.
		const notes = new Map<string, string>();
		pi.on("tool_result", (event, ctx) => {
			const k = key(ctx.agent.id, event.toolCallId),
				note = notes.get(k);
			if (note === undefined) return undefined;
			notes.delete(k);
			return { content: [...event.content, { type: "text", text: note }] };
		});
		// A call that fails before its `tool_call` hook (an unknown tool, arguments its schema refuses) asks the core
		// nothing, so its end is told to the core, which counts it as it counts the others (docs/core/engine.md).
		const hooked = new Set<string>(),
			unasked = new Map<string, unknown>();
		pi.on("tool_execution_start", (event, ctx) => {
			const k = key(ctx.agent.id, event.toolCallId);
			if (!hooked.has(k)) unasked.set(k, event.args);
		});
		pi.on("tool_execution_end", (event, ctx) => {
			const k = key(ctx.agent.id, event.toolCallId),
				args = unasked.get(k);
			hooked.delete(k);
			releaseJudged(ctx.agent.id, event.toolCallId);
			if (!unasked.delete(k)) return;
			// A subagent's next request waits for the core to count this call (lina#844).
			const subagent = ctx.agent.kind === "sub" && { subagent: true as const, id: gate.told(ctx.agent.id) };
			sendFrame({ type: "unasked", call: event.toolCallId, tool: event.toolName, arguments: args, ...subagent });
		});
		pi.on("tool_call", async (event, ctx) => {
			hooked.add(key(ctx.agent.id, event.toolCallId));
			// A host tool call of the session itself only runs on the core; a subagent's is asked first, as all its calls are.
			const subagent = ctx.agent.kind === "sub";
			if (hostToolNames.has(event.toolName) && !subagent) return undefined;
			const session = AgentRegistry.global().get(ctx.agent.id)?.session;
			const tool = session && isAgentViewSession(session) ? session.getToolByName(event.toolName) : undefined;
			if (!tool) throw new Error(`no tool ${event.toolName} in the session of ${ctx.agent.id}`);
			const input = event.input as unknown as Record<string, unknown>;
			const targets = [
				...holdJudged(ctx.agent.id, event.toolCallId, () =>
					(tool.approvalCacheTargets?.(input) ?? [])
						.filter(t => t.length > 0)
						.map(t => (tool.name === "read" ? localFile(ctx.sessionManager, t) : t)),
				),
			];
			// Public URL reads report no approvalCacheTargets locally, so forward the URL for core policy.
			if (
				targets.length === 0 &&
				tool.name === "read" &&
				typeof input.path === "string" &&
				isReadableUrlPath(input.path)
			)
				targets.push(input.path);
			const server = (tool as { mcpServerName?: unknown }).mcpServerName;
			const answer = await verdicts.request(id => ({
				type: "ask",
				id,
				call: event.toolCallId,
				tool: event.toolName,
				arguments: input,
				tier: resolveToolTier(tool, input),
				...((targets.length > 0 || isToolSearch(tool)) && { targets }),
				...(typeof server === "string" && { server }),
				...(subagent && { subagent }),
			}));
			if (answer.verdict === "allow" && answer.note !== undefined)
				notes.set(key(ctx.agent.id, event.toolCallId), answer.note);
			return answer.verdict === "allow"
				? undefined
				: { block: true, reason: answer.reason ?? "The core did not allow this tool call." };
		});
	};
}

/** Refuses the session's `task` calls once the subagents of the turn have made all the requests they may. */
export function createTurnBudgetExtension(spent: () => boolean, turnRequests: number): ExtensionFactory {
	const reason = prompt.render(taskTurnSpent, { turnRequests }).trim();
	return pi => {
		pi.on("tool_call", (event, ctx) =>
			event.toolName === "task" && ctx.agent.kind === "main" && spent() ? { block: true, reason } : undefined,
		);
	};
}

/**
 * Only the session's own running turn compacts. A held or stopped turn makes no further request, a summary's included, and
 * a subagent's length stays under the core's limits on it.
 */
export function createCompactionGateExtension(paused: () => boolean): ExtensionFactory {
	return pi => {
		pi.on("session_before_compact", (_event, ctx) =>
			ctx.agent.kind === "sub" || paused() ? { cancel: true } : undefined,
		);
	};
}

/** Refuses a `task` call of a subagent at the core's depth. After the ask extension, so the core answers the ask first. */
export function createDepthExtension(depth: number): ExtensionFactory {
	const reason = prompt.render(subagentDepth, { depth }).trim();
	return pi => {
		pi.on("tool_call", (event, ctx) =>
			event.toolName === "task" && ctx.agent.kind === "sub" && ctx.agent.depth >= depth
				? { block: true, reason }
				: undefined,
		);
	};
}

export function createSearchGate(verdicts: Replies<VerdictFrame>, searched: Map<string, Set<string>>): SearchGate {
	const blocked = async (request: SearchGateRequest, files: readonly string[]): Promise<string[]> => {
		const answer = await verdicts.request(id => ({
			type: "ask",
			id,
			call: request.call,
			tool: request.tool,
			arguments: request.input as Record<string, unknown>,
			tier: "read",
			targets: [...files],
			search: true,
		}));
		if (answer.verdict === "allow") return [];
		if (files.length === 1) return [...files];
		const half = files.length >> 1;
		return (await Promise.all([blocked(request, files.slice(0, half)), blocked(request, files.slice(half))])).flat();
	};
	return async request => {
		const refused = new Set(await blocked(request, [...request.files.keys()]));
		const shown = searched.get(request.call) ?? new Set<string>();
		for (const file of request.files.keys()) if (!refused.has(file)) shown.add(file);
		searched.set(request.call, shown);
		if (refused.size === 0) return { refused };
		let matches = 0;
		for (const file of refused) matches += request.files.get(file) ?? 0;
		return { refused, note: prompt.render(searchLeftOut, { matches, files: refused.size }).trim() };
	};
}

// Shorter than the 30s tool_result handler timeout so unredacted results are suppressed instead of leaked.
const MASK_WAIT_MS = 20_000,
	// Before that handler timeout too, after which the engine shows a result as it is.
	RESULT_WAIT_MS = 25_000,
	SAVED_MAX_BYTES = 24 << 20,
	// Below the 64 MiB the core reads as one frame.
	REQUEST_MAX_BYTES = 56 << 20;
export const NOT_MASKED = "The result of this call is not shown: the core did not redact it.";
const NOT_SAVED = "This output is not kept: the core did not redact it.\n";
const NOT_WRITTEN = "This file is not written: the core did not redact its text.";
const NOT_KEPT = "This value is not kept: the core did not redact it.";

export async function maskText(
	masks: Replies<MaskedFrame>,
	text: string,
	wait: AbortSignal = AbortSignal.timeout(MASK_WAIT_MS),
): Promise<string> {
	return (await maskTexts(masks, [text], [], wait))[0]!;
}

/** Each text as the core masks it alone; `files` are the files they come from. */
async function maskTexts(
	masks: Replies<MaskedFrame>,
	texts: readonly string[],
	files: readonly string[],
	wait: AbortSignal,
): Promise<string[]> {
	const answer = await masks.request(
		id => ({ type: "mask", id, texts: [...texts], ...(files.length > 0 && { files: [...files] }) }),
		wait,
	);
	if (answer.texts.length !== texts.length) throw new Error("masked does not answer every text");
	return answer.texts;
}

/** The session's way to keep text in its folder: masked by the core, or not kept when the core does not answer in time. */
export function keepMasked(masks: Replies<MaskedFrame>, kept: Set<string>): KeepText {
	return async (texts, files = []) => {
		if (texts.some(text => Buffer.byteLength(text) > SAVED_MAX_BYTES)) return undefined;
		// As the request writes them: JSON takes up to six bytes for a control character.
		const sizes = texts.map(text => Buffer.byteLength(JSON.stringify(text)));
		if (sizes.some(size => size > REQUEST_MAX_BYTES)) return undefined;
		const wait = AbortSignal.timeout(MASK_WAIT_MS);
		const masked: string[] = [];
		// Many texts go in several requests, so that none is over the limit of one.
		for (let from = 0; from < texts.length;) {
			let to = from + 1;
			for (let sum = sizes[from]!; to < texts.length && sum + sizes[to]! <= SAVED_MAX_BYTES; to++) sum += sizes[to]!;
			masked.push(...(await maskTexts(masks, texts.slice(from, to), files, wait)));
			from = to;
		}
		for (const text of masked) kept.add(digest(text));
		return masked;
	};
}

// A command can replace a file in the same call. Only identical bytes can reuse the core's answer.
const digest = (value: string | Uint8Array) => new Bun.CryptoHasher("sha256").update(value).digest("hex");

async function fileStamp(file: string): Promise<string | undefined> {
	try {
		const stat = await Bun.file(file).stat();
		return `${stat.mtimeMs}:${stat.size}`;
	} catch (error) {
		if (isEnoent(error)) return undefined;
		throw error;
	}
}

const STAMP_BATCH_SIZE = 32;

async function stampInto(files: readonly string[], target: Map<string, string>): Promise<void> {
	for (let i = 0; i < files.length; i += STAMP_BATCH_SIZE) {
		const batch = files.slice(i, i + STAMP_BATCH_SIZE);
		const stamps = await Promise.all(batch.map(file => fileStamp(file)));
		for (let j = 0; j < batch.length; j++) {
			const stamp = stamps[j];
			if (stamp !== undefined) target.set(batch[j]!, stamp);
			else target.delete(batch[j]!);
		}
	}
}

/** The files under a session's folder with the size and change time each had, so a later look finds what a call wrote. */
async function sessionFiles(root: string): Promise<Map<string, string>> {
	const found = new Map<string, string>();
	let entries: Dirent[];
	try {
		entries = await fs.readdir(root, { recursive: true, withFileTypes: true });
	} catch (error) {
		if (isEnoent(error)) return found;
		throw error;
	}
	const files: string[] = [];
	for (const entry of entries) {
		if (entry.isFile()) files.push(path.join(entry.parentPath, entry.name));
	}
	await stampInto(files, found);
	return found;
}

/**
 * Masks the files a command wrote itself anywhere in the session's folder, after its call: the engine's own writers
 * keep text there masked from their first write, but a command's own write cannot pass through the engine first. A file
 * that is not text cannot be masked and is replaced by a note that it is not kept.
 */
async function maskWritten(
	files: readonly string[],
	masks: Replies<MaskedFrame>,
	done: Map<string, number>,
	kept: ReadonlySet<string>,
): Promise<void> {
	const wait = AbortSignal.timeout(MASK_WAIT_MS);
	for (const file of files) {
		let bytes: Uint8Array;
		try {
			if (done.get(file) === (await Bun.file(file).stat()).mtimeMs) continue;
			bytes = await Bun.file(file).bytes();
		} catch {
			continue; /* gone, or not readable by the engine either */
		}
		if (kept.has(digest(bytes))) continue;
		// A file that is not UTF-8, too large, or whose mask does not come keeps only the note.
		let text: string | undefined,
			masked = NOT_SAVED;
		try {
			text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
		} catch {
			/* not text: the note replaces it */
		}
		if (text !== undefined && bytes.length <= SAVED_MAX_BYTES) {
			try {
				masked = await maskText(masks, text, wait);
			} catch {
				/* no answer in time: the note replaces it */
			}
		}
		if (masked !== text) await Bun.write(file, masked);
		done.set(file, (await Bun.file(file).stat()).mtimeMs);
	}
}

/** The files a result came from, which the core reads to mask it by what they hold: a read's file, a search's files. */
function sourceFiles(
	event: { toolName: string; toolCallId: string; details?: unknown },
	searched: Map<string, Set<string>>,
): string[] {
	const files = [...(searched.get(event.toolCallId) ?? [])];
	searched.delete(event.toolCallId);
	const read = event.toolName === "read" ? readDetailsLinkPath(event.details as ReadToolDetails | undefined) : null;
	if (read !== null && path.isAbsolute(read)) files.push(read);
	return files;
}

/**
 * Every writer in the session's folder is a tool call of the session or of one of its subagents, which share the folder.
 * The folder is rewritten only while none runs, since a rewrite would drop what a running call appends meanwhile. A
 * `task` call writes nothing itself and runs for its subagents' whole run, whose own calls are counted, so it is not.
 * A call is keyed by its agent as well as its id: a subagent and the session can carry the same call id. A pass judges
 * the folder against the listing the last pass left, so a file written while no call ran is masked by the next pass.
 */
class Writers {
	readonly #running = new Map<string, "started" | "masked">();
	#listing: Promise<Map<string, string>> | undefined;
	#left: Map<string, string> | undefined;
	#folder = "";
	#masking: Promise<void> | undefined;
	readonly #masks: Replies<MaskedFrame>;
	readonly #done = new Map<string, number>();
	readonly #guard: SessionFolderGuard | undefined;

	constructor(
		masks: Replies<MaskedFrame>,
		readonly kept: Set<string>,
		guard?: SessionFolderGuard,
	) {
		this.#masks = masks;
		this.#guard = guard;
	}

	/** Registers a call that may write, after any masking pass in progress, and returns once the listing it is judged by exists. */
	async begin(agent: string, call: string, folder: string): Promise<void> {
		while (this.#masking) await this.#masking;
		this.#running.set(`${agent}\0${call}`, "started");
		if (this.#folder !== folder) {
			this.#folder = folder;
			this.#left = undefined;
		}
		this.#listing ??= this.#left ? Promise.resolve(this.#left) : sessionFiles(folder);
		await this.#listing;
	}

	masked(agent: string, call: string, artifacts: ArtifactManagerApi): void {
		const key = `${agent}\0${call}`;
		if (!this.#running.has(key)) return;
		this.#running.set(key, "masked");
		artifacts.beforeContainerWrite = this.#beforeContainerWrite;
	}

	// All gates in a batch can run before its first command. Check the actual file when the writer opens it.
	readonly #beforeContainerWrite: ArtifactManagerApi["beforeContainerWrite"] = async (agent, call, file) => {
		if (this.#running.get(`${agent}\0${call}`) !== "masked") return;
		// The writer names the file by its real path, and the listing by the folder as the session names it.
		const within = path.relative(await fs.realpath(this.#folder), file);
		if (within.startsWith("..") || path.isAbsolute(within)) return;
		const listing = this.#listing!;
		const earlier = await listing;
		const stamp = await fileStamp(file);
		if (
			stamp !== undefined &&
			earlier.get(path.join(this.#folder, within)) !== stamp &&
			!this.kept.has(digest(await Bun.file(file).bytes()))
		)
			return;
		return async (output: string) => {
			const bytes = await Bun.file(output).bytes();
			if (this.#listing === listing && !isUtf8(bytes)) this.kept.add(digest(bytes));
		};
	};

	/** Ends one call, or every call of an agent when `call` is undefined. The last call to end masks what changed since the quiet folder was listed. */
	end(agent: string, call?: string): Promise<void> {
		const before = this.#running.size;
		for (const key of this.#running.keys())
			if (call === undefined ? key.startsWith(`${agent}\0`) : key === `${agent}\0${call}`) this.#running.delete(key);
		if (this.#running.size > 0 || before === this.#running.size) return Promise.resolve();
		const listing = this.#listing!,
			folder = this.#folder;
		this.#listing = undefined;
		return (this.#masking = (async () => {
			try {
				const earlier = await listing;
				// Always rescan: without OS confinement, same-UID commands can chmod and write into `folder`.
				const after = await sessionFiles(folder);
				const written = [...after]
					.filter(([file, seen]) => earlier.get(file) !== seen)
					.map(([file]) => file);
				if (written.length > 0) {
					const run = () => maskWritten(written, this.#masks, this.#done, this.kept);
					if (this.#guard) await this.#guard.withWrite(run);
					else await run();
					// Refresh only the files that maskWritten checked/rewrote instead of rescanning the whole tree.
					await stampInto(written, after);
				}
				this.kept.clear();
				this.#left = after;
			} finally {
				this.#masking = undefined;
			}
		})());
	}
}

export function createMaskExtension(
	hostToolNames: ReadonlySet<string>,
	masks: Replies<MaskedFrame>,
	searched: Map<string, Set<string>>,
	kept: Set<string>,
	guard?: SessionFolderGuard,
	resultWaitMs = RESULT_WAIT_MS,
): ExtensionFactory {
	const writers = new Writers(masks, kept, guard);
	return pi => {
		pi.on("tool_call", async (event, ctx) => {
			const folder = ctx.sessionManager.getArtifactsDir();
			if (hostToolNames.has(event.toolName) || event.toolName === "task" || folder === null) return undefined;
			await writers.begin(ctx.agent.id, event.toolCallId, folder);
			if (!touchesFolder(ctx.agent.id, event.toolName, event.input, folder)) return undefined;
			// A file tool writes in the folder what its arguments hold, so they are masked before it runs.
			const artifacts = ctx.sessionManager.getArtifactManager();
			const masked = await Promise.all(strings(event.input).map(text => artifacts.keep(text)));
			if (masked.some(text => text === undefined)) return { block: true, reason: NOT_WRITTEN };
			if (event.toolName === "write") writers.masked(ctx.agent.id, event.toolCallId, artifacts);
			let next = 0;
			return { input: withStrings(event.input, () => masked[next++]!) as typeof event.input };
		});
		// What a call holds stays in the session's lines and in later requests; its tool runs with it as written.
		pi.on("tool_call_strings", async event => {
			try {
				const answer = await masks.request(
					id => ({ type: "mask", id, texts: event.strings }),
					AbortSignal.timeout(MASK_WAIT_MS),
				);
				if (answer.texts.length !== event.strings.length) throw new Error("masked does not answer every text");
				return { strings: answer.texts };
			} catch {
				return { strings: event.strings.map(() => NOT_KEPT) };
			}
		});
		// A call a later gate stops after it began has no result, and a loop that ends leaves none running.
		pi.on("tool_execution_end", (event, ctx) => writers.end(ctx.agent.id, event.toolCallId));
		pi.on("agent_end", (_event, ctx) => writers.end(ctx.agent.id));
		pi.on("tool_result", async (event, ctx) => {
			if (hostToolNames.has(event.toolName)) return undefined;
			const hidden = {
				content: [{ type: "text" as const, text: NOT_MASKED }],
				...(event.details !== undefined && { details: {} }),
				isError: true,
			};
			const late = Promise.withResolvers<typeof hidden>();
			const timer = setTimeout(() => late.resolve(hidden), resultWaitMs);
			try {
				return await Promise.race([maskedResult(event, ctx.agent.id), late.promise]);
			} catch {
				return hidden;
			} finally {
				clearTimeout(timer);
			}
		});
		const maskedResult = async (event: ToolResultEvent, agent: string) => {
			const files = sourceFiles(event, searched);
			const texts = event.content.flatMap(part => (part.type === "text" ? [part.text] : []));
			// A tool's details stay in its session line, which the core stores: a read's hold the text the file held.
			// Each string is masked as a text of its own, since in the details' JSON an escaped value would not match.
			const details = event.details;
			const sent = [...texts, ...strings(details)];
			const saved = writers.end(agent, event.toolCallId);
			if (sent.length === 0) {
				await saved;
				return undefined;
			}
			const source = outsideSource(event.toolName, event.details);
			const quote: MaskQuote | undefined =
				source === undefined || texts.length === 0 ? undefined : { source, count: texts.length };
			const [answer] = await Promise.all([
				masks.request(
					id => ({
						type: "mask",
						id,
						texts: sent,
						...(quote && { quote }),
						...(files.length > 0 && { files }),
					}),
					AbortSignal.timeout(MASK_WAIT_MS),
				),
				saved,
			]);
			if (answer.texts.length !== sent.length) throw new Error("masked does not answer every text");
			let next = 0;
			const masked = () => answer.texts[next++]!;
			return {
				content: event.content.map(part => (part.type === "text" ? { ...part, text: masked() } : part)),
				...(details !== undefined && { details: withStrings(details, masked) }),
			};
		};
	};
}

/** Whether a call of a file tool touches the session's folder, named by `local://` or by its path. */
function touchesFolder(agent: string, toolName: string, input: unknown, folder: string): boolean {
	const session = AgentRegistry.global().get(agent)?.session;
	const tool = session && isAgentViewSession(session) ? session.getToolByName(toolName) : undefined;
	const touched = isFileTouching(tool) ? tool.touchedFiles(input) : undefined;
	return touchesArtifactsDir(touched, folder);
}

const K_MCP_ORIGINAL = Symbol.for("lina.mcp.original");

/** Where a tool's answer came from when it is outside text: a web page, a search result, or another tool's answer. */
function outsideSource(toolName: string, details: unknown): string | undefined {
	if (toolName === "web_search" || toolName === "browser") return toolName;
	const d = details as
		| (WithReadOriginals & WithMcpOriginal & Partial<Discovery> & { serverName?: string; mcpToolName?: string })
		| undefined;
	const server = d?.mcpToolName && typeof d.serverName === "string" ? d.serverName : undefined;
	return (
		d?.[kDiscovery]?.server ??
		(d as Record<symbol, { source?: string } | undefined> | undefined)?.[K_MCP_ORIGINAL]?.source ??
		server ??
		d?.[kReadOriginals]?.find(o => o.kind !== "file")?.source
	);
}

function strings(value: unknown, found: string[] = []): string[] {
	if (typeof value === "string") found.push(value);
	else if (Array.isArray(value)) for (const item of value) strings(item, found);
	else if (value !== null && typeof value === "object") for (const item of Object.values(value)) strings(item, found);
	return found;
}

function withStrings(value: unknown, next: () => string): unknown {
	if (typeof value === "string") return next();
	if (Array.isArray(value)) return value.map(item => withStrings(item, next));
	if (value !== null && typeof value === "object") {
		const replaced: Record<string | symbol, unknown> = Object.fromEntries(
			Object.entries(value).map(([k, item]) => [k, withStrings(item, next)]),
		);
		for (const sym of Object.getOwnPropertySymbols(value)) replaced[sym] = (value as Record<symbol, unknown>)[sym];
		return replaced;
	}
	return value;
}

const PAST_THE_LIMIT = pastTheLimit.trim(),
	SCRATCH_ONLY = scratchOnly;

export function limitedTimeout(asked: unknown, limit: number, tool: "bash" | "kernel" = "bash"): number | undefined {
	if (asked === undefined) return TOOL_TIMEOUTS[tool].default > limit ? limit : undefined;
	return typeof asked === "number" && (asked === 0 || asked > limit) ? limit : undefined;
}

export function createToolLimitExtension(limit: number, workerCommands = false, parts?: Parts): ExtensionFactory {
	return pi => {
		if (limit === 0) return;
		pi.on("tool_call", (event, ctx) => {
			if (event.toolName !== "bash" && event.toolName !== "kernel") return undefined;
			if (event.toolName === "bash" && workerCommands && event.input.timeout === 0) {
				if (ctx.agent.kind === "sub") parts?.declared(ctx.agent.id, event.toolCallId, limit);
				else sendFrame({ type: "command_declared", call: event.toolCallId });
			}
			const timeout = limitedTimeout(event.input.timeout, limit, event.toolName);
			return timeout === undefined ? undefined : { input: { ...event.input, timeout } };
		});
		pi.on("tool_result", event => {
			if (event.toolName !== "bash") return undefined;
			const { details } = event as BashToolResultEvent;
			return details?.timedOut && details.timeoutSeconds === limit
				? { content: [...event.content, { type: "text", text: PAST_THE_LIMIT }] }
				: undefined;
		});
	};
}

export function createScratchNoteExtension(write?: string): ExtensionFactory {
	return pi => {
		if (!process.env.LINA_WRITE_ROOT) return;
		const note = prompt.render(SCRATCH_ONLY, { write }).trim();
		pi.on("tool_result", event => {
			if (event.toolName !== "bash") return undefined;
			if (!event.content.some(p => p.type === "text" && p.text.includes("Permission denied"))) {
				return undefined;
			}
			const details = typeof event.details === "object" && event.details !== null ? event.details : undefined;
			const exitCode = details && "exitCode" in details ? details.exitCode : undefined;
			const failed = event.isError || (typeof exitCode === "number" && exitCode !== 0);
			return {
				content: [...event.content, { type: "text", text: note }],
				...(failed && { details: { ...details, scratchRefused: true } }),
			};
		});
	};
}
