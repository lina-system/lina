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
	retryable: boolean;
	code?: string | number;
	data?: string;
	traceId?: string;
	rpc?: JsonRpcError;
	cause?: unknown;
}

const MAX_MESSAGE_CHARS = 1_000;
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

	constructor(options: MCPTransportErrorOptions) {
		super(
			sanitizeDiagnosticText(options.message, MAX_MESSAGE_CHARS),
			options.cause === undefined ? undefined : { cause: options.cause },
		);
		this.name = "MCPTransportError";
		this.transport = options.transport;
		this.stage = options.stage;
		this.failure = options.failure;
		this.retryable = options.retryable;
		this.code = options.code;
		this.data = options.data;
		this.traceId = options.traceId;
		this.rpc = options.rpc;
	}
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
	return (error.failure === "http_status" || error.failure === "json_rpc") && LOST_SESSION.test(error.message);
}

/** Prevent replay once a request may have reached the server, `redirected` when that server sent us elsewhere. */
export function nonRetryableMCPTransportError(error: MCPTransportError, redirected = false): MCPTransportError {
	if (!error.retryable && !redirected) return error;
	return new MCPTransportError({
		transport: error.transport,
		stage: redirected ? "redirect" : error.stage === "connect" ? "receive" : error.stage,
		failure: error.failure,
		message: error.message,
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

function sanitizeDiagnosticText(value: string, maxChars: number): string {
	return (
		value
			.replace(FETCH_VERBOSE_ADVICE, "")
			// A credential is token68 and never contains `"`; `Bearer name="…"` is a
			// WWW-Authenticate challenge whose params (resource_metadata, scope, error)
			// drive OAuth discovery, so leave it intact.
			.replace(/\b(Bearer|Basic)\s+(?![\w.~+/-]+\s*=\s*")[^\s,;]+/gi, "$1 [redacted]")
			.replace(/([?&](?:access[-_]?token|api[-_]?key|key|token|secret|password)=)[^&#\s]+/gi, "$1[redacted]")
			.replace(
				/((?:authorization|api[-_]?key|private[-_]?key|access[-_]?key|token|secret|passw(?:or)?d|pwd|credential)\s*[:=]\s*)[^\s,;}]+/gi,
				"$1[redacted]",
			)
			.slice(0, maxChars)
			.trim()
	);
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
