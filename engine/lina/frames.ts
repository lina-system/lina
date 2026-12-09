/**
 * The engine's side of the wire between the core and the engine (docs/core/engine.md): one JSON
 * object per line on stdin and stdout. Frames are parsed here, once, so the rest of the engine
 * works with typed values.
 */
import * as fs from "node:fs";
import type { ToolTier } from "@oh-my-pi/pi-agent-core";
import type { ImageContent } from "@oh-my-pi/pi-ai";

export const PROTOCOL_VERSION = 1;

export type ErrorName = "version" | "malformed" | "unknown_frame" | "failed";

/** A failure the core is told about by one `error` frame before the engine exits. */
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
}

export interface ModelSpec {
	id: string;
	api: string;
	base_url: string;
	api_key?: string;
	context_window: number;
	max_output: number;
	reasoning: boolean;
	/** Whether requests to it carry image parts. */
	images: boolean;
}

/** How hard the model reasons in the session; `none` turns reasoning off. */
export const EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
export type Effort = (typeof EFFORTS)[number];

/** An MCP server the session may use: a program spoken to over stdio, or a Streamable HTTP address. */
export type McpServerSpec = { name: string; timeout_ms?: number } & (
	| { command: string; args?: string[]; env?: Record<string, string> }
	| { url: string; headers?: Record<string, string> }
);

export interface OpenFrame {
	type: "open";
	version: number;
	system_prompt: string;
	tools: HostToolSpec[];
	models: ModelSpec[];
	model: string;
	effort: Effort;
	/** What the session belongs to, which every model request names to the gateway as `session-id`. */
	session: string;
	mcp_servers: McpServerSpec[];
	/** The longest a command may run, in seconds: the core's tool limit. 0, or absent, sets none. */
	tool_limit: number;
	/** What each command `bash` runs gets in its environment, and nothing else of the engine: names to values. */
	env: Record<string, string>;
	/** How many of the stored lines, from the first, are of turns that have ended. 0, or absent, when none is. */
	ended_lines: number;
}

export interface SayFrame {
	type: "say";
	text: string;
	when: "now" | "after";
	/** What the core tells the model this turn; the user message is `notes`, a blank line, then `text`. */
	notes?: string;
	/** The images of the message, in order; on the wire each is a data URL. */
	images?: ImageContent[];
}

export interface StopFrame {
	type: "stop";
}

export interface RetryFrame {
	type: "retry";
	/** `false`: this run and every later request of the session carry no image part. */
	images?: false;
}

/** Send no further model request of this turn: say `held` where the next one would go. */
export interface HoldFrame {
	type: "hold";
}

export interface ToolResultFrame {
	type: "tool_result";
	id: string;
	text: string;
	is_error: boolean;
}

export interface VerdictFrame {
	type: "verdict";
	id: string;
	verdict: "allow" | "block";
	reason?: string;
}

/** The texts of the `mask` with this `id`, each as the core redacted it, in the order they were sent. */
export interface MaskedFrame {
	type: "masked";
	id: string;
	texts: string[];
}

/** One stored line of the session being reopened; the core sends them, in order, before `open`. */
export interface LineFrame {
	type: "line";
	line: string;
}

export type CoreFrame =
	| LineFrame
	| OpenFrame
	| SayFrame
	| StopFrame
	| RetryFrame
	| HoldFrame
	| ToolResultFrame
	| VerdictFrame
	| MaskedFrame;

export interface UsageFrame {
	type: "usage";
	model: string;
	input: number;
	output: number;
	cache_read: number;
	cache_write: number;
	cost?: number;
	/** The message's `timestamp`, in ms since the epoch. */
	started_at: number;
	/** From `started_at` until the message ended. */
	duration_ms: number;
	/** From `started_at` until the first text or tool-call delta; absent when none came. */
	first_token_ms?: number;
	/** The call ended in an error; an aborted one is not failed. */
	failed: boolean;
}

/**
 * May the engine run one of its own tools? `tier` is what the tool declares for this call; `targets`,
 * present only when the tool reports any, are the resolved files, folders or addresses it touches.
 */
export interface AskFrame {
	type: "ask";
	id: string;
	/** The model's id of the tool call, as the session's line carries it. */
	call: string;
	tool: string;
	arguments: Record<string, unknown>;
	tier: ToolTier;
	targets?: string[];
	/** The MCP server of the tool, present only for an MCP tool. */
	server?: string;
}

export interface SettledError {
	message: string;
	status?: number;
	retry_after_ms?: number;
	/** Present when no model call ended the turn: there is nothing to run again. */
	model_call?: false;
	/** The failed call's request carried image parts. */
	images?: true;
}

/**
 * One file or page a call read, or what an MCP server's tool answered. `call` is the model's id of that call; `source`
 * is the path, the addresses, or for a `tool_result` the tool's name.
 */
export type ReadFrame = {
	type: "read";
	tool: string;
	call: string;
	kind: "file" | "web_page" | "tool_result";
	source: string;
} & ({ text: string } | { sha256: string; bytes: number });

export type EngineFrame =
	| { type: "hello"; version: number }
	| LineFrame
	| { type: "rewrite"; from: number; lines: string[]; size: number }
	/** `call` is the model's id of the tool call, as the session's line carries it. */
	| { type: "tool_call"; id: string; call: string; tool: string; arguments: Record<string, unknown> }
	| AskFrame
	/** The texts of one result of the engine's own tools, which the model reads only as the core's `masked` returns them. */
	| { type: "mask"; id: string; texts: string[] }
	/** `answer` is the decimal `timestamp` of the assistant message the text belongs to. */
	| { type: "piece"; answer: string; text: string }
	| UsageFrame
	| ReadFrame
	/** The turn stands before a model request it will not send; every line up to there is out. */
	| { type: "held" }
	| { type: "settled"; says: number; outcome: "completed" | "stopped" | "failed"; error?: SettledError }
	| { type: "error"; name: ErrorName; message: string };

type JsonObject = Record<string, unknown>;

function isObject(value: unknown): value is JsonObject {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

function malformed(type: string, problem: string): FrameError {
	return new FrameError("malformed", `frame "${type}": ${problem}`);
}

function stringField(frame: JsonObject, key: string): string {
	const value = frame[key];
	if (typeof value !== "string") throw malformed(String(frame.type), `"${key}" must be a string`);
	return value;
}

function numberField(frame: JsonObject, key: string): number {
	const value = frame[key];
	if (typeof value !== "number" || !Number.isFinite(value)) {
		throw malformed(String(frame.type), `"${key}" must be a number`);
	}
	return value;
}

function booleanField(frame: JsonObject, key: string): boolean {
	const value = frame[key];
	if (typeof value !== "boolean") throw malformed(String(frame.type), `"${key}" must be a boolean`);
	return value;
}

function listField(frame: JsonObject, key: string): JsonObject[] {
	const value = frame[key];
	if (!Array.isArray(value) || !value.every(isObject)) {
		throw malformed(String(frame.type), `"${key}" must be a list of objects`);
	}
	return value;
}

function imagesField(frame: JsonObject): ImageContent[] | undefined {
	const value = frame.images;
	if (value === undefined) return undefined;
	const type = String(frame.type);
	if (!Array.isArray(value)) throw malformed(type, `"images" must be a list`);
	return value.map(url => {
		const match = typeof url === "string" ? /^data:([^;,]+);base64,/.exec(url) : null;
		if (!match) throw malformed(type, `each of "images" is a base64 data URL`);
		return { type: "image", mimeType: match[1], data: (url as string).slice(match[0].length) };
	});
}

const isString = (value: unknown): value is string => typeof value === "string";
const isStringList = (value: unknown): value is string[] => Array.isArray(value) && value.every(isString);
const isStringMap = (value: unknown): value is Record<string, string> =>
	isObject(value) && Object.values(value).every(isString);
const isDuration = (value: unknown): value is number =>
	typeof value === "number" && Number.isFinite(value) && value > 0;

function serverField<T>(value: unknown, is: (value: unknown) => value is T, rule: string): T {
	if (!is(value)) throw malformed("open", `in "mcp_servers", ${rule}`);
	return value;
}

function optionalServerField<T>(value: unknown, is: (value: unknown) => value is T, rule: string): T | undefined {
	return value === undefined ? undefined : serverField(value, is, rule);
}

function parseMcpServers(open: JsonObject): McpServerSpec[] {
	const names = new Set<string>();
	return listField(open, "mcp_servers").map(entry => {
		const name = serverField(entry.name, isString, `"name" must be a string`);
		if (names.has(name)) throw malformed("open", `two MCP servers are named "${name}"`);
		names.add(name);
		if ((entry.command === undefined) === (entry.url === undefined)) {
			throw malformed("open", `an MCP server has exactly one of "command" and "url"`);
		}
		// 0 would be no limit: a server that never answers would keep the session from opening.
		const timeout_ms = optionalServerField(entry.timeout_ms, isDuration, `"timeout_ms" must be a positive number`);
		if (entry.url !== undefined) {
			const url = serverField(entry.url, isString, `"url" must be a string`);
			const headers = optionalServerField(entry.headers, isStringMap, `"headers" must be an object of strings`);
			return { name, url, headers, timeout_ms };
		}
		const command = serverField(entry.command, isString, `"command" must be a string`);
		const args = optionalServerField(entry.args, isStringList, `"args" must be a list of strings`);
		const env = optionalServerField(entry.env, isStringMap, `"env" must be an object of strings`);
		return { name, command, args, env, timeout_ms };
	});
}

function parseToolLimit(open: JsonObject): number {
	if (open.tool_limit === undefined) return 0;
	const limit = numberField(open, "tool_limit");
	if (!Number.isInteger(limit) || limit < 0) throw malformed("open", `"tool_limit" must be a whole number of seconds`);
	return limit;
}

function parseEndedLines(open: JsonObject): number {
	if (open.ended_lines === undefined) return 0;
	const count = numberField(open, "ended_lines");
	if (!Number.isInteger(count) || count < 0) throw malformed("open", `"ended_lines" must be a whole number`);
	return count;
}

function parseOpen(frame: JsonObject): OpenFrame {
	const version = numberField(frame, "version");
	if (version !== PROTOCOL_VERSION) {
		throw new FrameError("version", `the engine speaks version ${PROTOCOL_VERSION}, open carries ${version}`);
	}
	const tools = listField(frame, "tools").map(tool => {
		if (!isObject(tool.parameters)) throw malformed("open", `tool "parameters" must be an object`);
		return {
			name: stringField(tool, "name"),
			description: stringField(tool, "description"),
			parameters: tool.parameters,
		};
	});
	const models = listField(frame, "models").map(model => ({
		id: stringField(model, "id"),
		api: stringField(model, "api"),
		base_url: stringField(model, "base_url"),
		api_key: model.api_key === undefined ? undefined : stringField(model, "api_key"),
		context_window: numberField(model, "context_window"),
		max_output: numberField(model, "max_output"),
		reasoning: booleanField(model, "reasoning"),
		images: booleanField(model, "images"),
	}));
	const effort = stringField(frame, "effort");
	if (!(EFFORTS as readonly string[]).includes(effort)) {
		throw malformed("open", `"effort" is one of ${EFFORTS.join(", ")}`);
	}
	return {
		type: "open",
		version,
		system_prompt: stringField(frame, "system_prompt"),
		tools,
		models,
		model: stringField(frame, "model"),
		effort: effort as Effort,
		session: stringField(frame, "session"),
		mcp_servers: parseMcpServers(frame),
		tool_limit: parseToolLimit(frame),
		env: parseEnv(frame),
		ended_lines: parseEndedLines(frame),
	};
}

function parseEnv(open: JsonObject): Record<string, string> {
	if (open.env === undefined) return {};
	if (!isStringMap(open.env)) throw malformed("open", `"env" must be an object of strings`);
	return { ...open.env };
}

/** Decodes one stdin line. Throws {@link FrameError} named `malformed` or `unknown_frame`. */
export function parseCoreFrame(line: string): CoreFrame {
	let frame: unknown;
	try {
		frame = JSON.parse(line);
	} catch {
		throw new FrameError("malformed", "the line is not JSON");
	}
	if (!isObject(frame) || typeof frame.type !== "string") {
		throw new FrameError("malformed", "a frame is a JSON object with a string type");
	}
	switch (frame.type) {
		case "line":
			return { type: "line", line: stringField(frame, "line") };
		case "open":
			return parseOpen(frame);
		case "say": {
			const when = stringField(frame, "when");
			if (when !== "now" && when !== "after") throw malformed("say", `"when" is "now" or "after"`);
			const notes = frame.notes === undefined ? undefined : stringField(frame, "notes");
			return { type: "say", text: stringField(frame, "text"), when, notes, images: imagesField(frame) };
		}
		case "stop":
			return { type: "stop" };
		case "retry":
			if (frame.images === undefined) return { type: "retry" };
			if (frame.images !== false) throw malformed("retry", `"images" is false when present`);
			return { type: "retry", images: false };
		case "hold":
			return { type: "hold" };
		case "tool_result":
			return {
				type: "tool_result",
				id: stringField(frame, "id"),
				text: stringField(frame, "text"),
				is_error: booleanField(frame, "is_error"),
			};
		case "verdict": {
			const verdict = stringField(frame, "verdict");
			if (verdict !== "allow" && verdict !== "block") throw malformed("verdict", `"verdict" is "allow" or "block"`);
			const reason = frame.reason === undefined ? undefined : stringField(frame, "reason");
			return { type: "verdict", id: stringField(frame, "id"), verdict, reason };
		}
		case "masked": {
			const texts = frame.texts;
			if (!Array.isArray(texts) || !texts.every(text => typeof text === "string")) {
				throw malformed("masked", `"texts" must be a list of strings`);
			}
			return { type: "masked", id: stringField(frame, "id"), texts };
		}
		default:
			throw new FrameError("unknown_frame", `no frame is named "${frame.type}"`);
	}
}

/** Clamps a millisecond duration to a non-negative integer for wire frame `u64` fields. */
export function nonNegativeMs(ms: number): number {
	return Number.isFinite(ms) ? Math.max(0, Math.round(ms)) : 0;
}

/** Rounds a retry delay up and clamps to a non-negative integer for wire frame `u64` fields. */
export function retryAfterMs(ms: number): number {
	return Number.isFinite(ms) ? Math.max(0, Math.ceil(ms)) : 0;
}

let frameFd = 1;

/** Frames go to this descriptor from now on; the entry points fd 1 elsewhere (`channel.ts`). */
export function sendFramesTo(fd: number): void {
	frameFd = fd;
}

/**
 * Writes one frame to the frame channel and returns once the bytes are in the pipe. The write is
 * blocking on purpose: a `line` frame is the session's only copy outside this process, and ordering
 * between frames must not depend on the event loop.
 */
export function sendFrame(frame: EngineFrame): void {
	const bytes = Buffer.from(`${JSON.stringify(frame)}\n`, "utf8");
	let written = 0;
	while (written < bytes.length) {
		try {
			written += fs.writeSync(frameFd, bytes, written);
		} catch (error) {
			// A full pipe on a non-blocking descriptor: the reader will drain it.
			if ((error as NodeJS.ErrnoException).code !== "EAGAIN") throw error;
			Bun.sleepSync(1);
		}
	}
}
