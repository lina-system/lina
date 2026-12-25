/** Wire protocol framing between core and engine (docs/core/engine.md). */
import * as fs from "node:fs";
import * as path from "node:path";
import type { ToolLoadMode, ToolTier } from "@lina-agent-runtime/agent-core";
import type { ImageContent } from "@lina-agent-runtime/ai";
import type { Effort as CatalogEffort } from "@lina-agent-runtime/catalog/effort";
import type { TokenField } from "@lina-agent-runtime/catalog/types";
import { stringifyJsonLine } from "@lina-agent-runtime/utils";
import levels from "../../contracts/models/efforts.json" with { type: "json" };
import type { ReadFailureCode } from "../packages/coding-agent/src/tools/details/read-originals";
import type { FailureKind } from "./failure";

export const PROTOCOL_VERSION = 1;
export const TOOL_SEARCH = "tool_search";
export type ErrorName = "version" | "malformed" | "unknown_frame" | "failed";

export class FrameError extends Error {
	constructor(
		readonly errorName: ErrorName,
		message: string,
	) {
		super(message);
	}
}

export interface HostToolSpec {
	name: string;
	description: string;
	parameters: Record<string, unknown>;
	load_mode: ToolLoadMode;
}
export interface ModelSpec {
	id: string;
	api: string;
	base_url: string;
	api_key?: string;
	context_window: number;
	max_output: number;
	reasoning: boolean;
	images: boolean;
}

export type Effort = "none" | `${CatalogEffort}`;
export const EFFORTS = levels as readonly Effort[];

export type McpServerSpec = {
	name: string;
	timeout_ms?: number;
	load_mode: ToolLoadMode;
	tool_modes?: Record<string, ToolLoadMode>;
} & (
	| { command: string; args?: string[]; env?: Record<string, string> }
	| { url: string; headers?: Record<string, string> }
);

/** The core's limits on the subagents of one turn: how deep they nest, how many run at once, and how many model requests one and all may make. */
export interface SubagentLimits {
	depth: number;
	at_once: number;
	answers: number;
	turn_requests: number;
	turn_requests_used?: number;
	models?: Partial<Record<"S" | "M" | "L", { model: string; reasoning_effort: Effort }>>;
}
export interface AgentRoute {
	model: string;
	fallback?: string;
}
/** The role text for an agent the core offers through task. */
export interface AgentSpec {
	name: string;
	description: string;
	prompt: string;
	route?: AgentRoute;
}

/** The browser host a session drives with its `browser` tool: where it listens and which run of it is this session's. */
export interface BrowserSpec {
	url: string;
	run: string;
}

/** The limits of the session's code kernels; a session that may not run programs has none and no `kernel` tool. */
export interface CodeKernelSpec {
	memory_mib: number;
	cpu_seconds: number;
	detach_ms: number;
}

export interface OpenFrame {
	type: "open";
	version: number;
	system_prompt: string;
	/** What the session's subagents get in place of `system_prompt`, when the core keeps a part of it from them. */
	subagent_prompt?: string;
	tools: HostToolSpec[];
	models: ModelSpec[];
	model: string;
	effort: Effort;
	session: string;
	mcp_servers: McpServerSpec[];
	tool_limit: number;
	result_max: number;
	env: Record<string, string>;
	subagents: SubagentLimits;
	agents: AgentSpec[];
	/** The file edit tool by model pattern (the worker package's table); a model no pattern matches keeps the default. */
	edit: Record<string, "apply_patch">;
	round_limit?: number;
	/** The one absolute path outside its folders the person allowed this run to write (lina#403). */
	write?: string;
	worker_activity: boolean;
	worker_commands: boolean;
	/** Each HTTP request to a model carries an id of its own, which its `usage` frame says. */
	request_ids: boolean;
	browser?: BrowserSpec;
	code_kernel?: CodeKernelSpec;
	/** The engine compacts the session itself; false leaves the session's length to the core. */
	compaction: boolean;
	/** Enable async jobs, shell auto-backgrounding, and core-owned detached subagent handoff. */
	async_jobs: boolean;
	/** The session goes on with a turn of an engine that is gone: what that one left running outlives this turn too. */
	takes_over?: boolean;
}
export type RetryReason = "unavailable" | "check_failed" | "low_confidence";

export interface SayFrame {
	type: "say";
	text: string;
	when: "now" | "after";
	notes?: string;
	images?: ImageContent[];
	may_end_empty?: boolean;
	ack?: string;
}
export interface RetryFrame {
	type: "retry";
	images?: false;
	may_end_empty?: boolean;
}
export interface ToolResultFrame {
	type: "tool_result";
	id: string;
	text: string;
	is_error: boolean;
	note?: string;
	gate?: boolean;
}
export interface VerdictFrame {
	type: "verdict";
	id: string;
	verdict: "allow" | "block";
	reason?: string;
	note?: string;
	gate?: boolean;
}
export interface MaskedFrame {
	type: "masked";
	id: string;
	texts: string[];
}
/** The core counted the call of the `unasked` frame `id` (lina#844). */
export interface CountedFrame {
	type: "counted";
	id: string;
}
/** The core persisted and revalidated the result of the call whose gated `tool_result` or `verdict` was `id`; the next model request may run. */
export interface ContinueFrame {
	type: "continue";
	id: string;
}
/** Core accepted or refused a detached subagent requested by `detach_task`. */
export interface DetachAcceptedFrame {
	type: "detach_accepted";
	id: string;
	job_id?: string;
	error?: string;
}
export interface BackgroundItem {
	id: string;
	label: string;
	status: "completed" | "failed";
	text: string;
	observed_at: number;
	queued_at: number;
}
/** Detached job results queued for delivery at the next tool boundary (never mid-generation). */
export interface BackgroundResultFrame {
	type: "background_result";
	items: BackgroundItem[];
}

export type CoreFrame =
	| { type: "line"; line: string }
	| OpenFrame
	| SayFrame
	| { type: "note"; note_id: string; text: string }
	| { type: "stop" }
	| RetryFrame
	| { type: "hold"; hard?: boolean; keep_subagents?: boolean }
	| ToolResultFrame
	| VerdictFrame
	| MaskedFrame
	| CountedFrame
	| ContinueFrame
	| DetachAcceptedFrame
	| BackgroundResultFrame;

/** `search` asks about the files a running search found, not about a call: the core does not count it as a call. */
export interface AskFrame {
	type: "ask";
	id: string;
	call: string;
	tool: string;
	arguments: Record<string, unknown>;
	tier: ToolTier;
	targets?: string[];
	server?: string;
	subagent?: true;
	search?: true;
}
export interface SettledError {
	message: string;
	status?: number;
	retry_after_ms?: number;
	model_call?: false;
	images?: true;
}
export type Ending = { outcome: "completed" | "stopped" | "round_limit" } | { outcome: "failed"; error: SettledError };

/** The first `count` texts of a mask are outside text from `source`, which the core returns quoted (lina#575). */
export interface MaskQuote {
	source: string;
	count: number;
}

/** One entry of a feed. `start` and `end` count the Unicode characters of the frame's `text`; dates are as the feed wrote them. */
export interface FeedEntry {
	key?: string;
	/** Empty when the entry has none; `text` then shows "Untitled". */
	title: string;
	link?: string;
	published?: string;
	updated?: string;
	start: number;
	end: number;
}

/**
 * `final_url` is where a page was after redirects. `feed` comes with `text` only, and `total` counts the entries not
 * shown too. `no_text`: the address answered with an image or another file that has no text to keep; `text` is empty.
 * `raw`: `text` is the source as served, read with `:raw`. `needs_javascript`: `text` is only what the page shows before
 * its scripts run.
 */
export type ReadFrame = {
	type: "read";
	tool: string;
	call: string;
	kind: "file" | "web_page" | "tool_result";
	source: string;
	final_url?: string;
	feed?: { entries: FeedEntry[]; total: number };
	no_text?: true;
	raw?: true;
	needs_javascript?: true;
} & ({ text: string } | { sha256: string; bytes: number });

export type EngineFrame =
	| { type: "hello"; version: number; build?: string }
	| { type: "line"; line: string }
	| { type: "rewrite"; from: number; lines: string[]; size: number }
	| { type: "tool_call"; id: string; call: string; tool: string; arguments: Record<string, unknown>; subagent?: true }
	| AskFrame
	/** A subagent's carries `id`, which the core's `counted` returns. */
	| { type: "unasked"; call: string; tool: string; arguments: unknown; subagent?: true; id?: string }
	| { type: "mask"; id: string; texts: string[]; quote?: MaskQuote; files?: string[] }
	| { type: "piece"; answer: string; text: string }
	| {
			type: "usage";
			model: string;
			provided: TokenField[];
			measured: boolean;
			prompt_tokens?: number;
			input: number;
			output: number;
			cache_read: number;
			cache_write: number;
			/** Only what the gateway reported; see `CacheEvidence`. */
			cache?: {
				provider?: string;
				eligible_prefix_tokens?: number;
				new_suffix_write_tokens?: number;
				write_micro_usd_per_mtok?: number;
				expires_at?: number;
			};
			cost?: number;
			started_at: number;
			duration_ms: number;
			first_token_ms?: number;
			failed: boolean;
			subagent?: true;
			reasoning_effort?: string;
			selection?: string;
			compaction?: true;
			/** The id the HTTP request was sent under, with `request_ids: true`. */
			request?: string;
			/** The model the gateway's response named, only when it named one. */
			response_model?: string;
			/** How a failed request failed (`failure.ts`), and the HTTP status the gateway itself gave, as the core's relay passed it on. */
			failure?: FailureKind;
			status?: number;
	  }
	| ReadFrame
	/** An address the `read` tool got no page from. */
	| {
			type: "read_failed";
			tool: string;
			call: string;
			source: string;
			final_url?: string;
			code: ReadFailureCode;
			status?: number;
			retry_after_s?: number;
	  }
	/** What the model has written so far of the title and the line of the `report` call `call`, never its body: the first is blank, each later one follows a change. */
	| { type: "report_card"; call: string; previous_call?: string; title: string; line: string }
	/** A subagent at its start and at its end. `model` is the id the engine asks, never one a reply named. `tokens` is its input and output so far. */
	| { type: "subagent"; id: string; agent: string; state: "start" | "end" | "failed"; model: string; tokens: number }
	/** A running part answered a request or finished a tool: its own progress. `until` ends its time budget or, without one, the long command it declared and still runs. */
	| { type: "subagent_progress"; id: string; tokens: number; until?: number }
	/** Sent before the first request to `to`. */
	| { type: "retry"; id: string; from: string; to: string; reason: RetryReason }
	/** What a server of `open` listed once connected; `ok` is false when it did not connect. */
	| { type: "mcp_listed"; server: string; ok: boolean; tools: { name: string; read_only: boolean }[] }
	| { type: "command_declared"; call: string }
	| { type: "command_started"; call: string; until: number | null }
	| {
			type: "detach_task";
			id: string;
			call: string;
			label: string;
			task: string;
			context: string;
			agent?: string;
			agent_prompt?: string;
			size?: "S" | "M" | "L";
	  }
	| { type: "background_delivered"; ids: string[]; delivered_at: number }
	| { type: "held" }
	| ({ type: "settled"; says: number } & Ending)
	| { type: "noted"; note_id: string; outcome: "taken" | "queued" }
	| { type: "steered"; ack: string }
	| { type: "error"; name: ErrorName; message: string };

type JsonObject = Record<string, unknown>;
type Guard<T> = (v: unknown) => v is T;

const isObject = (v: unknown): v is JsonObject => typeof v === "object" && v !== null && !Array.isArray(v);
const isString = (v: unknown): v is string => typeof v === "string";
const isNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isBool = (v: unknown): v is boolean => typeof v === "boolean";
const isStringList = (v: unknown): v is string[] => Array.isArray(v) && v.every(isString);
const isStringMap = (v: unknown): v is Record<string, string> => isObject(v) && Object.values(v).every(isString);
const isObjList = (v: unknown): v is JsonObject[] => Array.isArray(v) && v.every(isObject);
/** The session names a folder under the engine home, so nothing in it may lead out of that folder. */
const isFolderName = (v: unknown): v is string => typeof v === "string" && /^[A-Za-z0-9][A-Za-z0-9-]*$/.test(v);
/** The run id goes into a URL path of the browser host, so it is held to the characters the host accepts. */
const isRunId = (v: unknown): v is string =>
	typeof v === "string" && /^[A-Za-z0-9_./-]{1,200}$/.test(v) && v !== "." && v !== "..";
/** The browser host's base URL: the engine appends a path to it, so a query or fragment would swallow that path. */
const isHostUrl = (v: unknown): v is string =>
	typeof v === "string" && URL.canParse(v) && /^https?:$/.test(new URL(v).protocol) && !/[?#]/.test(v);
const isDuration = (v: unknown): v is number => isNumber(v) && v > 0;
const malformed = (type: string, problem: string): FrameError =>
	new FrameError("malformed", `frame "${type}": ${problem}`);

function req<T>(frame: JsonObject, key: string, check: Guard<T>, label: string, prefix = ""): T {
	const value = frame[key];
	if (!check(value)) throw malformed(String(frame.type), `${prefix}"${key}" must be ${label}`);
	return value;
}
const opt = <T>(frame: JsonObject, key: string, check: Guard<T>, label: string, prefix = ""): T | undefined =>
	frame[key] === undefined ? undefined : req(frame, key, check, label, prefix);
const str = (f: JsonObject, k: string) => req(f, k, isString, "a string");
const num = (f: JsonObject, k: string) => req(f, k, isNumber, "a number");
const bool = (f: JsonObject, k: string) => req(f, k, isBool, "a boolean");

function wholeOrZero(open: JsonObject, key: string, unit: string): number {
	const value = opt(open, key, isNumber, "a number");
	if (value === undefined) return 0;
	if (!Number.isInteger(value) || value < 0) throw malformed("open", `"${key}" must be ${unit}`);
	return value;
}

function resultMax(open: JsonObject): number {
	const value = num(open, "result_max");
	if (!Number.isInteger(value) || value < 1)
		throw malformed("open", `"result_max" must be a whole number of bytes above 0`);
	return value;
}

function writeTarget(open: JsonObject): string | undefined {
	const value = opt(open, "write", isString, "a string");
	if (value !== undefined && !path.isAbsolute(value)) throw malformed("open", `"write" must be an absolute path`);
	return value;
}

function roundLimit(open: JsonObject): number | undefined {
	const value = opt(open, "round_limit", isNumber, "a number");
	if (value !== undefined && (!Number.isInteger(value) || value < 1))
		throw malformed("open", `"round_limit" must be a whole number above 0`);
	return value;
}

function parseBrowser(open: JsonObject): BrowserSpec | undefined {
	const browser = opt(open, "browser", isObject, "an object");
	if (browser === undefined) return undefined;
	const f = { ...browser, type: "open" },
		p = 'in "browser", ';
	return {
		url: req(f, "url", isHostUrl, "an http or https URL without a query or fragment", p),
		run: req(f, "run", isRunId, "1 to 200 letters, digits, and - _ / . (not . or ..)", p),
	};
}

function parseCodeKernel(open: JsonObject): CodeKernelSpec | undefined {
	const kernel = opt(open, "code_kernel", isObject, "an object");
	if (kernel === undefined) return undefined;
	const count = (key: keyof CodeKernelSpec): number => {
		const value = kernel[key];
		if (!isNumber(value) || !Number.isInteger(value) || value < 1)
			throw malformed("open", `in "code_kernel", "${key}" must be a whole number above 0`);
		return value;
	};
	return { memory_mib: count("memory_mib"), cpu_seconds: count("cpu_seconds"), detach_ms: count("detach_ms") };
}

function parseSubagents(open: JsonObject, models: ModelSpec[]): SubagentLimits {
	const limits = req(open, "subagents", isObject, "an object");
	const count = (key: keyof SubagentLimits): number => {
		const value = limits[key];
		if (!isNumber(value) || !Number.isInteger(value) || value < 1)
			throw malformed("open", `in "subagents", "${key}" must be a whole number above 0`);
		return value;
	};
	const result: SubagentLimits = {
		depth: count("depth"),
		at_once: count("at_once"),
		answers: count("answers"),
		turn_requests: count("turn_requests"),
	};
	if (limits.turn_requests_used !== undefined) {
		const used = limits.turn_requests_used;
		if (!isNumber(used) || !Number.isSafeInteger(used) || used < 0)
			throw malformed("open", `in "subagents", "turn_requests_used" must be a non-negative integer`);
		result.turn_requests_used = used;
	}
	if (limits.models === undefined) return result;
	if (!isObject(limits.models)) throw malformed("open", "subagents.models must be an object");
	result.models = {};
	for (const [size, choice] of Object.entries(limits.models)) {
		if (size !== "S" && size !== "M" && size !== "L") throw malformed("open", "subagent size must be S, M or L");
		if (!isObject(choice)) throw malformed("open", "each subagent choice must be an object");
		const { model, reasoning_effort } = choice;
		if (!isString(model) || !models.some(m => m.id === model))
			throw malformed("open", "subagent model is missing from models");
		const effort = EFFORTS.find(level => level === reasoning_effort);
		if (!effort) throw malformed("open", "invalid subagent reasoning_effort");
		result.models[size] = { model, reasoning_effort: effort };
	}
	return result;
}

function parseRoute(agent: JsonObject, models: ReadonlySet<string>): AgentRoute | undefined {
	const route = opt(agent, "route", isObject, "an object", 'in "agents", ');
	if (route === undefined) return undefined;
	const f = { ...route, type: "open" },
		p = 'in the "route" of an agent, ';
	const model = req(f, "model", isString, "a string", p),
		fallback = opt(f, "fallback", isString, "a string", p);
	for (const id of [model, fallback])
		if (id !== undefined && (!id || !models.has(id))) throw malformed("open", `${p}"${id}" is not in "models"`);
	if (fallback === model) throw malformed("open", `${p}"fallback" is its own "model"`);
	return { model, ...(fallback !== undefined && { fallback }) };
}

function parseAgents(open: JsonObject, models: ReadonlySet<string>): AgentSpec[] {
	const names = new Set<string>();
	return req(open, "agents", isObjList, "a list of objects").map(entry => {
		const f = { ...entry, type: "open" },
			p = 'in "agents", ';
		const name = req(f, "name", isString, "a string", p);
		if (names.has(name)) throw malformed("open", `two agents are named "${name}"`);
		names.add(name);
		const route = parseRoute(f, models);
		return {
			name,
			description: req(f, "description", isString, "a string", p),
			prompt: req(f, "prompt", isString, "a string", p),
			...(route && { route }),
		};
	});
}

function imagesField(frame: JsonObject): ImageContent[] | undefined {
	if (frame.images === undefined) return undefined;
	if (!Array.isArray(frame.images)) throw malformed(String(frame.type), `"images" must be a list`);
	return frame.images.map(url => {
		const match = typeof url === "string" ? /^data:([^;,]+);base64,/.exec(url) : null;
		if (!match) throw malformed(String(frame.type), `each of "images" is a base64 data URL`);
		return { type: "image", mimeType: match[1], data: (url as string).slice(match[0].length) };
	});
}

const isEditTools = (v: unknown): v is Record<string, "apply_patch"> =>
	isObject(v) && Object.values(v).every(tool => tool === "apply_patch");
const isLoadMode = (v: unknown): v is ToolLoadMode => v === "essential" || v === "discoverable";
const isToolModes = (v: unknown): v is Record<string, ToolLoadMode> =>
	isObject(v) && Object.values(v).every(isLoadMode);
const loadMode = (entry: JsonObject) => req(entry, "load_mode", isLoadMode, '"essential" or "discoverable"');

function parseMcpServers(open: JsonObject): McpServerSpec[] {
	const names = new Set<string>();
	const p = 'in "mcp_servers", ';
	return req(open, "mcp_servers", isObjList, "a list of objects").map(entry => {
		const f = { ...entry, type: "open" };
		const name = req(f, "name", isString, "a string", p);
		if (names.has(name)) throw malformed("open", `two MCP servers are named "${name}"`);
		names.add(name);
		if ((entry.command === undefined) === (entry.url === undefined))
			throw malformed("open", `an MCP server has exactly one of "command" and "url"`);
		// 0 would allow a hanging server to stall session open indefinitely.
		const timeout_ms = opt(f, "timeout_ms", isDuration, "a positive number", p);
		const transport =
			entry.url !== undefined
				? {
						url: req(f, "url", isString, "a string", p),
						headers: opt(f, "headers", isStringMap, "an object of strings", p),
					}
				: {
						command: req(f, "command", isString, "a string", p),
						args: opt(f, "args", isStringList, "a list of strings", p),
						env: opt(f, "env", isStringMap, "an object of strings", p),
					};
		return {
			name,
			...transport,
			timeout_ms,
			load_mode: loadMode(f),
			tool_modes: opt(f, "tool_modes", isToolModes, "an object of load modes", p),
		};
	});
}

function parseOpen(frame: JsonObject): OpenFrame {
	const version = num(frame, "version");
	if (version !== PROTOCOL_VERSION)
		throw new FrameError("version", `the engine speaks version ${PROTOCOL_VERSION}, open carries ${version}`);
	const tools = req(frame, "tools", isObjList, "a list of objects").map(t => {
		if (!isObject(t.parameters)) throw malformed("open", `tool "parameters" must be an object`);
		const f = { ...t, type: "open" };
		const name = str(f, "name");
		if (name === TOOL_SEARCH) throw malformed("open", `${TOOL_SEARCH} is reserved for the session catalog`);
		return { name, description: str(f, "description"), parameters: t.parameters, load_mode: loadMode(f) };
	});
	const models = req(frame, "models", isObjList, "a list of objects").map(m => {
		const f = { ...m, type: "open" };
		return {
			id: str(f, "id"),
			api: str(f, "api"),
			base_url: str(f, "base_url"),
			api_key: opt(f, "api_key", isString, "a string"),
			context_window: num(f, "context_window"),
			max_output: num(f, "max_output"),
			reasoning: bool(f, "reasoning"),
			images: bool(f, "images"),
		};
	});
	const effort = str(frame, "effort");
	if (!(EFFORTS as readonly string[]).includes(effort))
		throw malformed("open", `"effort" is one of ${EFFORTS.join(", ")}`);
	const round_limit = roundLimit(frame);
	const browser = parseBrowser(frame);
	const code_kernel = parseCodeKernel(frame);
	const write = writeTarget(frame);
	const subagent_prompt = opt(frame, "subagent_prompt", isString, "a string");
	const takes_over = opt(frame, "takes_over", isBool, "a boolean");
	return {
		type: "open",
		version,
		system_prompt: str(frame, "system_prompt"),
		tools,
		models,
		model: str(frame, "model"),
		effort: effort as Effort,
		session: req(
			frame,
			"session",
			isFolderName,
			"a name of letters, digits and hyphens that starts with a letter or digit",
		),
		mcp_servers: parseMcpServers(frame),
		tool_limit: wholeOrZero(frame, "tool_limit", "a whole number of seconds"),
		result_max: resultMax(frame),
		env: { ...opt(frame, "env", isStringMap, "an object of strings") },
		subagents: parseSubagents(frame, models),
		agents: parseAgents(frame, new Set(models.map(m => m.id))),
		edit: { ...opt(frame, "edit", isEditTools, 'an object of "apply_patch"') },
		worker_activity: opt(frame, "worker_activity", isBool, "a boolean") ?? false,
		worker_commands: opt(frame, "worker_commands", isBool, "a boolean") ?? false,
		request_ids: opt(frame, "request_ids", isBool, "a boolean") ?? false,
		compaction: opt(frame, "compaction", isBool, "a boolean") ?? false,
		async_jobs: opt(frame, "async_jobs", isBool, "a boolean") ?? false,
		...(round_limit !== undefined && { round_limit }),
		...(browser && { browser }),
		...(code_kernel && { code_kernel }),
		...(write !== undefined && { write }),
		...(subagent_prompt !== undefined && { subagent_prompt }),
		...(takes_over !== undefined && { takes_over }),
	};
}

/** Decodes one stdin line. Throws {@link FrameError} named `malformed`, `version`, or `unknown_frame`. */
export function parseCoreFrame(line: string): CoreFrame {
	let frame: unknown;
	try {
		frame = JSON.parse(line);
	} catch {
		throw new FrameError("malformed", "the line is not JSON");
	}
	if (!isObject(frame) || typeof frame.type !== "string")
		throw new FrameError("malformed", "a frame is a JSON object with a string type");
	switch (frame.type) {
		case "line":
			return { type: "line", line: str(frame, "line") };
		case "open":
			return parseOpen(frame);
		case "note":
			return { type: "note", note_id: str(frame, "note_id"), text: str(frame, "text") };
		case "say": {
			const when = str(frame, "when");
			if (when !== "now" && when !== "after") throw malformed("say", `"when" is "now" or "after"`);
			return {
				type: "say",
				text: str(frame, "text"),
				when,
				notes: opt(frame, "notes", isString, "a string"),
				images: imagesField(frame),
				may_end_empty: opt(frame, "may_end_empty", isBool, "a boolean"),
				ack: opt(frame, "ack", isString, "a string"),
			};
		}
		case "stop":
			return { type: frame.type };
		case "hold": {
			const hard = opt(frame, "hard", isBool, "a boolean");
			const keep_subagents = opt(frame, "keep_subagents", isBool, "a boolean");
			return { type: "hold", ...(hard !== undefined && { hard }), ...(keep_subagents !== undefined && { keep_subagents }) };
		}
		case "retry": {
			if (frame.images !== undefined && frame.images !== false)
				throw malformed("retry", `"images" is false when present`);
			const may_end_empty = opt(frame, "may_end_empty", isBool, "a boolean");
			return {
				type: "retry",
				...(frame.images === false && { images: false as const }),
				...(may_end_empty !== undefined && { may_end_empty }),
			};
		}
		case "tool_result":
			return {
				type: "tool_result",
				id: str(frame, "id"),
				text: str(frame, "text"),
				is_error: bool(frame, "is_error"),
				note: opt(frame, "note", isString, "a string"),
				gate: opt(frame, "gate", isBool, "a boolean"),
			};
		case "verdict": {
			const verdict = str(frame, "verdict");
			if (verdict !== "allow" && verdict !== "block") throw malformed("verdict", `"verdict" is "allow" or "block"`);
			return {
				type: "verdict",
				id: str(frame, "id"),
				verdict,
				reason: opt(frame, "reason", isString, "a string"),
				note: opt(frame, "note", isString, "a string"),
				gate: opt(frame, "gate", isBool, "a boolean"),
			};
		}
		case "masked":
			return { type: "masked", id: str(frame, "id"), texts: req(frame, "texts", isStringList, "a list of strings") };
		case "counted":
			return { type: "counted", id: str(frame, "id") };
		case "continue":
			return { type: "continue", id: str(frame, "id") };
		case "detach_accepted":
			return {
				type: "detach_accepted",
				id: str(frame, "id"),
				job_id: opt(frame, "job_id", isString, "a string"),
				error: opt(frame, "error", isString, "a string"),
			};
		case "background_result": {
			const rawItems = req(frame, "items", isObjList, "a list of objects");
			const items: BackgroundItem[] = rawItems.map(item => {
				const f = { ...item, type: "background_result" };
				const status = req(f, "status", isString, "a string", 'in "items", ');
				if (status !== "completed" && status !== "failed")
					throw malformed("background_result", 'in "items", "status" must be "completed" or "failed"');
				return {
					id: req(f, "id", isString, "a string", 'in "items", '),
					label: req(f, "label", isString, "a string", 'in "items", '),
					status,
					text: req(f, "text", isString, "a string", 'in "items", '),
					observed_at: req(f, "observed_at", isNumber, "a number", 'in "items", '),
					queued_at: req(f, "queued_at", isNumber, "a number", 'in "items", '),
				};
			});
			return { type: "background_result", items };
		}
		default:
			throw new FrameError("unknown_frame", `no frame is named "${frame.type}"`);
	}
}

export const nonNegativeMs = (ms: number): number => (Number.isFinite(ms) ? Math.max(0, Math.round(ms)) : 0);
export const retryAfterMs = (ms: number): number => (Number.isFinite(ms) ? Math.max(0, Math.ceil(ms)) : 0);

let frameFd = 1;
export function sendFramesTo(fd: number): void {
	frameFd = fd;
}

/** Blocking write so `line` frames reach the pipe before execution continues. */
export function sendFrame(frame: EngineFrame): void {
	const bytes = Buffer.from(`${stringifyJsonLine(frame)}\n`, "utf8");
	let written = 0;
	while (written < bytes.length) {
		try {
			written += fs.writeSync(frameFd, bytes, written);
		} catch (error) {
			if ((error as NodeJS.ErrnoException).code !== "EAGAIN") throw error;
			Bun.sleepSync(1);
		}
	}
}
