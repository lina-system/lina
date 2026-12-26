/**
 * First-use provider loading with shared stream error, cancellation, and timeout handling.
 */

import type { CompatOf } from "@lina-agent-runtime/catalog/types";
import * as AIError from "../error";
import { streamOpenAICompletions as runOpenAICompletions } from "./openai-completions";
import type { Api, AssistantMessage, AssistantMessageEvent, Context, Model, OptionsForApi } from "../types";
import { type AbortSourceTracker, createAbortSourceTracker } from "../utils/abort";
import { AssistantMessageEventStream as EventStreamImpl } from "../utils/event-stream";
import {
	getOpenAIStreamFirstEventTimeoutMs,
	getOpenAIStreamIdleTimeoutMs,
	getStreamFirstEventTimeoutMs,
	getStreamIdleTimeoutMs,
	iterateWithIdleTimeout,
} from "../utils/idle-iterator";

type ProviderStream<TApi extends Api> = (
	model: Model<TApi>,
	context: Context,
	options: OptionsForApi<TApi>,
) => AsyncIterable<AssistantMessageEvent>;

// ---------------------------------------------------------------------------
// Stream forwarding / error helpers
// ---------------------------------------------------------------------------

const STREAM_IDLE_TIMEOUT_ERROR = "Provider stream stalled while waiting for the next event";
const STREAM_FIRST_EVENT_TIMEOUT_ERROR = "Provider stream timed out while waiting for the first event";

function hasFinalResult(
	source: AsyncIterable<AssistantMessageEvent>,
): source is AsyncIterable<AssistantMessageEvent> & { result(): Promise<AssistantMessage> } {
	return typeof (source as { result?: unknown }).result === "function";
}

/**
 * floor used when neither caller option nor env var pins a value. Generic env
 * vars (`PI_STREAM_FIRST_EVENT_TIMEOUT_MS`, `PI_STREAM_IDLE_TIMEOUT_MS`) still
 * take precedence unless a provider opts into OpenAI-family idle flooring for
 * local backends that users historically tuned with `PI_OPENAI_STREAM_IDLE_TIMEOUT_MS`.
 */
interface StreamLimits {
	defaultFirstEventTimeoutMs?: number;
	defaultIdleTimeoutMs?: number;
	/**
	 * The provider implementation already wraps its upstream transport with
	 * stream timeouts. Keep the shared watchdog from racing it with generic errors.
	 */
	providerHandlesStreamTimeouts?: boolean;
	/**
	 * Apply OpenAI-family idle timeout precedence in the shared wrapper. Used by
	 * local backends whose users historically tune slow prompt-processing gaps
	 * with `PI_OPENAI_STREAM_IDLE_TIMEOUT_MS`.
	 */
	openAIIdleEnvFloorsFirstEvent?: boolean;
}

const PROVIDER_HANDLED_STREAM_TIMEOUTS: StreamLimits = {
	providerHandlesStreamTimeouts: true,
};

/**
 * Forward a stream through a synchronous push sink when the provider already
 * owns its stream watchdogs, skipping redundant outer `EventStream` wrappers
 * and `iterateWithIdleTimeout` races.
 */
function pipeProviderStream<TApi extends Api>(
	target: EventStreamImpl,
	source: AsyncIterable<AssistantMessageEvent>,
	model: Model<TApi>,
	options: OptionsForApi<TApi>,
	abortTracker: AbortSourceTracker,
	limits?: StreamLimits,
): void {
	const providerHandlesStreamTimeouts = limits?.providerHandlesStreamTimeouts === true;
	if (providerHandlesStreamTimeouts && source instanceof EventStreamImpl) {
		const abortSignal = options.signal;
		if (!abortSignal) {
			source.setSink({
				onEvent(event) {
					if (target.done) {
						source.clearSink();
						return;
					}
					target.push(event);
				},
				onEnd(result, hasResult) {
					if (target.done) return;
					if (hasResult && result !== undefined) {
						target.end(result);
						return;
					}
					source.result().then(
						resolved => {
							if (!target.done) target.end(resolved);
						},
						error => {
							const stopReason = abortTracker.wasCallerAbort() ? "aborted" : "error";
							const message = createProviderStreamError(model, error, stopReason);
							if (!target.done) {
								target.push({ type: "error", reason: stopReason, error: message });
								target.end(message);
							}
						},
					);
				},
				onFail(error) {
					if (target.done) return;
					const stopReason = abortTracker.wasCallerAbort() ? "aborted" : "error";
					const message = createProviderStreamError(model, error, stopReason);
					target.push({ type: "error", reason: stopReason, error: message });
					target.end(message);
				},
			});
			return;
		}
		// Pace subsequent events in a synchronous burst one per microtask so a consumer
		// calling abort() inside `for await` cancels before a buffered `done` resolves the stream.
		const pending: AssistantMessageEvent[] = [];
		let head = 0;
		let pumping = false;
		let closed = false;
		let pendingEnd: { result: AssistantMessage | undefined; hasResult: boolean } | undefined;
		let pendingFail: { error: unknown } | undefined;
		const cleanup = () => {
			abortSignal.removeEventListener("abort", onAbort);
		};
		const clearPending = () => {
			pending.length = 0;
			head = 0;
		};
		const finishEnd = (result: AssistantMessage | undefined, hasResult: boolean) => {
			cleanup();
			closed = true;
			if (target.done) return;
			if (hasResult && result !== undefined) {
				target.end(result);
				return;
			}
			source.result().then(
				resolved => {
					if (!target.done) target.end(resolved);
				},
				error => {
					const stopReason = abortTracker.wasCallerAbort() ? "aborted" : "error";
					const message = createProviderStreamError(model, error, stopReason);
					if (!target.done) {
						target.push({ type: "error", reason: stopReason, error: message });
						target.end(message);
					}
				},
			);
		};
		const finishFail = (error: unknown) => {
			cleanup();
			closed = true;
			if (target.done) return;
			const stopReason = abortTracker.wasCallerAbort() ? "aborted" : "error";
			const message = createProviderStreamError(model, error, stopReason);
			target.push({ type: "error", reason: stopReason, error: message });
			target.end(message);
		};
		const onAbort = () => {
			if (closed || target.done) return;
			closed = true;
			clearPending();
			pendingEnd = undefined;
			pendingFail = undefined;
			source.clearSink();
			const message = createProviderStreamError(model, abortSignal.reason ?? new AIError.AbortError(), "aborted");
			target.push({ type: "error", reason: "aborted", error: message });
			target.end(message);
		};
		const pushEvent = (event: AssistantMessageEvent): boolean => {
			if (event.type === "done" || event.type === "error") {
				cleanup();
				closed = true;
				clearPending();
			}
			target.push(event);
			if (target.done) {
				source.clearSink();
				cleanup();
				closed = true;
				clearPending();
				return false;
			}
			return !closed;
		};
		const pump = () => {
			if (closed || target.done) {
				pumping = false;
				return;
			}
			if (abortSignal.aborted) {
				pumping = false;
				onAbort();
				return;
			}
			if (head < pending.length) {
				const event = pending[head++]!;
				if (head === pending.length) clearPending();
				if (!pushEvent(event)) {
					pumping = false;
					return;
				}
				queueMicrotask(pump);
				return;
			}
			if (pendingEnd) {
				const { result, hasResult } = pendingEnd;
				pendingEnd = undefined;
				pumping = false;
				finishEnd(result, hasResult);
				return;
			}
			if (pendingFail) {
				const { error } = pendingFail;
				pendingFail = undefined;
				pumping = false;
				finishFail(error);
				return;
			}
			pumping = false;
		};
		if (abortSignal.aborted) {
			onAbort();
			return;
		}
		abortSignal.addEventListener("abort", onAbort, { once: true });
		source.setSink({
			onEvent(event) {
				if (closed || target.done) {
					source.clearSink();
					cleanup();
					return;
				}
				if (!pumping) {
					if (!pushEvent(event)) return;
					pumping = true;
					// Wait two microtasks on the initial burst so `for await` reads event 0 before event 1 lands.
					queueMicrotask(() => queueMicrotask(pump));
					return;
				}
				pending.push(event);
			},
			onEnd(result, hasResult) {
				if (closed) return;
				if (pumping) {
					pendingEnd = { result, hasResult };
					return;
				}
				finishEnd(result, hasResult);
			},
			onFail(error) {
				if (closed) return;
				if (pumping) {
					pendingFail = { error };
					return;
				}
				finishFail(error);
			},
		});
		return;
	}
	forwardStream(target, source, model, options, abortTracker, limits);
}

function forwardStream<TApi extends Api>(
	target: EventStreamImpl,
	source: AsyncIterable<AssistantMessageEvent>,
	model: Model<TApi>,
	options: OptionsForApi<TApi>,
	abortTracker: AbortSourceTracker,
	limits?: StreamLimits,
): void {
	(async () => {
		try {
			const providerHandlesStreamTimeouts = limits?.providerHandlesStreamTimeouts === true;
			// Per-model catalog compat can widen the fallback watchdog for hosts
			// with no keepalive events (e.g. Bedrock reasoning models that go
			// quiet for minutes mid-thinking, issue #4758). Caller options and
			// env overrides still take precedence over the compat fallback. The
			// annotated local up-casts the generic CompatOf<TApi> by assignment,
			// so any compat shape redeclaring `streamIdleTimeoutMs` with another
			// type is a compile error here.
			const compat: CompatOf<Api> | undefined = model.compat;
			const compatIdleTimeoutMs =
				compat !== undefined && "streamIdleTimeoutMs" in compat ? compat.streamIdleTimeoutMs : undefined;
			const idleTimeoutFallbackMs = compatIdleTimeoutMs ?? limits?.defaultIdleTimeoutMs;
			const idleTimeoutMs = providerHandlesStreamTimeouts
				? undefined
				: (options.streamIdleTimeoutMs ??
					(limits?.openAIIdleEnvFloorsFirstEvent
						? getOpenAIStreamIdleTimeoutMs(idleTimeoutFallbackMs)
						: getStreamIdleTimeoutMs(idleTimeoutFallbackMs)));
			const firstItemTimeoutMs = providerHandlesStreamTimeouts
				? 0
				: (options.streamFirstEventTimeoutMs ??
					(limits?.openAIIdleEnvFloorsFirstEvent
						? getOpenAIStreamFirstEventTimeoutMs(idleTimeoutMs, limits.defaultFirstEventTimeoutMs)
						: getStreamFirstEventTimeoutMs(idleTimeoutMs, limits?.defaultFirstEventTimeoutMs)));
			// Providers with a server-driven local tool bridge (e.g. the Cursor
			// exec channel) mark their stream busy while a local tool runs; the
			// watchdog must not read that silence as a provider stall (#4593).
			const localWorkSource = source instanceof EventStreamImpl ? source : undefined;
			const watchedSource = iterateWithIdleTimeout(source, {
				idleTimeoutMs,
				firstItemTimeoutMs,
				errorMessage: STREAM_IDLE_TIMEOUT_ERROR,
				firstItemErrorMessage: STREAM_FIRST_EVENT_TIMEOUT_ERROR,
				onIdle: () => abortTracker.abortLocally(new AIError.StreamTimeoutError(STREAM_IDLE_TIMEOUT_ERROR)),
				onFirstItemTimeout: () =>
					abortTracker.abortLocally(new AIError.StreamTimeoutError(STREAM_FIRST_EVENT_TIMEOUT_ERROR)),
				abortSignal: options.signal,
				// The synthetic `start` event is yielded immediately by every provider before
				// the upstream model has emitted any tokens. Treating it as the first "real"
				// item would flip the watchdog from `firstItemTimeoutMs` to the much shorter
				// `idleTimeoutMs` while we're still legitimately waiting on the model's
				// first response (slow first-token from reasoning models, cold proxies, etc.).
				isProgressItem: event => (event as AssistantMessageEvent).type !== "start",
				localWork: localWorkSource,
			});

			for await (const event of watchedSource) {
				target.push(event);
			}
			if (hasFinalResult(source)) {
				target.end(await source.result());
			} else {
				target.end();
			}
		} catch (error) {
			const stopReason = abortTracker.wasCallerAbort() ? "aborted" : "error";
			const message = createProviderStreamError(model, error, stopReason);
			target.push({ type: "error", reason: stopReason, error: message });
			target.end(message);
		}
	})();
}

function createProviderStreamError<TApi extends Api>(
	model: Model<TApi>,
	error: unknown,
	stopReason: Extract<AssistantMessage["stopReason"], "aborted" | "error"> = "error",
): AssistantMessage {
	return {
		role: "assistant",
		content: [],
		api: model.api,
		provider: model.provider,
		model: model.id,
		usage: {
			input: 0,
			output: 0,
			cacheRead: 0,
			cacheWrite: 0,
			totalTokens: 0,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
		},
		stopReason,
		errorId: stopReason === "error" ? AIError.classify(error, model.api) || undefined : undefined,
		errorMessage:
			stopReason === "aborted" ? "Request was aborted" : error instanceof Error ? error.message : String(error),
		timestamp: Date.now(),
	};
}

// ---------------------------------------------------------------------------
// Provider stream wrapper
// ---------------------------------------------------------------------------

/**
 * Wraps a provider stream whose module loads on first call.
 *
 * `load` MUST call `import` with a string literal: `Bun.build` bundles only
 * literal specifiers, so a forwarded module name fails in compiled binaries.
 * A failed load or a throwing provider surfaces as the stream's `error` event.
 */
function createLazyProviderStream<TModule, TApi extends Api>(
	load: () => Promise<TModule>,
	pick: (mod: TModule) => ProviderStream<TApi>,
	limits?: StreamLimits,
): (model: Model<TApi>, context: Context, options: OptionsForApi<TApi>) => EventStreamImpl {
	let cachedMod: TModule | undefined;
	return (model, context, options) => {
		const streamOptions: OptionsForApi<TApi> = options ?? {};
		if (cachedMod !== undefined && limits?.providerHandlesStreamTimeouts === true) {
			try {
				const inner = pick(cachedMod)(model, context, streamOptions);
				if (inner instanceof EventStreamImpl) {
					if (!streamOptions.signal) return inner;
					const outer = new EventStreamImpl();
					const abortTracker = createAbortSourceTracker(streamOptions.signal);
					pipeProviderStream(outer, inner, model, streamOptions, abortTracker, limits);
					return outer;
				}
				const outer = new EventStreamImpl();
				const abortTracker = createAbortSourceTracker(streamOptions.signal);
				forwardStream(outer, inner, model, streamOptions, abortTracker, limits);
				return outer;
			} catch (error) {
				const outer = new EventStreamImpl();
				const message = createProviderStreamError(model, error);
				outer.push({ type: "error", reason: "error", error: message });
				outer.end(message);
				return outer;
			}
		}

		const outer = new EventStreamImpl();
		load()
			.then(mod => {
				cachedMod = mod;
				const abortTracker = createAbortSourceTracker(streamOptions.signal);
				const providerOptions: OptionsForApi<TApi> = { ...streamOptions, signal: abortTracker.requestSignal };
				const inner = pick(mod)(model, context, providerOptions);
				pipeProviderStream(outer, inner, model, streamOptions, abortTracker, limits);
			})
			.catch(error => {
				const message = createProviderStreamError(model, error);
				outer.push({ type: "error", reason: "error", error: message });
				outer.end(message);
			});

		return outer;
	};
}

/** Stream Anthropic responses with provider-owned timeout handling. */
export const streamAnthropic = createLazyProviderStream(
	() => import("./anthropic"),
	mod => mod.streamAnthropic,
	PROVIDER_HANDLED_STREAM_TIMEOUTS,
);

/**
 * Stream Chat Completions directly without dynamic import; attach the shared
 * abort-aware push sink when the caller passes an AbortSignal so aborts end
 * cleanly with empty content and the generic abort sentinel (matching the
 * other built-in providers) while signal-less streams pay zero wrapper cost.
 */
export function streamOpenAICompletions(
	model: Model<"openai-completions">,
	context: Context,
	options: OptionsForApi<"openai-completions">,
): EventStreamImpl {
	const streamOptions = options ?? {};
	try {
		const inner = runOpenAICompletions(model, context, streamOptions);
		if (!streamOptions.signal) return inner;
		const outer = new EventStreamImpl();
		const abortTracker = createAbortSourceTracker(streamOptions.signal);
		pipeProviderStream(outer, inner, model, streamOptions, abortTracker, PROVIDER_HANDLED_STREAM_TIMEOUTS);
		return outer;
	} catch (error) {
		const outer = new EventStreamImpl();
		const message = createProviderStreamError(model, error);
		outer.push({ type: "error", reason: "error", error: message });
		outer.end(message);
		return outer;
	}
}

/** Stream Responses with provider-owned timeout handling. */
export const streamOpenAIResponses = createLazyProviderStream(
	() => import("./openai-responses"),
	mod => mod.streamOpenAIResponses,
	PROVIDER_HANDLED_STREAM_TIMEOUTS,
);
