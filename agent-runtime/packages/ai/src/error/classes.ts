import { formatBytes, formatDuration, isRecord } from "@lina-agent-runtime/utils";
import type { CapturedHttpErrorResponse } from "../utils/http-inspector";
import { AbortError } from "./abort";
import { networkFailureMessage } from "./network-cause";

/** Prefix on errors raised when an Anthropic SSE stream envelope is malformed. */
export const STREAM_ENVELOPE_ERROR_PREFIX = "Anthropic stream envelope error:";

/** Structured HTTP errors thrown by provider clients. */
export interface ProviderHttpErrorOptions {
	headers?: Headers;
	code?: string;
	cause?: unknown;
}

/** Non-2xx HTTP response from a provider. */
export class ProviderHttpError extends Error {
	readonly status: number;
	readonly headers: Headers | undefined;
	readonly code: string | undefined;

	constructor(message: string, status: number, options?: ProviderHttpErrorOptions) {
		super(message, options?.cause === undefined ? undefined : { cause: options.cause });
		this.name = "ProviderHttpError";
		this.status = status;
		this.headers = options?.headers;
		this.code = options?.code;
	}
}

/** Non-2xx response from an OpenAI-wire endpoint, with the decoded body attached. */
export class OpenAIHttpError extends ProviderHttpError {
	readonly captured: CapturedHttpErrorResponse;

	constructor(message: string, captured: CapturedHttpErrorResponse, code?: string, cause?: unknown) {
		super(message, captured.status, { headers: captured.headers, code, cause });
		this.name = "OpenAIHttpError";
		this.captured = captured;
	}

	/** Extract detail and code from nested or flat OpenAI-style error envelopes, falling back to raw text. */
	static parseEnvelope(
		bodyJson: unknown,
		bodyText: string | undefined,
	): { detail: string | undefined; code: string | undefined } {
		if (isRecord(bodyJson)) {
			const error = bodyJson.error;
			if (isRecord(error)) {
				const { message, code, type } = error;
				return {
					detail: typeof message === "string" && message.length > 0 ? message : bodyText,
					code: typeof code === "string" ? code : typeof type === "string" ? type : undefined,
				};
			}
			if (typeof error === "string" && error.length > 0) return { detail: error, code: undefined };
			if (typeof bodyJson.message === "string" && bodyJson.message.length > 0) {
				return { detail: bodyJson.message, code: undefined };
			}
		}
		return { detail: bodyText, code: undefined };
	}
}

const DEFAULT_ANTHROPIC_ERROR_BODY_READ_TIMEOUT_MS = 5_000;
const MAX_ANTHROPIC_ERROR_BODY_BYTES = 64 * 1024;
const ANTHROPIC_ERROR_BODY_TRUNCATION_MARKER = "\n[Response body truncated after 64 KiB]";
let anthropicErrorBodyReadTimeoutMs = DEFAULT_ANTHROPIC_ERROR_BODY_READ_TIMEOUT_MS;

/** Test-only control for the bounded Anthropic error-body drain. */
export const __anthropicApiErrorForTesting = {
	setBodyReadTimeoutMs(timeoutMs: number | undefined): void {
		if (timeoutMs !== undefined && (!Number.isFinite(timeoutMs) || timeoutMs < 0)) {
			throw new RangeError("Anthropic error-body timeout must be a non-negative finite number.");
		}
		anthropicErrorBodyReadTimeoutMs = timeoutMs ?? DEFAULT_ANTHROPIC_ERROR_BODY_READ_TIMEOUT_MS;
	},
};

function parseAnthropicErrorCode(detail: string): string | undefined {
	try {
		const parsed: unknown = JSON.parse(detail);
		const err = isRecord(parsed) ? parsed.error : undefined;
		if (!isRecord(err)) return undefined;
		if (isRecord(err.details) && typeof err.details.error_code === "string") return err.details.error_code;
		return typeof err.type === "string" ? err.type : undefined;
	} catch {
		return undefined;
	}
}

/** Non-2xx response from the Anthropic API. */
export class AnthropicApiError extends ProviderHttpError {
	declare readonly headers: Headers;
	readonly requestId: string | null;

	constructor(status: number, message: string, headers: Headers, options?: { code?: string; cause?: unknown }) {
		super(message, status, { headers, code: options?.code, cause: options?.cause });
		this.name = "AnthropicApiError";
		this.requestId = headers.get("request-id");
	}

	static async fromResponse(response: Response, signal?: AbortSignal): Promise<AnthropicApiError> {
		// Avoid getReader() throwing when another consumer already owns the body.
		const reader = response.body?.locked ? undefined : response.body?.getReader();
		if (!reader) {
			if (signal?.aborted) throw new AbortError("Request was aborted.");
			return new AnthropicApiError(response.status, `${response.status} status code (no body)`, response.headers);
		}

		let aborted = false;
		let timedOut = false;
		let readerCancelled = false;
		const cancelReader = () => {
			if (readerCancelled) return;
			readerCancelled = true;
			void reader.cancel().catch(() => {});
		};
		const onAbort = () => {
			if (aborted) return;
			aborted = true;
			cancelReader();
		};
		if (signal?.aborted) onAbort();
		else signal?.addEventListener("abort", onAbort, { once: true });

		const deadline = performance.now() + anthropicErrorBodyReadTimeoutMs;
		const timeout = setTimeout(() => {
			timedOut = true;
			cancelReader();
		}, anthropicErrorBodyReadTimeoutMs);

		let capturedBytes = 0;
		let truncated = false;
		const bodyChunks: string[] = [];
		try {
			const decoder = new TextDecoder();
			let cleanEof = false;
			while (!aborted && !timedOut) {
				if (performance.now() >= deadline) {
					timedOut = true;
					cancelReader();
					break;
				}
				let result: { readonly done: boolean; readonly value?: Uint8Array };
				try {
					result = await reader.read();
				} catch {
					break;
				}
				if (aborted || timedOut) break;
				if (result.done) {
					cleanEof = true;
					break;
				}
				const chunk = result.value;
				if (!chunk) break;
				const bytesToCapture = Math.min(MAX_ANTHROPIC_ERROR_BODY_BYTES - capturedBytes, chunk.byteLength);
				if (bytesToCapture > 0) {
					bodyChunks.push(decoder.decode(chunk.subarray(0, bytesToCapture), { stream: true }));
					capturedBytes += bytesToCapture;
				}
				if (bytesToCapture < chunk.byteLength) {
					truncated = true;
					cancelReader();
					break;
				}
			}
			if (aborted || signal?.aborted) throw new AbortError("Request was aborted.");
			if (cleanEof) bodyChunks.push(decoder.decode());
			if (truncated) bodyChunks.push(ANTHROPIC_ERROR_BODY_TRUNCATION_MARKER);
		} finally {
			clearTimeout(timeout);
			signal?.removeEventListener("abort", onAbort);
			reader.releaseLock();
		}

		const detail = bodyChunks.join("").trim() || "status code (no body)";
		return new AnthropicApiError(response.status, `${response.status} ${detail}`, response.headers, {
			code: parseAnthropicErrorCode(detail),
		});
	}
}

/** How far a request got before its connection was lost. */
export interface RequestUploadProgress {
	bodyBytes: number;
	bodySent: boolean;
	elapsedMs: number;
}

/** An established connection lost before any response headers arrived, naming how far the body got. */
export class ConnectionLostBeforeResponseError extends Error {
	constructor(cause: unknown, { bodyBytes, bodySent, elapsedMs }: RequestUploadProgress) {
		const after = `connection lost after ${formatDuration(elapsedMs)}`;
		const code = isRecord(cause) && typeof cause.code === "string" ? ` (${cause.code})` : "";
		const progress =
			bodyBytes === 0
				? `${after}, before any response${code}`
				: bodySent
					? `${after}, after the ${formatBytes(bodyBytes)} request body was written to the socket, before any response${code}`
					: `${after} while uploading the ${formatBytes(bodyBytes)} request body; no response received${code}`;
		super(progress, { cause });
		this.name = "ConnectionLostBeforeResponseError";
	}
}

/** Network-level failure (DNS, TLS, socket reset) after retries were exhausted. */
export class AnthropicConnectionError extends Error {
	constructor(cause: unknown, requestUrl?: string) {
		super(
			cause instanceof ConnectionLostBeforeResponseError
				? `Connection error: ${cause.message}.`
				: (networkFailureMessage(cause, requestUrl) ?? "Connection error."),
			{ cause },
		);
		this.name = "AnthropicConnectionError";
	}
}

/** No response headers arrived within the configured request timeout. */
export class AnthropicConnectionTimeoutError extends Error {
	constructor() {
		super("Request timed out.");
		this.name = "AnthropicConnectionTimeoutError";
	}
}

/** Malformed or truncated Anthropic SSE stream envelope, prefixed with {@link STREAM_ENVELOPE_ERROR_PREFIX}. */
export class AnthropicStreamEnvelopeError extends Error {
	constructor(detail: string) {
		super(`${STREAM_ENVELOPE_ERROR_PREFIX} ${detail}`);
		this.name = "AnthropicStreamEnvelopeError";
	}
}

/** Non-2xx response (or in-stream exception event) from the Bedrock runtime API. */
export class BedrockApiError extends ProviderHttpError {
	override readonly name = "BedrockApiError";
}

/** Non-2xx response (or in-stream error chunk) from the Google Generative Language / Vertex API. */
export class GoogleApiError extends ProviderHttpError {
	override readonly name = "GoogleApiError";
}

/** Non-2xx response from the Ollama `/api/chat` endpoint. */
export class OllamaApiError extends ProviderHttpError {
	override readonly name = "OllamaApiError";
}

/** Auth gateway HTTP failure. */
export class AuthGatewayError extends ProviderHttpError {
	constructor(message: string, status: number, headers?: Headers, code?: string) {
		super(message, status, { headers, code });
		this.name = "AuthGatewayError";
	}
}

export class CodexWebSocketTransportError extends Error {
	constructor(detail: string) {
		super(`Codex websocket transport failure: ${detail}`);
		this.name = "CodexWebSocketTransportError";
	}
}

export class CodexWhitespaceToolCallLoopError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "CodexWhitespaceToolCallLoopError";
	}
}

export class CodexProviderStreamError extends Error {
	readonly retryable: boolean;

	constructor(message: string, options?: { retryable?: boolean; cause?: unknown }) {
		super(message, { cause: options?.cause });
		this.name = "CodexProviderStreamError";
		this.retryable = options?.retryable !== false;
	}
}

/** Auth-broker request failure carrying optional HTTP status/body. */
export class AuthBrokerError extends Error {
	readonly status: number | undefined;
	readonly body: string | undefined;
	constructor(message: string, opts: { status?: number; body?: string; cause?: unknown } = {}) {
		super(message, { cause: opts.cause });
		this.name = "AuthBrokerError";
		this.status = opts.status;
		this.body = opts.body;
	}
}

/** Broker responded 404 to `GET /v1/snapshot/stream`; callers fall back to long-polling permanently. */
export class AuthBrokerStreamUnsupportedError extends AuthBrokerError {
	constructor(message = "Auth broker does not support /v1/snapshot/stream") {
		super(message, { status: 404 });
		this.name = "AuthBrokerStreamUnsupportedError";
	}
}
