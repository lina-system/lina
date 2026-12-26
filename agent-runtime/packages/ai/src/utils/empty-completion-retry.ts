/**
 * Replay-safe retries for provider streams.
 *
 * A provider attempt can be discarded only until meaningful assistant output is
 * emitted. Pre-output markers are buffered so transient transport failures and
 * benign empty completions can re-issue a fresh request without duplicating
 * content; the first text, thinking, image, or tool-call-delta event commits
 * the attempt and restores live streaming. `toolcall_start` and `toolcall_end`
 * markers alone do not commit — if the stream dies before any argument content
 * arrives, the buffered markers are discarded and the attempt retried.
 *
 * Empty-completion retries remain opt-in because a normal empty stop can be a
 * valid provider result. Transient-error retries use the shared provider error
 * classifier and are separately bounded by the caller's policy.
 */
import * as AIError from "../error";
import type { AssistantMessage, AssistantMessageEvent, Context, DiscardedAttemptReason, PriorRequest } from "../types";
import { AssistantMessageEventStream } from "./event-stream";
import { waitForRetry } from "./retry-wait";

export const MAX_EMPTY_COMPLETION_RETRIES = 2;
export const EMPTY_COMPLETION_BASE_DELAY_MS = 500;

const NON_WHITESPACE_RE = /\S/;

/**
 * Whether a completed assistant message carries content worth delivering: an
 * image, tool call, or any non-whitespace text. An empty/whitespace-only message
 * — or one that only ever produced thinking — is the "empty response" failure.
 */
export function hasVisibleAssistantContent(message: AssistantMessage): boolean {
	for (const block of message.content) {
		if (block.type === "image") return true;
		if (block.type === "toolCall") return true;
		if (block.type === "text" && NON_WHITESPACE_RE.test(block.text)) return true;
	}
	return false;
}

/** A streamed event that delivers content worth committing the attempt for. `toolcall_start` and `toolcall_end` markers are excluded: they carry no argument data, so a stream that dies after the start but before any delta content should be retried rather than committed. A `toolcall_delta` with a non-empty delta string is what commits a tool call — string-arg hosts emit `{}` itself as a delta, so completed zero-argument calls commit on their args. Object-arg hosts merge `{}` delta-free (the flush is suppressed and both sweeps finalize through the same `finishToolCallBlock`), so a completed call there is event-identical to an unfilled one and bounded-retries instead. Committing on `toolcall_end` would also commit mid-args transport failures that today recover invisibly via retry. Safe either way: buffered output never reached the consumer and the tool never executed. */
function isMeaningfulCompletionEvent(event: AssistantMessageEvent): boolean {
	switch (event.type) {
		case "text_delta":
		case "thinking_delta":
		case "toolcall_delta":
			return event.delta.length > 0;
		case "text_end":
		case "thinking_end":
			return event.content.length > 0;
		case "image_end":
			return true;
		case "toolcall_start":
		case "toolcall_end":
			return false;
		default:
			return false;
	}
}

export function priorRequest(message: AssistantMessage): PriorRequest {
	const { sentRequestId, model, usage, stopReason, timestamp, duration, responseModel } = message;
	const { errorStatus, errorCode, errorId, gatewayStatus, gatewayCode } = message;
	return {
		sentRequestId,
		model,
		usage,
		stopReason,
		timestamp,
		duration,
		responseModel,
		errorStatus,
		errorCode,
		errorId,
		gatewayStatus,
		gatewayCode,
	};
}

export interface StreamRetryOptions {
	signal?: AbortSignal;
	providerRetryWait?: (delayMs: number, signal?: AbortSignal) => Promise<void>;
	acceptEmptyResponse?: boolean;
	onDiscardedAttempt?: (message: AssistantMessage, reason: DiscardedAttemptReason) => void;
}

/**
 * Error messages whose transient HTTP status (408, 429, 5xx) the transport
 * owned: it either spent its retry budget on it or declined to retry it
 * (`x-should-retry: false`, a zero-limit 429). A replay would multiply or
 * override that decision, so the provider marks them. In-band errors inside a
 * 200 stream are not marked and keep their one replay.
 */
export const transportExhaustedMessages = new WeakSet<AssistantMessage>();

/** Controls which replay-safe provider results may issue a fresh request. */
export interface ReplaySafeStreamRetryPolicy {
	/** Retry benign terminal stops that contain no visible output. */
	retryEmptyCompletion?: boolean | (() => boolean);
	/** Retry transient provider errors before output is committed. */
	retryProviderErrors?: boolean;
	/** Maximum transient provider-error retries; empty completions keep their shared fixed budget. */
	maxProviderErrorRetries?: number;
}

class FinalizedProviderStreamError extends Error {
	readonly status?: number;

	constructor(message: string, status: number | undefined) {
		super(message);
		this.name = "FinalizedProviderStreamError";
		this.status = status;
	}
}

/**
 * Re-issues a fresh provider request only while the current attempt remains
 * replay-safe. Buffered pre-output events from discarded attempts never reach
 * consumers.
 */
export function withReplaySafeStreamRetry<M, O extends StreamRetryOptions>(
	model: M,
	context: Context,
	options: O | undefined,
	attempt: (model: M, context: Context, options?: O) => AssistantMessageEventStream,
	policy: ReplaySafeStreamRetryPolicy,
): AssistantMessageEventStream {
	const outer = new AssistantMessageEventStream();
	const signal = options?.signal;
	let emptyRetries = 0;
	let providerErrorRetries = 0;
	const prior: PriorRequest[] = [];

	const runAttempt = (): void => {
		const buffered: AssistantMessageEvent[] = [];
		let committed = options?.acceptEmptyResponse === true;
		let settled = false;
		const flush = (): void => {
			if (buffered.length === 0) return;
			for (let i = 0; i < buffered.length; i++) outer.push(buffered[i]!);
			buffered.length = 0;
		};
		const handleTerminal = (
			terminal: AssistantMessageEvent | undefined,
			inner: AssistantMessageEventStream,
		): void => {
			if (settled) return;
			settled = true;
			inner.clearSink();
			const ended =
				terminal?.type === "done" ? terminal.message : terminal?.type === "error" ? terminal.error : undefined;
			if (ended && prior.length > 0) ended.priorRequests = [...prior, ...(ended.priorRequests ?? [])];

			const completedMessage = terminal?.type === "done" ? terminal.message : undefined;
			const retryEmpty =
				(typeof policy.retryEmptyCompletion === "function"
					? policy.retryEmptyCompletion()
					: policy.retryEmptyCompletion === true) &&
				options?.acceptEmptyResponse !== true &&
				!committed &&
				completedMessage !== undefined &&
				completedMessage.stopReason === "stop" &&
				completedMessage.stopDetails?.type !== "pause_turn" &&
				completedMessage.stopDetails?.type !== "compaction" &&
				!completedMessage.errorMessage &&
				(completedMessage.usage?.output ?? 0) <= 1 &&
				!hasVisibleAssistantContent(completedMessage) &&
				emptyRetries < MAX_EMPTY_COMPLETION_RETRIES;
			const failedMessage = terminal?.type === "error" ? terminal.error : undefined;
			const retryProviderError =
				policy.retryProviderErrors === true &&
				!committed &&
				failedMessage?.stopReason === "error" &&
				failedMessage.errorMessage !== undefined &&
				providerErrorRetries < (policy.maxProviderErrorRetries ?? 0) &&
				!transportExhaustedMessages.has(failedMessage) &&
				AIError.isProviderRetryableError(
					new FinalizedProviderStreamError(failedMessage.errorMessage, failedMessage.errorStatus),
				);

			let delayMs: number | undefined;
			if (retryEmpty) {
				delayMs = EMPTY_COMPLETION_BASE_DELAY_MS * 2 ** emptyRetries;
				emptyRetries++;
			} else if (retryProviderError) {
				delayMs = EMPTY_COMPLETION_BASE_DELAY_MS * 2 ** providerErrorRetries;
				providerErrorRetries++;
			}

			if (delayMs !== undefined && !signal?.aborted) {
				waitForRetry(options?.providerRetryWait, delayMs, signal).then(
					() => {
						// The discarded attempt reached the provider and may be billed; report it before replacing
						// it. One that carried no token and no billing frame (a bare 429 or 5xx) billed nothing.
						// Accounting never fails the request it accounts for.
						const discarded = retryEmpty ? completedMessage : failedMessage;
						try {
							if (discarded && ((discarded.usage?.totalTokens ?? 0) > 0 || discarded.usage?.aiu !== undefined))
								options?.onDiscardedAttempt?.(discarded, retryEmpty ? "empty-completion" : "provider-error");
						} catch {}
						if (discarded?.sentRequestId !== undefined)
							prior.splice(0, prior.length, ...(discarded.priorRequests ?? []), priorRequest(discarded));
						runAttempt();
					},
					waitError => {
						flush();
						if (signal?.aborted) {
							if (terminal) outer.push(terminal);
						} else {
							outer.fail(waitError);
						}
					},
				);
				return;
			}

			flush();
			if (terminal) {
				outer.push(terminal);
			} else if (!outer.done) {
				inner.result().then(
					result => {
						if (prior.length > 0) result.priorRequests = [...prior, ...(result.priorRequests ?? [])];
						if (!outer.done) outer.end(result);
					},
					error => {
						if (!outer.done) outer.fail(error);
					},
				);
			}
		};

		let inner: AssistantMessageEventStream;
		try {
			// The attempt factory can throw synchronously (e.g. a config error
			// raised before it creates its stream); surface it on the outer stream
			// rather than leaking an unhandled rejection that never settles.
			inner = attempt(model, context, options);
		} catch (error) {
			flush();
			outer.fail(error);
			return;
		}
		inner.setSink({
			onEvent(event) {
				if (settled) return;
				if (event.type === "done" || event.type === "error") {
					handleTerminal(event, inner);
					return;
				}
				if (!committed && !isMeaningfulCompletionEvent(event)) {
					buffered.push(event);
					return;
				}
				committed = true;
				flush();
				outer.push(event);
				if (outer.done) {
					settled = true;
					inner.clearSink();
				}
			},
			onEnd(result, hasResult) {
				if (settled) return;
				if (hasResult && result !== undefined) {
					settled = true;
					flush();
					if (prior.length > 0) result.priorRequests = [...prior, ...(result.priorRequests ?? [])];
					if (!outer.done) outer.end(result);
					return;
				}
				handleTerminal(undefined, inner);
			},
			onFail(error) {
				if (settled) return;
				settled = true;
				flush();
				outer.fail(error);
			},
		});
	};

	runAttempt();
	return outer;
}
