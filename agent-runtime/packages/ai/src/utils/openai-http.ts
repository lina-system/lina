/**
 * JSON-POST → SSE transport for OpenAI-wire streaming endpoints (chat
 * completions, responses, azure responses). Replaces the `openai` SDK client:
 *
 * - Retries: `fetchWithRetry` (Retry-After/quota-hint aware; 5xx/408/429 and
 *   transient network errors; `x-should-retry: false` is terminal). Default 6
 *   total attempts — parity with the SDK's former `maxRetries: 5`.
 * - SSE decode: `readSseJson` (spec-compliant framing, `[DONE]`-aware).
 *   `onSseEvent` observers now receive real wire frames instead of events
 *   re-synthesized from decoded SDK objects.
 * - Errors: {@link OpenAIHttpError} exposes `status`/`headers`/`code`
 *   structurally (ProviderHttpError contract — `extractHttpStatusFromError`,
 *   retry-after extraction, copilot transient classification) and carries the
 *   captured response body for the strict-tools fallback and the responses
 *   chain-state detectors, which regex over `error.message`.
 */
import {
	fetchWithRetry,
	isRecord,
	parseStreamingJson,
	readSseJsonOrText,
	type ServerSentEvent,
	type SseEventObserver,
} from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import { OpenAIHttpError } from "../error";

export { OpenAIHttpError };

import type { FetchImpl } from "../types";
import type { CapturedHttpErrorResponse } from "./http-inspector";
import { getShouldRetryFromHeaders, getZeroRateLimitHeader } from "./retry-after";

const EMPTY_RAW: readonly string[] = Object.freeze<string[]>([]);
const CR = 0x0d;
const LF = 0x0a;
const SPACE = 0x20;
const COLON = 0x3a;

function waitImmediate(): Promise<void> {
	const { promise, resolve } = Promise.withResolvers<void>();
	setImmediate(resolve);
	return promise;
}

/**
 * Total attempts (initial + retries). Parity with the removed SDK clients'
 * `maxRetries: 5`, i.e. 6 requests. Callers arming a first-event watchdog
 * stay bounded: the watchdog aborts the request `signal`, which
 * `fetchWithRetry` races on every attempt and every backoff sleep, so
 * transient 408/429/5xx retries can never extend the caller's deadline.
 */
const DEFAULT_MAX_ATTEMPTS = 6;

/** Bound the `Error.message` allocation for proxy HTML error pages and the like. */
const MAX_DETAIL_CHARS = 4096;

/**
 * LiteLLM (and compatible proxies) shed over-concurrency requests *before* the
 * upstream call with an immediate HTTP 429 marked `rate_limit_type:
 * max_parallel_requests` — as a response header and/or a structured body field.
 * This is an admission failure, not an upstream rate/quota limit: the request
 * never reached a model. Retrying it inside the transport (honoring the proxy's
 * `Retry-After`, up to {@link DEFAULT_MAX_ATTEMPTS} times) duplicates — worse,
 * at 60s per sleep instead of 5s — the concurrency backoff and model fallback
 * that `TurnRecovery` already owns, stalling one turn for up to ~300s
 * (issue #8854). {@link isConcurrencyAdmissionRejection} lets the transport
 * surface it on the first attempt so session recovery runs promptly. Genuine
 * RPM/quota 429s carry no such marker and keep honoring `Retry-After`.
 */
const CONCURRENCY_ADMISSION_LIMITER = "max_parallel_requests";

/** Body form of the marker: `"rate_limit_type": "max_parallel_requests"` (top level or under `error`). */
const CONCURRENCY_ADMISSION_BODY_PATTERN = /"rate_limit_type"\s*:\s*"max_parallel_requests"/;

/** `true` for a proxy concurrency-admission 429 that must bypass transport-level retry. */
function isConcurrencyAdmissionRejection(response: Response, bodyText: string): boolean {
	return (
		response.headers.get("rate_limit_type")?.trim() === CONCURRENCY_ADMISSION_LIMITER ||
		CONCURRENCY_ADMISSION_BODY_PATTERN.test(bodyText)
	);
}

export interface OpenAIStreamRequestInit {
	url: string;
	headers: Record<string, string>;
	/** JSON request body; serialized once per call (retries resend the same bytes). */
	body: unknown;
	signal: AbortSignal;
	fetch?: FetchImpl;
	/** Override the default transport attempt budget for this request. */
	maxAttempts?: number;
	/** Optional caller-specific gate composed with shared transport retry exclusions. */
	shouldRetryResponse?: (response: Response, bodyText: string) => boolean | Promise<boolean>;
	/**
	 * Raw wire-frame observer (`onSseEvent` debug pipeline). Leave it unset
	 * when no diagnostic listener exists: any observer turns on per-line raw
	 * capture for every frame.
	 */
	onSseEvent?: SseEventObserver;
	/** Called when the stream ends on the OpenAI `[DONE]` sentinel; independent of {@link onSseEvent}. */
	onDoneSentinel?: () => void;
}

export interface OpenAIStreamHandle<TEvent> {
	/** Decoded `data:` payloads; terminates on `[DONE]` or stream end. */
	events: AsyncGenerator<TEvent>;
	response: Response;
	/** `x-request-id` response header (the SDK's former `request_id`). */
	requestId: string | null;
}

export interface OpenAIStreamResponseHandle {
	body: ReadableStream<Uint8Array>;
	response: Response;
	/** `x-request-id` response header (the SDK's former `request_id`). */
	requestId: string | null;
}

export interface OpenAISseConsumeOptions<TEvent> {
	onChunk: (chunk: TEvent) => boolean | void;
	isProgressChunk?: (chunk: TEvent) => boolean;
	abortSignal?: AbortSignal;
	idleTimeoutMs?: number;
	firstEventTimeoutMs?: number;
	errorMessage: string;
	firstEventErrorMessage?: string;
	onIdle?: () => void;
	onFirstEventTimeout?: () => void;
	finishedAtMs?: () => number | undefined;
	graceMs?: number;
	onGraceEnd?: () => void;
	awaitDrainOnReturn?: boolean;
	onSseEvent?: SseEventObserver;
	onDoneSentinel?: () => void;
}

/**
 * POST a JSON body and return the raw streaming response handle without
 * allocating async-generator SSE wrappers.
 */
export async function openOpenAIStreamResponse(init: OpenAIStreamRequestInit): Promise<OpenAIStreamResponseHandle> {
	let response: Response;
	try {
		response = await fetchWithRetry(init.url, {
			method: "POST",
			headers: { "Content-Type": "application/json", Accept: "text/event-stream", ...init.headers },
			body: JSON.stringify(init.body),
			signal: init.signal,
			fetch: init.fetch,
			maxAttempts: init.maxAttempts ?? DEFAULT_MAX_ATTEMPTS,
			// A server/gateway `x-should-retry: false` verdict is terminal, as it was
			// under the removed SDK client. A proxy concurrency-admission 429
			// (`rate_limit_type: max_parallel_requests`) surfaces immediately instead of
			// being slept-and-retried here; session recovery owns its backoff/fallback
			// (issue #8854). So does a 429 with a zero `x-ratelimit-limit-*`
			// allowance: the plan cannot serve this model, so no replay succeeds (#19300).
			shouldRetryResponse: async (response, bodyText) =>
				getShouldRetryFromHeaders(response.headers) !== false &&
				!(response.status === 429 && getZeroRateLimitHeader(response.headers) !== undefined) &&
				!isConcurrencyAdmissionRejection(response, bodyText) &&
				(init.shouldRetryResponse === undefined || (await init.shouldRetryResponse(response, bodyText))),
			// Bun's native fetch enforces a hard ~300s pre-response timeout (issue #2422).
			// Cold large-context streams legitimately exceed it; the caller's
			// `firstEventTimeoutMs`/`AbortSignal` already govern stuck requests.
			timeout: false,
		});
	} catch (error) {
		// Transport rejection after the retry budget: name the host and the cause
		// instead of surfacing the runtime's bare `getaddrinfo …` text.
		throw AIError.networkFailureError(error, init.url);
	}
	if (!response.ok) {
		throw await captureOpenAIHttpError(response);
	}
	if (!response.body) {
		throw new AIError.ProviderResponseError(`OpenAI stream response has no body (status ${response.status})`, {
			kind: "envelope",
		});
	}
	return {
		body: response.body,
		response,
		requestId: response.headers.get("x-request-id"),
	};
}

/**
 * POST a JSON body and stream back decoded SSE events.
 *
 * Throws {@link OpenAIHttpError} on a non-2xx terminal response. Aborts on
 * `signal` propagate from `fetchWithRetry`/`readSseJson`; callers own the
 * watchdog timers and abort-reason bookkeeping.
 */
export async function postOpenAIStream<TEvent>(init: OpenAIStreamRequestInit): Promise<OpenAIStreamHandle<TEvent>> {
	const { body, response, requestId } = await openOpenAIStreamResponse(init);
	return {
		events: decodeStream<TEvent>(body, init.signal, init.onSseEvent, init.onDoneSentinel),
		response,
		requestId,
	};
}

function toAbortError(signal: AbortSignal): Error {
	const reason = signal.reason;
	if (reason instanceof Error) return reason;
	if (typeof reason === "string") return new AIError.AbortError(reason);
	return new AIError.AbortError();
}

function isRecoverableTrailingJson(data: string): boolean {
	const first = data.trimStart()[0];
	if (first !== "{" && first !== "[") return false;
	const recovered = parseStreamingJson<unknown>(data);
	return typeof recovered === "object" && recovered !== null;
}

/**
 * Consume an OpenAI-compatible SSE byte stream directly from `body.getReader()`
 * with ZERO async generators and ZERO per-event `Promise.race` calls.
 *
 * Races only `reader.read()` against one self-rearming abort / first-event /
 * idle / post-finish-grace timer, decodes complete lines once per TCP chunk,
 * and dispatches complete `data:` frames synchronously.
 */
export async function consumeOpenAISseStream<TEvent>(
	body: ReadableStream<Uint8Array>,
	options: OpenAISseConsumeOptions<TEvent>,
): Promise<void> {
	const reader = body.getReader();
	const decoder = new TextDecoder("utf-8");
	const abortSignal = options.abortSignal;
	const idleTimeoutMs = options.idleTimeoutMs;
	const firstEventTimeoutMs = options.firstEventTimeoutMs ?? idleTimeoutMs;
	const hasFirstTimeout = firstEventTimeoutMs !== undefined && firstEventTimeoutMs > 0;
	const hasIdleTimeout = idleTimeoutMs !== undefined && idleTimeoutMs > 0;
	const graceMs = options.graceMs ?? 0;
	const onSseEvent = options.onSseEvent;
	const onDoneSentinel = options.onDoneSentinel;
	const finishedAtMs = options.finishedAtMs;

	let awaitingFirstEvent = true;
	const startNow = Date.now();
	const firstEventDeadline = hasFirstTimeout ? startNow + firstEventTimeoutMs! : undefined;
	let lastProgressAt = startNow;
	let chunkSawProgress = false;

	let aborted = abortSignal?.aborted === true;
	let waitWake: ((outcome: "abort" | "timeout" | "grace") => void) | undefined;
	const onAbort = abortSignal
		? () => {
				aborted = true;
				waitWake?.("abort");
			}
		: undefined;
	if (aborted) {
		void reader.cancel().catch(() => {});
		throw toAbortError(abortSignal!);
	}
	if (onAbort && abortSignal) abortSignal.addEventListener("abort", onAbort, { once: true });

	const currentDeadline = (): { at: number; kind: "timeout" | "grace" } | undefined => {
		const finishedAt = finishedAtMs?.();
		const graceAt = finishedAt !== undefined ? finishedAt + graceMs : undefined;
		const watchdogAt = awaitingFirstEvent
			? firstEventDeadline
			: hasIdleTimeout
				? lastProgressAt + idleTimeoutMs!
				: undefined;
		if (graceAt !== undefined && (watchdogAt === undefined || graceAt <= watchdogAt)) {
			return { at: graceAt, kind: "grace" };
		}
		if (watchdogAt !== undefined) return { at: watchdogAt, kind: "timeout" };
		return undefined;
	};

	let timer: NodeJS.Timeout | undefined;
	let timerAt = Infinity;
	let timerKind: "timeout" | "grace" = "timeout";
	const clearWatchdog = () => {
		if (timer !== undefined) {
			clearTimeout(timer);
			timer = undefined;
			timerAt = Infinity;
		}
	};
	const armWatchdog = (at: number, kind: "timeout" | "grace") => {
		if (timer !== undefined && timerKind === kind && timerAt <= at) return;
		clearWatchdog();
		timerAt = at;
		timerKind = kind;
		timer = setTimeout(
			() => {
				timer = undefined;
				timerAt = Infinity;
				const active = currentDeadline();
				if (active === undefined) return;
				if (Date.now() < active.at) {
					armWatchdog(active.at, active.kind);
					return;
				}
				waitWake?.(active.kind);
			},
			Math.max(0, at - Date.now()),
		);
	};

	type ReadOutcome =
		| { kind: "chunk"; value: Uint8Array | undefined; done: boolean }
		| { kind: "error"; error: unknown }
		| { kind: "abort" }
		| { kind: "timeout" }
		| { kind: "grace" };

	const awaitReaderWithWake = (): Promise<ReadOutcome> => {
		const readPromise = reader.read();
		const { promise, resolve } = Promise.withResolvers<ReadOutcome>();
		let settled = false;
		waitWake = outcome => {
			if (settled) return;
			settled = true;
			waitWake = undefined;
			readPromise.catch(() => {});
			resolve({ kind: outcome });
		};
		readPromise.then(
			res => {
				if (settled) return;
				settled = true;
				waitWake = undefined;
				resolve({ kind: "chunk", value: res.value, done: res.done });
			},
			error => {
				if (settled) return;
				settled = true;
				waitWake = undefined;
				resolve({ kind: "error", error });
			},
		);
		return promise;
	};

	const readNext = async (): Promise<ReadOutcome> => {
		if (aborted) return { kind: "abort" };
		const deadline = currentDeadline();
		if (deadline !== undefined) {
			if (Date.now() >= deadline.at) return { kind: deadline.kind };
			armWatchdog(deadline.at, deadline.kind);
		} else {
			clearWatchdog();
		}
		if (deadline === undefined && !abortSignal) {
			try {
				const res = await reader.read();
				return { kind: "chunk", value: res.value, done: res.done };
			} catch (error) {
				return { kind: "error", error };
			}
		}
		return await awaitReaderWithWake();
	};

	// SSE event parser state stored as locals when no observer is attached.
	let sseEvent: string | null = null;
	let sseData: string | null = null;
	let sseRaw: string[] | null = onSseEvent ? [] : null;
	let sseId: string | undefined;
	let sseRetry: number | undefined;
	let stopped = false;
	let stopForEarlyBreak = false;
	let draining = false;
	let drainSawDone = false;
	let sawEof = false;
	let drainRemainder: string | null = null;
	let drainRemainderTrailing = false;
	let drainQueuedFrames: string[] | null = null;
	let drainQueuedObserverEvents: ServerSentEvent[] | null = null;
	let drainQueuedTrailing = false;

	let queuedFrames: string[] | null = null;
	let queuedObserverEvents: ServerSentEvent[] | null = null;
	let queueObserverEvent: ServerSentEvent | undefined;
	let deferFrames = false;

	const dispatchData = (data: string, isTrailing: boolean): void => {
		if (abortSignal?.aborted) {
			stopped = true;
			return;
		}
		if (data.length === 0) return;
		if (data.length === 6 && data === "[DONE]") {
			onDoneSentinel?.();
			if (draining) drainSawDone = true;
			stopped = true;
			return;
		}
		let parsed: unknown;
		try {
			parsed = JSON.parse(data);
		} catch (err) {
			if (err instanceof SyntaxError && isTrailing && isRecoverableTrailingJson(data)) {
				stopped = true;
				return;
			}
			if (err instanceof SyntaxError) {
				const inBand = AIError.createInBandProviderErrorFromText(data);
				if (inBand) throw inBand;
			}
			throw err;
		}
		if (typeof parsed === "string") {
			const inBand = AIError.createInBandProviderErrorFromText(parsed);
			if (inBand) throw inBand;
			JSON.parse(parsed);
			return;
		}
		const event = parsed as TEvent;
		if (!options.isProgressChunk || options.isProgressChunk(event)) {
			chunkSawProgress = true;
		}
		if (draining) return;
		if (options.onChunk(event) === false) {
			stopped = true;
			stopForEarlyBreak = true;
		}
	};

	const emitFrame = (data: string, isTrailing: boolean): void => {
		if (deferFrames) {
			(queuedFrames ??= []).push(data);
			if (queueObserverEvent !== undefined) {
				(queuedObserverEvents ??= []).push(queueObserverEvent);
				queueObserverEvent = undefined;
			}
			return;
		}
		if (queueObserverEvent !== undefined) {
			const ev = queueObserverEvent;
			queueObserverEvent = undefined;
			notifyObserver(ev);
		}
		dispatchData(data, isTrailing);
	};

	const notifyObserver = (event: ServerSentEvent): void => {
		if (!onSseEvent) return;
		try {
			onSseEvent(event);
		} catch {
			// Diagnostic observers must never perturb provider stream consumption.
		}
	};

	const flushEvent = (isTrailing: boolean): void => {
		if (onSseEvent) {
			if (sseEvent === null && sseData === null && sseId === undefined && sseRetry === undefined) {
				if (sseRaw !== null) sseRaw = [];
				return;
			}
			const data = sseData ?? "";
			const event: ServerSentEvent = { event: sseEvent, data, raw: sseRaw ?? EMPTY_RAW };
			if (sseId !== undefined) event.id = sseId;
			if (sseRetry !== undefined) event.retry = sseRetry;
			sseEvent = null;
			sseData = null;
			sseRaw = [];
			sseId = undefined;
			sseRetry = undefined;
			queueObserverEvent = event;
			emitFrame(data, isTrailing);
			return;
		}
		if (sseData === null) return;
		const data = sseData;
		sseData = null;
		emitFrame(data, isTrailing);
	};

	const processLine = (text: string, lineStart: number, lineEnd: number, isTrailing: boolean): void => {
		if (lineStart === lineEnd) {
			flushEvent(isTrailing);
			return;
		}
		const first = text.charCodeAt(lineStart);
		if (first === COLON) {
			if (sseRaw !== null) sseRaw.push(text.slice(lineStart, lineEnd));
			return;
		}
		if (sseRaw !== null) sseRaw.push(text.slice(lineStart, lineEnd));

		// Fast path for `data:` lines (99.9% of OpenAI SSE lines).
		if (
			first === 0x64 /* d */ &&
			lineEnd - lineStart >= 5 &&
			text.charCodeAt(lineStart + 1) === 0x61 /* a */ &&
			text.charCodeAt(lineStart + 2) === 0x74 /* t */ &&
			text.charCodeAt(lineStart + 3) === 0x61 /* a */ &&
			text.charCodeAt(lineStart + 4) === COLON
		) {
			let valStart = lineStart + 5;
			if (valStart < lineEnd && text.charCodeAt(valStart) === SPACE) valStart++;
			const value = text.slice(valStart, lineEnd);
			if (sseData === null) {
				sseData = value;
			} else {
				sseData += "\n";
				sseData += value;
			}
			return;
		}
		// Bare `data` line (no colon) appends an empty data value per SSE spec.
		if (
			first === 0x64 /* d */ &&
			lineEnd - lineStart === 4 &&
			text.charCodeAt(lineStart + 1) === 0x61 /* a */ &&
			text.charCodeAt(lineStart + 2) === 0x74 /* t */ &&
			text.charCodeAt(lineStart + 3) === 0x61 /* a */
		) {
			if (sseData === null) {
				sseData = "";
			} else {
				sseData += "\n";
			}
			return;
		}
		if (sseRaw === null) return;

		const colon = text.indexOf(":", lineStart);
		const effectiveColon = colon !== -1 && colon < lineEnd ? colon : -1;
		const fieldName = effectiveColon === -1 ? text.slice(lineStart, lineEnd) : text.slice(lineStart, effectiveColon);
		let value = effectiveColon === -1 ? "" : text.slice(effectiveColon + 1, lineEnd);
		if (value.charCodeAt(0) === SPACE) value = value.slice(1);
		if (fieldName === "event") {
			sseEvent = value;
		} else if (fieldName === "id") {
			if (!value.includes("\0")) sseId = value;
		} else if (fieldName === "retry" && value.length > 0) {
			let valid = true;
			for (let idx = 0; idx < value.length; idx++) {
				const code = value.charCodeAt(idx);
				if (code < 0x30 || code > 0x39) {
					valid = false;
					break;
				}
			}
			if (valid) {
				const retry = Number(value);
				if (Number.isSafeInteger(retry)) sseRetry = retry;
			}
		}
	};

	let lineCarry = "";
	let pendingCr = false;

	const processText = (text: string, isTrailing: boolean): void => {
		const len = text.length;
		let start = 0;
		if (pendingCr) {
			pendingCr = false;
			if (len > 0 && text.charCodeAt(0) === LF) start = 1;
		}
		const hasCr = text.indexOf("\r", start) !== -1;
		if (!hasCr) {
			const directData = !onSseEvent;
			while (start < len && !stopped) {
				if (
					directData &&
					sseData === null &&
					text.charCodeAt(start) === 0x64 /* d */ &&
					len - start >= 5 &&
					text.charCodeAt(start + 1) === 0x61 &&
					text.charCodeAt(start + 2) === 0x74 &&
					text.charCodeAt(start + 3) === 0x61 &&
					text.charCodeAt(start + 4) === COLON
				) {
					const nl = text.indexOf("\n", start + 5);
					if (nl === -1) {
						if (!isTrailing) {
							lineCarry = start === 0 ? text : text.slice(start);
							return;
						}
						processLine(text, start, len, true);
						lineCarry = "";
						return;
					}
					if (nl + 1 < len && text.charCodeAt(nl + 1) === LF) {
						let valStart = start + 5;
						if (valStart < nl && text.charCodeAt(valStart) === SPACE) valStart++;
						emitFrame(text.slice(valStart, nl), isTrailing);
						start = nl + 2;
						continue;
					}
				}
				const nl = text.indexOf("\n", start);
				if (nl === -1) {
					if (!isTrailing) {
						lineCarry = start === 0 ? text : text.slice(start);
						return;
					}
					processLine(text, start, len, true);
					lineCarry = "";
					return;
				}
				processLine(text, start, nl, isTrailing);
				start = nl + 1;
			}
			if (stopForEarlyBreak && !draining && start < len) {
				drainRemainder = text.slice(start);
				drainRemainderTrailing = isTrailing;
			}
			lineCarry = "";
			return;
		}

		while (start < len && !stopped) {
			let lineEnd = start;
			while (lineEnd < len) {
				const code = text.charCodeAt(lineEnd);
				if (code === LF || code === CR) break;
				lineEnd++;
			}
			if (lineEnd === len && !isTrailing) {
				lineCarry = start === 0 ? text : text.slice(start);
				return;
			}
			processLine(text, start, lineEnd, isTrailing);
			if (lineEnd < len && text.charCodeAt(lineEnd) === CR) {
				if (lineEnd + 1 < len) {
					if (text.charCodeAt(lineEnd + 1) === LF) lineEnd++;
				} else if (!isTrailing) {
					pendingCr = true;
					lineCarry = "";
					return;
				}
			}
			start = lineEnd + 1;
		}
		if (stopForEarlyBreak && !draining && start < len) {
			drainRemainder = text.slice(start);
			drainRemainderTrailing = isTrailing;
		}
		lineCarry = "";
	};

	const processPiece = (piece: string): void => {
		// Searching the unfinished line again for every small piece copies it each time.
		if (lineCarry.length > 0 && !piece.includes("\n") && !piece.includes("\r")) lineCarry += piece;
		else processText(lineCarry + piece, false);
	};

	const drainAfterEarlyStop = async (): Promise<boolean> => {
		if (!finishedAtMs || finishedAtMs() === undefined) return false;
		draining = true;
		stopped = false;
		drainSawDone = false;
		deferFrames = false;
		const fireTimeout = (): void => {
			if (awaitingFirstEvent) options.onFirstEventTimeout?.();
			else options.onIdle?.();
		};
		const checkDeadline = (): { at: number; kind: "timeout" | "grace" } | undefined => {
			const deadline = currentDeadline();
			if (deadline !== undefined && Date.now() >= deadline.at) {
				if (deadline.kind === "grace") options.onGraceEnd?.();
				else fireTimeout();
				return undefined;
			}
			return deadline;
		};
		if (drainQueuedFrames) {
			const frames = drainQueuedFrames;
			const obs = drainQueuedObserverEvents;
			drainQueuedFrames = null;
			drainQueuedObserverEvents = null;
			for (let fi = 0; fi < frames.length; fi++) {
				if (aborted || abortSignal?.aborted) return false;
				if (!checkDeadline()) return false;
				const ev = obs?.[fi];
				if (ev !== undefined) notifyObserver(ev);
				chunkSawProgress = false;
				dispatchData(frames[fi]!, drainQueuedTrailing);
				if (chunkSawProgress) {
					awaitingFirstEvent = false;
					lastProgressAt = Date.now();
				}
				if (drainSawDone || stopped) return sawEof;
			}
		} else if (drainRemainder !== null) {
			const remainder = drainRemainder;
			drainRemainder = null;
			if (aborted || abortSignal?.aborted) return false;
			if (!checkDeadline()) return false;
			chunkSawProgress = false;
			processText(remainder, drainRemainderTrailing);
			if (chunkSawProgress) {
				awaitingFirstEvent = false;
				lastProgressAt = Date.now();
			}
			if (drainSawDone || stopped) return sawEof;
		}
		if (sawEof) {
			if (!stopped) flushEvent(true);
			return true;
		}
		while (!aborted && !stopped) {
			const deadline = checkDeadline();
			if (deadline === undefined) return false;
			armWatchdog(deadline.at, deadline.kind);
			const res = await awaitReaderWithWake();
			if (res.kind === "grace") {
				options.onGraceEnd?.();
				return false;
			}
			if (res.kind === "timeout") {
				fireTimeout();
				return false;
			}
			if (res.kind !== "chunk") return false;
			if (res.done) {
				const flushed = decoder.decode();
				if (flushed.length > 0 || lineCarry.length > 0) {
					processText(lineCarry.length > 0 ? lineCarry + flushed : flushed, true);
				}
				if (!stopped) flushEvent(true);
				return true;
			}
			const chunk = res.value;
			if (!chunk || chunk.byteLength === 0) continue;
			const decoded = decoder.decode(chunk, { stream: true });
			if (decoded.length === 0) continue;
			chunkSawProgress = false;
			processPiece(decoded);
			if (chunkSawProgress) {
				awaitingFirstEvent = false;
				lastProgressAt = Date.now();
			}
			if (drainSawDone) return false;
		}
		return false;
	};

	const flushQueuedFrames = async (isTrailing: boolean): Promise<void> => {
		const frames = queuedFrames;
		if (!frames) return;
		const obs = queuedObserverEvents;
		queuedFrames = null;
		queuedObserverEvents = null;
		for (let fi = 0; fi < frames.length; fi++) {
			if (abortSignal?.aborted) throw toAbortError(abortSignal);
			const frame = frames[fi]!;
			if (abortSignal && frame === "[DONE]") {
				await waitImmediate();
				if (abortSignal.aborted) throw toAbortError(abortSignal);
			}
			const ev = obs?.[fi];
			if (ev !== undefined) notifyObserver(ev);
			dispatchData(frame, isTrailing);
			if (stopped) {
				if (stopForEarlyBreak && fi + 1 < frames.length) {
					drainQueuedFrames = frames.slice(fi + 1);
					drainQueuedObserverEvents = obs && fi + 1 < obs.length ? obs.slice(fi + 1) : null;
					drainQueuedTrailing = isTrailing;
				}
				break;
			}
			if (abortSignal && fi + 1 < frames.length) {
				// Yield past queued stream events so a consumer calling abort() in `for await`
				// cancels before later frames in the same TCP chunk (e.g. finish_reason) run.
				await Promise.resolve();
				await Promise.resolve();
				if (abortSignal.aborted) throw toAbortError(abortSignal);
			}
		}
	};

	let cancelReader = true;
	let transferCleanupToDrain = false;
	try {
		while (!stopped) {
			const outcome = await readNext();
			if (outcome.kind === "abort") {
				throw toAbortError(abortSignal!);
			}
			if (outcome.kind === "timeout") {
				if (awaitingFirstEvent) {
					options.onFirstEventTimeout?.();
					throw new AIError.StreamTimeoutError(options.firstEventErrorMessage ?? options.errorMessage);
				}
				options.onIdle?.();
				throw new AIError.StreamTimeoutError(options.errorMessage);
			}
			if (outcome.kind === "grace") {
				options.onGraceEnd?.();
				break;
			}
			if (outcome.kind === "error") {
				if (abortSignal?.aborted) break;
				throw outcome.error;
			}
			if (outcome.done) {
				deferFrames = abortSignal !== undefined;
				const flushed = decoder.decode();
				if (flushed.length > 0 || lineCarry.length > 0) {
					processText(lineCarry.length > 0 ? lineCarry + flushed : flushed, true);
				}
				if (!stopped) flushEvent(true);
				deferFrames = false;
				if (queuedFrames) await flushQueuedFrames(true);
				if (abortSignal && !abortSignal.aborted) {
					// Drain queued stream events once at EOF so a consumer aborting on the last frame wins over final `done`.
					await waitImmediate();
					if (abortSignal.aborted) throw toAbortError(abortSignal);
				}
				sawEof = true;
				cancelReader = false;
				break;
			}
			const chunk = outcome.value;
			if (!chunk || chunk.byteLength === 0) continue;

			const decoded = decoder.decode(chunk, { stream: true });
			if (decoded.length === 0) continue;
			chunkSawProgress = false;
			deferFrames = abortSignal !== undefined;
			processPiece(decoded);
			deferFrames = false;
			if (queuedFrames) await flushQueuedFrames(false);
			if (chunkSawProgress) {
				awaitingFirstEvent = false;
				lastProgressAt = Date.now();
			}
		}
		if (stopForEarlyBreak && finishedAtMs?.() !== undefined) {
			if (options.awaitDrainOnReturn) {
				try {
					if (await drainAfterEarlyStop()) cancelReader = false;
				} catch {
					// Transport errors after early logical completion cannot change the response.
				}
			} else {
				// Let compliant hosts relay `[DONE]` before closing without holding up
				// completion or prematurely cancelling the response body.
				cancelReader = false;
				transferCleanupToDrain = true;
				void drainAfterEarlyStop()
					.then(sawEof => {
						clearWatchdog();
						waitWake = undefined;
						if (onAbort && abortSignal) abortSignal.removeEventListener("abort", onAbort);
						if (sawEof) reader.releaseLock();
						else void reader.cancel().catch(() => {});
					})
					.catch(() => {
						clearWatchdog();
						waitWake = undefined;
						if (onAbort && abortSignal) abortSignal.removeEventListener("abort", onAbort);
						void reader.cancel().catch(() => {});
					});
			}
		}
	} finally {
		if (!transferCleanupToDrain) {
			clearWatchdog();
			waitWake = undefined;
			if (onAbort && abortSignal) abortSignal.removeEventListener("abort", onAbort);
			if (cancelReader) void reader.cancel().catch(() => {});
			else reader.releaseLock();
		}
	}
}

/**
 * Consume `readSseJsonOrText` and turn a non-JSON `data:` frame into a
 * classified in-band error. A reverse proxy that already committed to an HTTP
 * 200 stream (so the status line can no longer carry the failure) answers with
 * plain text — `data: 429 Too Many Requests`, an nginx throttle page — and
 * that has to advance the fallback chain like a real 429 (body-error.ts).
 * Frames that are not recognisable throttles rethrow the original parse error,
 * preserving the pre-existing loud failure for genuinely malformed payloads.
 * `readSseJsonOrText` also yields a frame that was a JSON-encoded *string* on the
 * wire (a double-encoded proxy error page); it is not a usable event either, so
 * it is classified the same way and then dropped — every consumer here already
 * ignored a string chunk, the completions loop by its `typeof !== "object"` test.
 */
async function* decodeStream<TEvent>(
	body: ReadableStream<Uint8Array>,
	signal: AbortSignal | undefined,
	onSseEvent: SseEventObserver | undefined,
	onDoneSentinel: (() => void) | undefined,
): AsyncGenerator<TEvent> {
	for await (const frame of readSseJsonOrText<TEvent>(body, signal, onSseEvent, onDoneSentinel)) {
		if (typeof frame === "string") {
			const inBand = AIError.createInBandProviderErrorFromText(frame);
			if (inBand) throw inBand;
			// Not a recognisable throttle: reproduce the exact strict-parse failure the
			// previous reader raised, so genuinely malformed payloads stay equally
			// loud. A frame that parses again was a JSON string, not a malformed one.
			JSON.parse(frame);
			continue;
		}
		yield frame;
	}
}

/** Decode a non-2xx response into an {@link OpenAIHttpError} without consuming it twice. */
export async function captureOpenAIHttpError(response: Response): Promise<AIError.OpenAIHttpError> {
	let bodyText: string | undefined;
	let bodyJson: unknown;
	try {
		bodyText = await response.text();
		if (bodyText.trim().length > 0) {
			try {
				bodyJson = JSON.parse(bodyText);
			} catch {}
		} else {
			bodyText = undefined;
		}
	} catch {}
	const captured: CapturedHttpErrorResponse = {
		status: response.status,
		headers: response.headers,
		bodyText,
		bodyJson,
	};
	const { detail, code } = OpenAIHttpError.parseEnvelope(bodyJson, bodyText);
	// "status code (no body)" matches the SDK's former APIError phrasing;
	// `finalizeErrorMessage` keys a repair path on that exact wording.
	let message = detail
		? `${response.status} ${detail.length > MAX_DETAIL_CHARS ? detail.slice(0, MAX_DETAIL_CHARS) : detail}`
		: `${response.status} status code (no body)`;
	// Headers do not reach persisted turns; carry a zero allowance in the text so
	// retry/rotation classifiers and the user both see it (#19300).
	const zeroLimitHeader = response.status === 429 ? getZeroRateLimitHeader(response.headers) : undefined;
	if (zeroLimitHeader) message += ` ${AIError.formatZeroAllowanceNotice(zeroLimitHeader)}`;
	return new AIError.OpenAIHttpError(message, captured, code);
}
