import { isRecord } from "@lina-agent-runtime/utils";
import { MCPErrorCode } from "./protocol";
import type { JsonRpcError } from "./types";

/** MCP transport used by a failed operation. */
export type MCPTransportKind = "http" | "stdio" | "unknown";

/** Protocol stage at which an MCP operation failed; `redirect` is anything after the server redirected the request. */
export type MCPFailureStage = "connect" | "send" | "redirect" | "receive" | "decode" | "protocol";

/** Stable failure classes exposed in MCP tool diagnostics. */
export type MCPFailureClass =
	| "connect"
	| "timeout"
	| "eof"
	| "reset"
	| "malformed_response"
	| "json_rpc"
	| "http_status"
	| "closed"
	| "unknown";

interface MCPTransportErrorOptions {
	transport: MCPTransportKind;
	stage: MCPFailureStage;
	failure: MCPFailureClass;
	message: string;
	/** {@link MCPTransportError.answer}, when `message` is already masked. */
	answer?: string;
	retryable: boolean;
	code?: string | number;
	data?: string;
	traceId?: string;
	rpc?: JsonRpcError;
	cause?: unknown;
}

const MAX_MESSAGE_CHARS = 1_000;
const MAX_ANSWER_CHARS = 4_000;
const MAX_DATA_CHARS = 2_000;
const MAX_TRACE_ID_CHARS = 128;
const MAX_DATA_STRING_CHARS = 256;
const MAX_DATA_DEPTH = 5;
const MAX_DATA_ENTRIES = 30;
const FETCH_VERBOSE_ADVICE =
	/\s*For more information, pass `verbose: true` in the second argument to fetch\(\)\.?\s*$/i;
// Substring match, not exact: compound names (`client_secret`, `clientSecret`,
// `private_key`, `signingSecret`, `access_token`) must classify as secrets so
// their values never reach the exposed `data:` diagnostic.
const SECRET_KEY =
	/(?:authorization|bearer|cookie|secret|passw(?:or)?d|pwd|token|credential|api[-_]?key|private[-_]?key|access[-_]?key|signature)/i;
const TRACE_KEYS = /^(?:trace[-_]?id|request[-_]?id|correlation[-_]?id|traceparent)$/i;

export class MCPTransportError extends Error {
	/** Transport implementation handling the failed operation. */
	readonly transport: MCPTransportKind;
	/**
	 * Protocol stage reached before failure. `connect` means that the request
	 * was not sent. `redirect` means that the server that got it sent us
	 * elsewhere, so no later address can tell whether it ran.
	 */
	readonly stage: MCPFailureStage;
	/** Stable machine-readable failure classification. */
	readonly failure: MCPFailureClass;
	/** Whether the request certainly did not run, so that it may be sent again once the connection is restored. */
	readonly retryable: boolean;
	/** Transport, HTTP, subprocess, or JSON-RPC error code when available. */
	readonly code: string | number | undefined;
	/** Bounded, credential-redacted JSON-RPC error data. */
	readonly data: string | undefined;
	/** Safe server trace or request identifier. */
	readonly traceId: string | undefined;
	/**
	 * The server's JSON-RPC error as received, for {@link createMCPJsonRpcError}
	 * failures. The MCP host forwards it to sessions, unchanged unless it poses as
	 * the host's own report (see `encodeHostError`): `data` drives
	 * protocol decisions (`supported` versions, required capabilities) that the
	 * redacted {@link data} string cannot.
	 */
	readonly rpc: JsonRpcError | undefined;
	readonly #answer: string;

	constructor(options: MCPTransportErrorOptions) {
		super(
			sanitizeDiagnosticText(options.message, MAX_MESSAGE_CHARS),
			options.cause === undefined ? undefined : { cause: options.cause },
		);
		this.name = "MCPTransportError";
		const answer = options.answer ?? options.message;
		// Its end holds the sign-in challenge.
		this.#answer =
			answer.length <= MAX_ANSWER_CHARS
				? answer
				: answer.slice(0, MAX_ANSWER_CHARS / 2) + answer.slice(-MAX_ANSWER_CHARS / 2);
		this.transport = options.transport;
		this.stage = options.stage;
		this.failure = options.failure;
		this.retryable = options.retryable;
		this.code = options.code;
		this.data = options.data;
		this.traceId = options.traceId;
		this.rpc = options.rpc;
	}

	/**
	 * The message before secrets were masked. The client reads sign-in addresses, the challenge and an expired session
	 * from it, which masking may hide. Never show it, log it or send it to an agent.
	 */
	get answer(): string {
		return this.#answer;
	}
}

/** What the server said, for a decision; see {@link MCPTransportError.answer}. */
export function serverAnswer(error: Error): string {
	return error instanceof MCPTransportError ? error.answer : error.message;
}

/**
 * What a plain value holds is no wording: `token=req-401` asks for no sign-in. These run one after the other, so that
 * `Invalid bearer token: unauthorized` keeps its last word. They decide only; {@link sanitizeDiagnosticText} masks.
 */
const PLAIN_VALUES = [
	/\b((?:Bearer|Basic)\s+)(?![\w.~+/-]+\s*=\s*")[^\s,;]+/gi,
	/([?&](?:access[-_]?token|api[-_]?key|key|token|secret|password)=)[^&#\s]+/gi,
	/((?:authorization|api[-_]?key|private[-_]?key|access[-_]?key|token|secret|passw(?:or)?d|pwd|credential)\s*[:=]\s*)[^\s,;}]+/gi,
];

/** What the server said, for a decision by its words: without its plain values, and no more than a message is long. */
export function serverWording(error: MCPTransportError): string {
	return PLAIN_VALUES.reduce((text, value) => text.replace(value, `$1${MASKED}`), error.answer).slice(
		0,
		MAX_MESSAGE_CHARS,
	);
}

/**
 * Statuses of a server that is likely restarting or being redeployed: its
 * connection is worth restoring. None of them says whether a request ran.
 */
export const UNAVAILABLE_STATUS: Record<number, true> = { 404: true, 502: true, 503: true };

/** `Could not find session` is the Python SDK's HTTP+SSE answer. */
export const LOST_SESSION =
	/(?:unknown|expired|invalid) session|session (?:not found|expired|is invalid)|could not find session/i;

/**
 * Whether a server's error speaks of a lost session: a reason to open a new
 * one, but no proof that the request did not run, as the words may be about a
 * session of the service behind the tool. Only the upstream that held the
 * session can tell, and says so with {@link MCPTransportError.retryable}.
 */
export function reportsLostSession(error: MCPTransportError): boolean {
	return (error.failure === "http_status" || error.failure === "json_rpc") && LOST_SESSION.test(error.answer);
}

/** Prevent replay once a request may have reached the server, `redirected` when that server sent us elsewhere. */
export function nonRetryableMCPTransportError(error: MCPTransportError, redirected = false): MCPTransportError {
	if (!error.retryable && !redirected) return error;
	return new MCPTransportError({
		transport: error.transport,
		stage: redirected ? "redirect" : error.stage === "connect" ? "receive" : error.stage,
		failure: error.failure,
		message: error.message,
		answer: error.answer,
		retryable: false,
		code: error.code,
		data: error.data,
		traceId: error.traceId,
		rpc: error.rpc,
		cause: error.cause,
	});
}

function errorCode(error: unknown): string | number | undefined {
	if (!isRecord(error)) return undefined;
	if (typeof error.code === "string" || typeof error.code === "number") return error.code;
	return error.cause === undefined ? undefined : errorCode(error.cause);
}

const MASKED = "[redacted]";
// Every rule marks ranges of the text as the server sent it, and all of them are masked: no rule can undo another.
// Each pattern matches what stands before a secret.
/** A credential is token68; `Bearer name="…"` is a WWW-Authenticate challenge, which stays readable. */
const SCHEME = /\b(?:Bearer|Basic)\s+(?![\w.~+/-]+\s*=\s*")/gi;
const QUERY_NAME = /[?&](?:access[-_]?token|api[-_]?key|key|token|secret|password)=/gi;
const PLAIN_NAME =
	/(?:authorization|api[-_]?key|private[-_]?key|access[-_]?key|token|secret|passw(?:or)?d|pwd|credentials?)\s*[:=]\s*/gi;
/** The one word that is masked after each, at least. */
const WORD_AFTER = [
	[SCHEME, String.raw`[^\s,;]+`],
	[QUERY_NAME, String.raw`[^&#\s]+`],
	[PLAIN_NAME, String.raw`[^\s,;}]+`],
] as const;
// A quote inside quoted JSON has backslashes before it, or is written `\u0022`.
const QUOTE = String.raw`\\*["']|\\+u002[27]`;
const QUOTED_NAME = new RegExp(
	String.raw`(${QUOTE})((?:[^"'\\]|\\+(?:/|u(?!002[27])[0-9a-f]{4}))+?)\1\s*(?::|=>?)\s*`,
	"gi",
);
/** Names an address, not a secret: `token_url`, `authorization_endpoint`. */
const ADDRESS_KEY = /(?:url|uri|endpoint)$/i;

type Range = [start: number, end: number];

/** What `pattern` matches exactly at `at`. */
function matchAt(pattern: string, text: string, at: number): string | undefined {
	const sticky = new RegExp(pattern, "iy");
	sticky.lastIndex = at;
	return sticky.exec(text)?.[0];
}

/** Where the text ends that `quote` opened before `at`: at its closing quote, else at the end of `text`. */
function quotedEnd(text: string, quote: string, at: number): number {
	const sign = quote.replace(/^\\+/, "");
	const depth = quote.length - sign.length;
	const quotes = new RegExp(QUOTE, "gi");
	quotes.lastIndex = at;
	for (let found = quotes.exec(text); found; found = quotes.exec(text)) {
		if (!found[0].endsWith(sign)) continue;
		const more = found[0].length - quote.length;
		// Fewer backslashes: the text around this one ends here.
		if (more < 0) return found.index;
		// Backslashes that come in pairs at this depth belong to the text; any other number escapes the quote.
		if (more % (2 * (depth + 1)) !== 0) continue;
		// SQL and CSV write a quote twice.
		if (depth === 0 && text[quotes.lastIndex] === sign) quotes.lastIndex++;
		else return quotes.lastIndex - quote.length;
	}
	return text.length;
}

/** Where the list or object that opens at `at` ends: after its last bracket, else at the end of `text`. */
function bracketsEnd(text: string, at: number): number {
	const signs = new RegExp(String.raw`[[\]{}]|${QUOTE}`, "gi");
	signs.lastIndex = at;
	let open = 0;
	for (let found = signs.exec(text); found; found = signs.exec(text)) {
		const sign = found[0];
		if (sign === "[" || sign === "{") open++;
		else if (sign !== "]" && sign !== "}") signs.lastIndex = quotedEnd(text, sign, signs.lastIndex) + sign.length;
		else if (--open === 0) return signs.lastIndex;
	}
	return text.length;
}

/** The value that starts at `at`: a quoted text without its quotes, a whole list or object, or one word. */
function valueAt(text: string, at: number): Range {
	const start = at + (matchAt(String.raw`[bru]{1,2}(?=["'])`, text, at)?.length ?? 0);
	const quote = matchAt(QUOTE, text, start);
	if (quote !== undefined) return [start + quote.length, quotedEnd(text, quote, start + quote.length)];
	if (text[start] === "[" || text[start] === "{") return [start, bracketsEnd(text, start)];
	return [start, start + (matchAt(String.raw`[^\s,}\]]+`, text, start)?.length ?? 0)];
}

function secretRanges(text: string): Range[] {
	const ranges: Range[] = [];
	for (const [name, word] of WORD_AFTER) {
		for (const { 0: found, index } of text.matchAll(name)) {
			const at = index + found.length;
			ranges.push([at, at + (matchAt(word, text, at)?.length ?? 0)]);
			if (name !== QUERY_NAME) ranges.push(valueAt(text, at));
		}
	}
	for (const found of text.matchAll(QUOTED_NAME)) {
		const name = found[2].replace(/\\+u([0-9a-f]{4})/gi, (_, code) => String.fromCharCode(Number.parseInt(code, 16)));
		const at = found.index + found[0].length;
		if (!SECRET_KEY.test(name) || ADDRESS_KEY.test(name)) continue;
		if (matchAt(String.raw`(?:null|true|false)(?![^\s,;}\]"'])`, text, at) === undefined)
			ranges.push(valueAt(text, at));
	}
	return ranges.filter(([start, end]) => end > start).sort((a, b) => a[0] - b[0]);
}

function maskSecrets(text: string): string {
	let masked = "";
	let shown = -1;
	for (const [start, end] of secretRanges(text)) {
		if (start > shown) masked += text.slice(Math.max(shown, 0), start) + MASKED;
		shown = Math.max(shown, end);
	}
	return masked + text.slice(Math.max(shown, 0));
}

/** `value` as a person or an agent may read it: its secrets masked, and at most `maxChars` long. */
export function sanitizeDiagnosticText(value: string, maxChars = MAX_MESSAGE_CHARS): string {
	// A server chooses the length. A secret follows its name, so one that this cuts is still masked.
	return maskSecrets(value.slice(0, maxChars * 4).replace(FETCH_VERBOSE_ADVICE, ""))
		.slice(0, maxChars)
		.trim();
}

function sanitizeData(value: unknown, depth: number, seen: WeakSet<object>): unknown {
	if (depth > MAX_DATA_DEPTH) return "[truncated]";
	if (typeof value === "string") return sanitizeDiagnosticText(value, MAX_DATA_STRING_CHARS);
	if (typeof value === "number" || typeof value === "boolean" || value === null) return value;
	if (Array.isArray(value)) {
		if (seen.has(value)) return "[circular]";
		seen.add(value);
		return value.slice(0, MAX_DATA_ENTRIES).map(item => sanitizeData(item, depth + 1, seen));
	}
	if (!isRecord(value)) return String(value);
	if (seen.has(value)) return "[circular]";
	seen.add(value);
	const result: Record<string, unknown> = {};
	let count = 0;
	for (const key in value) {
		if (count++ === MAX_DATA_ENTRIES) break;
		const item = value[key];
		result[key] = SECRET_KEY.test(key) ? "[redacted]" : sanitizeData(item, depth + 1, seen);
	}
	return result;
}

function serializeData(value: unknown): string | undefined {
	if (value === undefined) return undefined;
	try {
		const serialized = JSON.stringify(sanitizeData(value, 0, new WeakSet()));
		if (serialized.length <= MAX_DATA_CHARS) return serialized;
		let previewChars = MAX_DATA_CHARS - 64;
		for (;;) {
			const bounded = JSON.stringify({ truncated: true, preview: serialized.slice(0, previewChars) });
			if (bounded.length <= MAX_DATA_CHARS) return bounded;
			previewChars -= bounded.length - MAX_DATA_CHARS;
		}
	} catch {
		return undefined;
	}
}

function safeTraceId(value: unknown): string | undefined {
	if (typeof value !== "string") return undefined;
	const trimmed = value.trim();
	if (!trimmed || trimmed.length > MAX_TRACE_ID_CHARS || !/^[A-Za-z0-9._:/-]+$/.test(trimmed)) return undefined;
	return trimmed;
}

function findTraceId(value: unknown, depth = 0): string | undefined {
	if (depth > MAX_DATA_DEPTH || !isRecord(value)) return undefined;
	for (const key in value) {
		const item = value[key];
		if (TRACE_KEYS.test(key)) {
			const traceId = safeTraceId(item);
			if (traceId) return traceId;
		}
		const nested = findTraceId(item, depth + 1);
		if (nested) return nested;
	}
	return undefined;
}

/** Extract a safe request or trace identifier from MCP HTTP response headers. */
export function mcpTraceIdFromHeaders(headers: Headers): string | undefined {
	for (const name of ["traceparent", "x-request-id", "x-trace-id", "x-correlation-id", "cf-ray"]) {
		const traceId = safeTraceId(headers.get(name));
		if (traceId) return traceId;
	}
	return undefined;
}

/** Preserve a server-provided JSON-RPC error without exposing credential-shaped data. */
export function createMCPJsonRpcError(
	transport: MCPTransportKind,
	error: JsonRpcError,
	traceId?: string,
): MCPTransportError {
	return new MCPTransportError({
		transport,
		stage: "protocol",
		failure: "json_rpc",
		message:
			error.code === MCPErrorCode.MissingRequiredClientCapability
				? missingCapabilityMessage(error)
				: `MCP error ${error.code}: ${error.message}`,
		retryable: false,
		code: error.code,
		data: serializeData(error.data),
		traceId: safeTraceId(traceId) ?? findTraceId(error.data),
		rpc: error,
	});
}

/** The capabilities a `MissingRequiredClientCapabilityError` (-32021) lists in `data.requiredCapabilities`. */
function requiredCapabilities(error: JsonRpcError): string[] {
	const required = isRecord(error.data) ? error.data.requiredCapabilities : undefined;
	return isRecord(required) ? Object.keys(required) : [];
}

/** The message of a `MissingRequiredClientCapabilityError`: which capabilities the server needs. */
function missingCapabilityMessage(error: JsonRpcError): string {
	const names = requiredCapabilities(error);
	const listed = names.length > 0 ? names.map(name => `"${name}"`).join(", ") : "it did not name";
	return `MCP error ${error.code}: the server needs the client capability ${listed}, which this request did not declare`;
}

/**
 * Classify an arbitrary transport exception while removing runtime-only advice.
 * Only a failure to connect proves by itself that a request never ran; a lost
 * connection or an unavailable status does so only while still connecting.
 */
export function normalizeMCPTransportError(
	error: unknown,
	options: { transport: MCPTransportKind; stage: MCPFailureStage; traceId?: string },
): MCPTransportError {
	if (error instanceof MCPTransportError) return error;
	const message = sanitizeDiagnosticText(error instanceof Error ? error.message : String(error), MAX_MESSAGE_CHARS);
	let code = errorCode(error);
	const normalizedCode = typeof code === "string" ? code.toUpperCase() : code;
	const httpStatusMatch = /^HTTP (\d{3}):/i.exec(message);
	const connecting = options.stage === "connect";
	let failure: MCPFailureClass = "unknown";
	let retryable = false;

	if (httpStatusMatch) {
		// Before any text match: the body may quote an error of whatever the server itself could not reach.
		const status = Number(httpStatusMatch[1]);
		code = status;
		failure = "http_status";
		retryable = connecting && Object.hasOwn(UNAVAILABLE_STATUS, status);
	} else if (
		normalizedCode === "ECONNREFUSED" ||
		normalizedCode === "CONNECTIONREFUSED" ||
		normalizedCode === "ENETUNREACH" ||
		normalizedCode === "EHOSTUNREACH" ||
		normalizedCode === "ENOTFOUND" ||
		normalizedCode === "EAI_AGAIN" ||
		normalizedCode === "FAILEDTOOPENSOCKET" ||
		/\b(?:ECONNREFUSED|ConnectionRefused|ENETUNREACH|EHOSTUNREACH|ENOTFOUND|EAI_AGAIN|FailedToOpenSocket)\b/i.test(
			message,
		)
	) {
		failure = "connect";
		retryable = true;
	} else if (normalizedCode === "ECONNRESET" || /\bECONNRESET\b/i.test(message)) {
		failure = "reset";
		retryable = connecting;
	} else if (normalizedCode === "EPIPE" || /\b(?:EPIPE|eof|transport closed|socket closed)\b/i.test(message)) {
		failure = "eof";
		retryable = connecting;
	} else if (/timeout|timed out/i.test(message)) {
		failure = "timeout";
		retryable = false;
	} else if (
		error instanceof SyntaxError ||
		/(?:invalid|unexpected end).*(?:json|jsonl)|jsonl? (?:parse|parser) error|malformed/i.test(message)
	) {
		failure = "malformed_response";
	} else if (/not connected/i.test(message)) {
		failure = "connect";
		retryable = true;
	} else if (/connection failed|fetch failed|network error/i.test(message)) {
		// Runtimes say this for a connection lost after sending, too.
		failure = "connect";
		retryable = connecting;
	}

	return new MCPTransportError({
		transport: options.transport,
		stage:
			failure === "connect" && retryable ? "connect" : failure === "malformed_response" ? "decode" : options.stage,
		failure,
		message: message || "Unknown MCP transport failure",
		answer: error instanceof Error ? error.message : String(error),
		retryable,
		code,
		traceId: safeTraceId(options.traceId),
		cause: error,
	});
}

/** Whether a server answered with an error that leaves open whether it ran the request. */
function outcomeUnknown(error: MCPTransportError): boolean {
	if (error.retryable || error.stage === "connect") return false;
	if (error.stage === "redirect" || reportsLostSession(error)) return true;
	// A 3xx sends us elsewhere. Other 4xx refuse the request; 404 and 408 also come from proxies in front of a server that got it.
	return (
		error.failure === "http_status" &&
		typeof error.code === "number" &&
		(error.code < 400 || error.code >= 500 || error.code === 404 || error.code === 408)
	);
}

function nextStep(error: MCPTransportError): string {
	if (outcomeUnknown(error)) {
		return "The server's answer does not say whether the request ran, so it may already have run; check its effect before retrying. If it did not run, check the MCP server's status and endpoint.";
	}
	if (
		!error.retryable &&
		error.stage !== "connect" &&
		(error.failure === "connect" ||
			error.failure === "eof" ||
			error.failure === "reset" ||
			error.failure === "closed")
	) {
		return "The connection was lost after the request was sent, so it may already have run; check its effect before retrying.";
	}
	switch (error.failure) {
		case "connect":
			return "Check that the MCP server is running and reachable, then retry.";
		case "timeout":
			return `Raise this server's \`timeout\` (ms) in its MCP config or set OMP_MCP_TIMEOUT_MS; the request ${error.stage === "connect" ? "was not sent" : "outcome is unknown"}.`;
		case "eof":
		case "reset":
			return error.transport === "stdio"
				? "Inspect the MCP subprocess logs, restart the server, then retry."
				: "Check the MCP server logs and availability, then retry.";
		case "malformed_response":
			return "Inspect the MCP server logs for an invalid JSON-RPC response.";
		case "json_rpc":
			if (error.rpc?.code === MCPErrorCode.MissingRequiredClientCapability) {
				return requiredCapabilities(error.rpc).includes("elicitation")
					? "The server asks questions, which a tool call can answer only where omp can show it a form: the TUI, --mode rpc-ui, or an ACP client with forms. Retrying here fails the same way."
					: "omp does not offer this capability, so retrying fails the same way.";
			}
			return "Address the server-reported MCP error before retrying.";
		case "http_status":
			return error.retryable
				? "Check the MCP server status, then retry."
				: "Check the MCP endpoint and authentication configuration.";
		case "closed":
			return "Reconnect the MCP server, then retry.";
		case "unknown":
			return "Inspect the MCP server logs and transport configuration.";
	}
}

/** Render an MCP tool failure as stable, actionable diagnostic fields. */
export function formatMCPToolFailure(error: unknown, serverName: string, toolName: string): string {
	// Only a transport knows that a call was not sent; any other error may quote the server.
	const diagnostic =
		error instanceof MCPTransportError
			? error
			: nonRetryableMCPTransportError(
					normalizeMCPTransportError(error, { transport: "unknown", stage: "protocol" }),
				);
	const lines = [
		"MCP failure",
		`server: ${sanitizeDiagnosticText(serverName, MAX_MESSAGE_CHARS)}`,
		`tool: ${sanitizeDiagnosticText(toolName, MAX_MESSAGE_CHARS)}`,
		`transport: ${diagnostic.transport}`,
		`stage: ${diagnostic.stage}`,
		`failure: ${diagnostic.failure}`,
		`retryable: ${diagnostic.retryable ? "yes" : "no"}`,
		`message: ${diagnostic.message}`,
	];
	if (diagnostic.code !== undefined) lines.push(`code: ${String(diagnostic.code)}`);
	if (diagnostic.traceId !== undefined) lines.push(`trace_id: ${diagnostic.traceId}`);
	if (diagnostic.data !== undefined) lines.push(`data: ${diagnostic.data}`);
	lines.push(`next: ${nextStep(diagnostic)}`);
	return lines.join("\n");
}

/** An error's text for a log. A `SyntaxError` quotes what it could not parse, which is a server's text. */
export function errorForLog(error: unknown): string {
	if (error instanceof SyntaxError) return error.name;
	return error instanceof Error ? error.message : String(error);
}
