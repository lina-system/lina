/**
 * Thinking-loop guard: detects degenerate reasoning/text loops and continues
 * once from pre-loop progress, failing with `Flag.ThinkingLoop` if the retry
 * loops too. Disable with `PI_NO_THINKING_LOOP_GUARD=1`.
 */
import { resolveCatalogPolicy } from "@lina-agent-runtime/catalog/compat/catalog-policy";
import { logger, prompt } from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import continuationPrompt from "../prompts/thinking-loop-continuation.md" with { type: "text" };
import planningPrompt from "../prompts/thinking-planning-continuation.md" with { type: "text" };
import type {
	Api,
	AssistantMessage,
	AssistantMessageEvent,
	Context,
	Model,
	StreamOptions,
	ThinkingContent,
	Usage,
} from "../types";
import { AssistantMessageEventStream } from "./event-stream";

/** "stream stall" lets session/transport retry classifiers treat this as transient. */
export const THINKING_LOOP_ERROR_MARKER = "Thinking loop detected";
export const GEMINI_HEADER_RUNAWAY_THRESHOLD = 64;

const EXACT_TAIL_WINDOW = 4096;
const EXACT_TAIL_COMPACT_AT = EXACT_TAIL_WINDOW * 2;
const EXACT_MAX_UNIT = 1024;
const EXACT_CHECK_STRIDE = 128;
const EXACT_SHORT_MAX_UNIT = 60;
const EXACT_SHORT_MIN_REPEATED_CHARS = 180;
const EXACT_LONG_MIN_REPEATED_CHARS = 1024;
const EXACT_PUNCTUATION_MIN_REPEATED_CHARS = EXACT_LONG_MIN_REPEATED_CHARS;
// Every valid cycle satisfies exactZ[len] >= 135 (short: 3/4 * 180; long/punct: >= 682),
// so the final 128 chars must always reappear at least `len` chars earlier.
const EXACT_NEEDLE_LEN = 128;

const SEGMENT_CHAR_CAP = 700;
const SEGMENT_MIN_NORM_CHARS = 60;
const SEGMENT_WINDOW = 16;
const SEGMENT_SIMILARITY = 0.8;
const SEGMENT_MIN_COUNT = 8;
const SEGMENT_MIN_CLUSTER = 4;

const JSON_STRING_TAIL = /^[^"\n]*"(?=\s*[,}\]:])/;
const JSON_STRING_LEAD = /^\s*"(?:\\.|[^"\\\n])*"?(?=\s*[,}\]:]|$)/;
const JSON_STRING = /(?<=[{[,:]\s*)"(?:\\.|[^"\\\n])*"?/g;
const JSON_SCALAR = /""|-?\d[\d.eE+-]*|true|false|null/;
const JSON_SCALAR_ARRAY = new RegExp(
	`\\[\\s*(?:(?:${JSON_SCALAR.source})(?:\\s*,\\s*(?:${JSON_SCALAR.source}))*)?\\s*\\]`,
);
const JSON_FIELD = new RegExp(
	`(?:^|[{,])\\s*""\\s*:\\s*(?:${JSON_SCALAR.source}|${JSON_SCALAR_ARRAY.source})|^\\s*""(?=\\s*[,}\\]])`,
	"gm",
);
const JSON_MIN_FIELDS = 2;
const JSON_MIN_FIELD_SHARE = 0.5;
const TABLE_ROW_MIN_PIPES = 2;
const TABLE_MIN_LINES = 2;
const TABLE_ROW_MIN_SHARE = 0.6;

const LEX_NOVELTY_WINDOW = 8;
// Calibrated on 536k non-Gemini reasoning blocks: worst legitimate run was 7.
const LEX_STALL_NOVELTY_FLOOR = 0.2;
const LEX_STALL_MIN_RUN = 8;

const HEADER_HASH_RE = /^[ \t]*#{1,6}[ \t].*$/gm;
const HEADER_BOLD_RE = /^[ \t]*\*{2,3}.+?\*{2,3}[ \t]*$/gm;
const NON_ASCII_RE = /[^\x00-\x7f]/;
const CONCRETE_ANCHOR =
	/`[^`]+`|\b\w{2,}\.[a-zA-Z]\w{0,4}\b|[\w-]+(?:\/[\w-]+){2,}|\b\w+_\w+\b|\b[a-z]+[A-Z]\w*\b|\b[A-Z][a-z]+[A-Z]\w*\b/g;
// Per-line rather than fence-stateful because thought summaries often leave fences unclosed.
const CODE_LINE = /^(?:[ \t]*```.*|(?: {2,}|\t)(?![ \t]*(?:[-*+]|\d+[.)])[ \t]).*|.*[{}[\](;,>][ \t]*)$/gm;
const SEGMENT_TOKEN =
	/([\p{sc=Han}\p{sc=Hira}\p{sc=Kana}\p{sc=Thai}\p{sc=Laoo}\p{sc=Khmr}\p{sc=Mymr}\u30FC]+)|[[\p{L}\p{M}\p{N}]--[\p{sc=Han}\p{sc=Hira}\p{sc=Kana}\p{sc=Thai}\p{sc=Laoo}\p{sc=Khmr}\p{sc=Mymr}\u30FC]]+/gv;
const UNICODE_LETTER_RE = /\p{L}/u;

export type LoopGuardLevel = "off" | "exact" | "semantic";

export function loopGuardLevel(model: Model<Api>, options?: StreamOptions): LoopGuardLevel {
	if (process.env.PI_NO_THINKING_LOOP_GUARD === "1" || options?.loopGuard?.enabled === false) return "off";
	const level = resolveCatalogPolicy(model).thinkingLoopGuard;
	if (level === "off") return "off";
	return level === "semantic" && !options?.loopGuard?.exactOnly ? "semantic" : "exact";
}

export class ThinkingLoopDetector {
	#tail = "";
	#exactScannedAt = 0;
	#pending = "";
	#nlRunStart = -1;
	#window: Set<string>[] = [];
	#windowAt: number[] = [];
	#count = 0;
	#wordWindow: Set<string>[] = [];
	#wordCounts = new Map<string, number>();
	#anchorWindow: Set<string>[] = [];
	#anchorCounts = new Map<string, number>();
	#lexStallRun = 0;
	#fed = 0;
	#stallAt = 0;
	#loopStart = 0;
	#titleAt: number | undefined;
	readonly #semanticHeuristics: boolean;

	constructor(semanticHeuristics = true) {
		this.#semanticHeuristics = semanticHeuristics;
	}

	get loopStart(): number {
		return this.#loopStart;
	}

	push(delta: string): string | null {
		if (!delta) return null;
		this.#fed += delta.length;
		if (delta.length >= EXACT_TAIL_WINDOW) {
			this.#tail = delta.slice(-EXACT_TAIL_WINDOW);
		} else {
			this.#tail += delta;
			if (this.#tail.length > EXACT_TAIL_COMPACT_AT) this.#tail = this.#tail.slice(-EXACT_TAIL_WINDOW);
		}
		this.#exactScannedAt += delta.length;
		if (this.#exactScannedAt >= EXACT_CHECK_STRIDE || delta.length >= EXACT_CHECK_STRIDE) {
			this.#exactScannedAt = 0;
			const exact = detectExactSuffixCycle(this.#tail, Math.max(0, this.#tail.length - EXACT_TAIL_WINDOW));
			if (exact) return this.#exactCycle(exact);
		}
		if (!this.#semanticHeuristics) return null;

		const prevLen = this.#pending.length;
		const mightHaveBlank = this.#nlRunStart !== -1 || delta.indexOf("\n") !== -1;
		this.#pending += delta;
		if (!mightHaveBlank && this.#pending.length <= SEGMENT_CHAR_CAP) return null;

		let scanFrom = this.#nlRunStart !== -1 ? this.#nlRunStart : prevLen;
		while (true) {
			const at = this.#fed - this.#pending.length;
			let raw: string;
			const boundary = mightHaveBlank ? findBlankLine(this.#pending, scanFrom) : null;
			if (boundary !== null) {
				if (boundary.end === -1) {
					this.#nlRunStart = boundary.start;
					if (this.#pending.length <= SEGMENT_CHAR_CAP) return null;
					raw = this.#pending.slice(0, SEGMENT_CHAR_CAP);
					this.#pending = this.#pending.slice(SEGMENT_CHAR_CAP);
					this.#nlRunStart = this.#nlRunStart >= SEGMENT_CHAR_CAP ? this.#nlRunStart - SEGMENT_CHAR_CAP : 0;
					scanFrom = this.#nlRunStart;
				} else {
					raw = this.#pending.slice(0, boundary.start);
					this.#pending = this.#pending.slice(boundary.end);
					this.#nlRunStart = -1;
					scanFrom = 0;
				}
			} else {
				this.#nlRunStart = -1;
				if (this.#pending.length <= SEGMENT_CHAR_CAP) return null;
				raw = this.#pending.slice(0, SEGMENT_CHAR_CAP);
				this.#pending = this.#pending.slice(SEGMENT_CHAR_CAP);
				scanFrom = 0;
			}
			const hit = this.#consumeChunks(raw, at);
			if (hit) return hit;
		}
	}

	flush(): string | null {
		const exact = detectExactSuffixCycle(this.#tail, Math.max(0, this.#tail.length - EXACT_TAIL_WINDOW));
		if (exact) return this.#exactCycle(exact);
		if (!this.#semanticHeuristics || !this.#pending) return null;
		const raw = this.#pending;
		this.#pending = "";
		this.#nlRunStart = -1;
		return this.#consumeChunks(raw, this.#fed - raw.length);
	}

	#exactCycle([unit, times, run]: [string, number, number]): string {
		this.#loopStart = this.#fed - run;
		return `repeated an exact ${unit.length}-character cycle ${times}× back-to-back`;
	}

	#consumeChunks(raw: string, at: number): string | null {
		for (let start = 0; start < raw.length; start += SEGMENT_CHAR_CAP) {
			const hit = this.#consumeSegment(raw.slice(start, start + SEGMENT_CHAR_CAP), at + start);
			if (hit) return hit;
		}
		return null;
	}

	#consumeSegment(raw: string, at: number): string | null {
		let untitled = raw;
		if (untitled.includes("#")) untitled = untitled.replace(HEADER_HASH_RE, "");
		if (untitled.includes("**")) untitled = untitled.replace(HEADER_BOLD_RE, "");
		if (untitled.trim() === "") {
			this.#titleAt ??= at;
			return null;
		}
		const titleAt = this.#titleAt;
		this.#titleAt = undefined;
		const segment = untitled.replace(CODE_LINE, "");
		const { tokens, normLen } = tokenizeSegment(segment);
		if (normLen < SEGMENT_MIN_NORM_CHARS || isStructuredSegment(segment)) return null;
		const start = titleAt ?? at;

		const fingerprint = trigramShingles(tokens);
		let cluster = 1;
		let clusterAt = start;
		for (let i = 0; i < this.#window.length; i++) {
			if (!meetsSimilarityFloor(fingerprint, this.#window[i])) continue;
			if (cluster === 1) clusterAt = this.#windowAt[i];
			cluster++;
		}

		const words = new Set<string>(tokens);
		let unseen = 0;
		for (const w of words) if (!this.#wordCounts.has(w)) unseen++;
		const novelty = this.#wordCounts.size === 0 ? 1 : unseen / words.size;

		const anchors = new Set<string>();
		for (const match of segment.matchAll(CONCRETE_ANCHOR)) anchors.add(match[0].replace(/`/g, "").toLowerCase());
		let newAnchor = false;
		for (const anchor of anchors) {
			if (!this.#anchorCounts.has(anchor)) {
				newAnchor = true;
				break;
			}
		}

		if (novelty <= LEX_STALL_NOVELTY_FLOOR && !newAnchor) {
			if (this.#lexStallRun++ === 0) this.#stallAt = start;
		} else {
			this.#lexStallRun = 0;
		}

		this.#window.push(fingerprint);
		this.#windowAt.push(start);
		if (this.#window.length > SEGMENT_WINDOW) {
			this.#window.shift();
			this.#windowAt.shift();
		}
		pushWindowSet(this.#wordWindow, this.#wordCounts, words, LEX_NOVELTY_WINDOW);
		pushWindowSet(this.#anchorWindow, this.#anchorCounts, anchors, LEX_NOVELTY_WINDOW);
		this.#count++;

		if (this.#count >= SEGMENT_MIN_COUNT) {
			if (cluster >= SEGMENT_MIN_CLUSTER) {
				this.#loopStart = clusterAt;
				return `${cluster} near-identical segments within the last ${SEGMENT_WINDOW}`;
			}
			if (this.#lexStallRun >= LEX_STALL_MIN_RUN) {
				this.#loopStart = this.#stallAt;
				return `${this.#lexStallRun} low-information segments recycling recent wording`;
			}
		}
		return null;
	}
}

export function isReasoningSummaryHeader(line: string): boolean {
	return /^#{1,6}[ \t]+\S/.test(line) || /^\*{2,3}.+\*{2,3}$/.test(line);
}

export class GeminiHeaderRunDetector {
	#pending = "";
	#count = 0;
	#fired = false;

	push(delta: string): boolean {
		if (this.#fired || !delta) return false;
		this.#pending += delta;
		let nl = this.#pending.indexOf("\n");
		while (nl !== -1) {
			const line = this.#pending.slice(0, nl).trim();
			this.#pending = this.#pending.slice(nl + 1);
			if (line !== "" && isReasoningSummaryHeader(line) && ++this.#count >= GEMINI_HEADER_RUNAWAY_THRESHOLD) {
				this.#fired = true;
				return true;
			}
			nl = this.#pending.indexOf("\n");
		}
		return false;
	}

	get count(): number {
		return this.#count;
	}

	reset(): void {
		this.#pending = "";
		this.#count = 0;
		this.#fired = false;
	}
}

interface GuardConfig {
	semantic: boolean;
	checkText: boolean;
	headerRunaway: boolean;
}
interface LoopCut {
	detail: string;
	progress: string;
	inThinking: boolean;
	notice: string;
	snapshot: AssistantMessage | undefined;
	firstDeltaAt: number | undefined;
}
interface CutAttempt {
	failed: AssistantMessage;
	reasoning: ThinkingContent | undefined;
}

export function withThinkingLoopGuard<
	O extends { signal?: AbortSignal; loopGuard?: StreamOptions["loopGuard"] } | undefined,
>(
	model: Model<Api>,
	context: Context,
	options: O,
	dispatch: (context: Context, options: O) => AssistantMessageEventStream,
): AssistantMessageEventStream {
	const level = loopGuardLevel(model, options);
	if (level === "off") return dispatch(context, options);
	const config: GuardConfig = {
		semantic: level === "semantic",
		checkText: options?.loopGuard?.checkAssistantContent !== false,
		headerRunaway: options?.loopGuard?.toolCallReminder !== false && model.identity.class === "gemini",
	};
	const caller = options?.signal;
	const launch = (attemptContext: Context, attemptOptions: O) => {
		const controller = new AbortController();
		const signal = caller ? AbortSignal.any([caller, controller.signal]) : controller.signal;
		return { controller, events: dispatch(attemptContext, { ...attemptOptions, signal } as O) };
	};
	const outer = new AssistantMessageEventStream();
	// Synchronous dispatch keeps request-build throws observable to the caller.
	const first = launch(context, options);
	attachAttemptSink(first.events, outer, config, undefined, cut => {
		try {
			const prior = abandon(first.controller, model, cut);
			if (caller?.aborted) {
				outer.push({ type: "error", reason: "error", error: prior.failed });
				return;
			}
			logger.warn("Loop guard cut the reasoning; continuing from the progress before it.", {
				model: model.id,
				provider: model.provider,
				detail: cut.detail,
			});
			const next = launch(continuationContext(model, context, cut), options);
			attachAttemptSink(next.events, outer, config, prior, again => {
				try {
					logger.warn("Thinking loop detected again after continuing; failing the stream for retry.", {
						model: model.id,
						provider: model.provider,
						detail: again.detail,
					});
					outer.push({
						type: "error",
						reason: "error",
						error: foldCut(abandon(next.controller, model, again).failed, prior),
					});
				} catch (err) {
					if (!outer.done) outer.fail(err);
				}
			});
		} catch (err) {
			if (!outer.done) outer.fail(err);
		}
	});
	return outer;
}

function attachAttemptSink(
	inner: AssistantMessageEventStream,
	outer: AssistantMessageEventStream,
	config: GuardConfig,
	prior: CutAttempt | undefined,
	onCut: (cut: LoopCut) => void,
): void {
	const thinkingDetector = new ThinkingLoopDetector(config.semantic);
	const textDetector = new ThinkingLoopDetector(config.semantic);
	const headerDetector = config.headerRunaway && !prior ? new GeminiHeaderRunDetector() : undefined;
	let thinkingArmed = true;
	let textArmed = config.checkText;
	let textStarted = false;
	const thinkingChunks: string[] = [];
	const textChunks: string[] = [];
	let snapshot: AssistantMessage | undefined;
	let attemptStart: number | undefined;
	let firstDeltaAt: number | undefined;

	const joinProgress = (chunks: string[], limit: number): string =>
		chunks.length === 0 ? "" : chunks.join("").slice(0, limit).trimEnd();

	inner.setSink({
		onEvent(event) {
			if (outer.done) {
				inner.clearSink();
				return;
			}
			try {
				const type = event.type;
				const next = "partial" in event ? event.partial : type === "done" ? event.message : undefined;
				if (next) {
					if (next.timestamp !== attemptStart) {
						attemptStart = next.timestamp;
						firstDeltaAt = undefined;
					}
					snapshot = next;
				}
				if (
					firstDeltaAt === undefined &&
					(type === "text_delta" || type === "thinking_delta" || type === "toolcall_delta")
				) {
					firstDeltaAt = Date.now();
				}
				if (type === "error" && AIError.is(event.error.errorId, AIError.Flag.ThinkingLoop)) {
					inner.clearSink();
					onCut({
						detail: event.error.errorMessage ?? "provider reported a repetition stop",
						progress: "",
						inThinking: true,
						notice: prompt.render(continuationPrompt, { progress: false }),
						snapshot: event.error,
						firstDeltaAt,
					});
					return;
				}
				if (headerDetector) {
					if (type === "thinking_start" || type === "text_start" || type === "toolcall_start") {
						headerDetector.reset();
					} else if (type === "thinking_delta" && !textStarted && headerDetector.push(event.delta)) {
						inner.clearSink();
						const count = headerDetector.count;
						thinkingChunks.push(event.delta);
						const progress = thinkingChunks.join("").trimEnd();
						onCut({
							detail: `${count} consecutive planning headers without a tool call`,
							progress,
							inThinking: true,
							notice: prompt.render(planningPrompt, { count, progress: progress !== "" }),
							snapshot,
							firstDeltaAt,
						});
						return;
					}
				}
				let detail: string | null = null;
				let inThinking = true;
				if (type === "thinking_delta" && !textStarted) {
					thinkingArmed = true;
					thinkingChunks.push(event.delta);
					detail = thinkingDetector.push(event.delta);
				} else if (type === "thinking_end" && thinkingArmed) {
					detail = thinkingDetector.flush();
				} else if (type === "text_delta") {
					if (event.delta.length > 0) {
						thinkingArmed = false;
						textStarted = true;
					}
					if (textArmed) {
						textChunks.push(event.delta);
						detail = textDetector.push(event.delta);
						inThinking = false;
					}
				} else if (type === "toolcall_start" || type === "toolcall_delta") {
					textArmed = false;
				} else if (type === "done") {
					if (thinkingArmed) detail = thinkingDetector.flush();
					if (!detail && textArmed) {
						detail = textDetector.flush();
						inThinking = false;
					}
				}
				if (detail) {
					inner.clearSink();
					const progress = inThinking
						? joinProgress(thinkingChunks, thinkingDetector.loopStart)
						: joinProgress(textChunks, textDetector.loopStart);
					onCut({
						detail,
						progress,
						inThinking,
						notice: prompt.render(continuationPrompt, { progress: progress !== "" }),
						snapshot,
						firstDeltaAt,
					});
					return;
				}
				if (type === "done" || type === "error") inner.clearSink();
				outer.push(prior ? behindCut(event, prior) : event);
				if (outer.done) inner.clearSink();
			} catch (err) {
				inner.clearSink();
				if (!outer.done) outer.fail(err);
			}
		},
		onEnd(result, hasResult) {
			if (outer.done) return;
			if (hasResult && result !== undefined) {
				outer.end(prior ? foldCut(result, prior) : result);
				return;
			}
			inner.result().then(
				resolved => {
					if (!outer.done) outer.end(prior ? foldCut(resolved, prior) : resolved);
				},
				err => {
					if (!outer.done) outer.fail(err);
				},
			);
		},
		onFail(err) {
			if (!outer.done) outer.fail(err);
		},
	});
}

function abandon(controller: AbortController, model: Model<Api>, cut: LoopCut): CutAttempt {
	const failed = buildThinkingLoopError(model, cut.detail, cut.snapshot, cut.firstDeltaAt);
	controller.abort(AIError.attach(new Error(THINKING_LOOP_ERROR_MARKER), AIError.create(AIError.Flag.ThinkingLoop)));
	if (!cut.inThinking || !cut.progress) return { failed, reasoning: undefined };
	const summary = cut.snapshot?.content.find((b): b is ThinkingContent => b.type === "thinking")?.summary;
	return {
		failed,
		reasoning: { type: "thinking", thinking: cut.progress, ...(summary !== undefined && { summary }) },
	};
}

function continuationContext(model: Model<Api>, context: Context, cut: LoopCut): Context {
	const timestamp = Date.now();
	const messages = [...context.messages];
	if (cut.progress) {
		messages.push({
			role: "assistant",
			content: [{ type: "text", text: cut.progress }],
			api: model.api,
			provider: model.provider,
			model: model.id,
			usage: zeroUsage(),
			stopReason: "stop",
			timestamp,
		});
	}
	messages.push({ role: "user", content: cut.notice, attribution: "agent", timestamp });
	return { ...context, messages };
}

function behindCut(event: AssistantMessageEvent, prior: CutAttempt): AssistantMessageEvent {
	const { reasoning } = prior;
	if (event.type === "done") return { ...event, message: foldCut(event.message, prior) };
	if (event.type === "error") return { ...event, error: foldCut(event.error, prior) };
	if (!reasoning) return event;
	const partial = { ...event.partial, content: [reasoning, ...event.partial.content] };
	return event.type === "start" ? { ...event, partial } : { ...event, contentIndex: event.contentIndex + 1, partial };
}

function foldCut(message: AssistantMessage, prior: CutAttempt): AssistantMessage {
	const { failed, reasoning } = prior;
	const end = message.duration === undefined ? undefined : message.timestamp + message.duration;
	return {
		...message,
		// Keep errors empty so retry classifiers treat them as replay-safe.
		content: reasoning && message.stopReason !== "error" ? [reasoning, ...message.content] : message.content,
		usage: addUsage(failed.usage, message.usage),
		timestamp: failed.timestamp,
		...(failed.ttft !== undefined && { ttft: failed.ttft }),
		...(end !== undefined && { duration: end - failed.timestamp }),
	};
}

const addOpt = (a: number | undefined, b: number | undefined): number | undefined =>
	a === undefined ? b : b === undefined ? a : a + b;

function addUsage(a: Usage, b: Usage): Usage {
	const reasoningTokens = addOpt(a.reasoningTokens, b.reasoningTokens);
	const premiumRequests = addOpt(a.premiumRequests, b.premiumRequests);
	return {
		...b,
		input: a.input + b.input,
		output: a.output + b.output,
		cacheRead: a.cacheRead + b.cacheRead,
		cacheWrite: a.cacheWrite + b.cacheWrite,
		totalTokens: a.totalTokens + b.totalTokens,
		cost: {
			input: a.cost.input + b.cost.input,
			output: a.cost.output + b.cost.output,
			cacheRead: a.cost.cacheRead + b.cost.cacheRead,
			cacheWrite: a.cost.cacheWrite + b.cost.cacheWrite,
			total: a.cost.total + b.cost.total,
		},
		...(reasoningTokens !== undefined && { reasoningTokens }),
		...(premiumRequests !== undefined && { premiumRequests }),
		...(a.aiu && { aiu: { nano: a.aiu.nano + (b.aiu?.nano ?? 0) } }),
	};
}

function zeroUsage(): Usage {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

function buildThinkingLoopError(
	model: Model<Api>,
	detail: string,
	snapshot: AssistantMessage | undefined,
	firstDeltaAt: number | undefined,
): AssistantMessage {
	const now = Date.now();
	const duration = snapshot ? (snapshot.duration ?? now - snapshot.timestamp) : undefined;
	const ttft =
		snapshot?.ttft ??
		(snapshot && firstDeltaAt !== undefined ? Math.max(0, firstDeltaAt - snapshot.timestamp) : undefined);
	return {
		role: "assistant",
		content: [],
		api: model.api,
		provider: model.provider,
		model: model.id,
		usage: snapshot?.usage ? structuredClone(snapshot.usage) : zeroUsage(),
		stopReason: "error",
		errorMessage: `${THINKING_LOOP_ERROR_MARKER}: the model repeated near-identical content (${detail}). Treating as a stream stall and retrying.`,
		errorId: AIError.create(AIError.Flag.ThinkingLoop),
		...(snapshot?.responseId && { responseId: snapshot.responseId }),
		...(duration !== undefined && { duration }),
		...(ttft !== undefined && { ttft }),
		timestamp: snapshot?.timestamp ?? now,
	};
}

const exactZ = new Uint16Array(EXACT_MAX_UNIT + 1);

function detectExactSuffixCycle(text: string, base = 0): [string, number, number] | null {
	const totalLen = text.length;
	const n = totalLen - base;
	if (n < EXACT_SHORT_MIN_REPEATED_CHARS) return null;
	const maxUnit = Math.min(EXACT_MAX_UNIT, Math.floor(n / 3));
	const needleEnd = totalLen - EXACT_NEEDLE_LEN;
	const hit = text.indexOf(text.slice(needleEnd), Math.max(base, needleEnd - maxUnit));
	if (hit === -1 || hit > needleEnd - 2) return null;

	const last = totalLen - 1;
	let left = 0;
	let right = 0;
	for (let i = 1; i <= maxUnit; i++) {
		let zi = i <= right ? Math.min(right - i + 1, exactZ[i - left]) : 0;
		while (i + zi < n && text.charCodeAt(last - zi) === text.charCodeAt(last - i - zi)) zi++;
		exactZ[i] = zi;
		if (zi > 0 && i + zi - 1 > right) {
			left = i;
			right = i + zi - 1;
		}
	}
	for (let len = 2; len <= maxUnit; len++) {
		const count = 1 + Math.floor(exactZ[len] / len);
		if (count < (len <= EXACT_SHORT_MAX_UNIT ? 4 : 3)) continue;
		const unit = text.slice(-len);
		if (/\p{L}|\p{Extended_Pictographic}/u.test(unit)) {
			const minChars =
				len <= EXACT_SHORT_MAX_UNIT && !unit.includes("\n")
					? EXACT_SHORT_MIN_REPEATED_CHARS
					: EXACT_LONG_MIN_REPEATED_CHARS;
			if (len * count >= minChars) return [unit, count, len + exactZ[len]];
		} else if (!/^[\p{N}\s]*$/u.test(unit) && len * count >= EXACT_PUNCTUATION_MIN_REPEATED_CHARS) {
			return [unit, count, len + exactZ[len]];
		}
	}
	return null;
}

function isJsWs(s: string, idx: number): boolean {
	const c = s.charCodeAt(idx);
	if (c < 0x80) return c === 0x20 || c === 0x09 || c === 0x0a || c === 0x0b || c === 0x0c || c === 0x0d;
	return /\s/.test(s[idx]!);
}

/** Matches `/\n\s*\n/`. Returns `end: -1` when trailing `\n[non-nl ws]*` could still complete on the next delta. */
function findBlankLine(s: string, from: number): { start: number; end: number } | null {
	const len = s.length;
	let i = s.indexOf("\n", from);
	while (i !== -1) {
		let j = i + 1;
		let lastNl = -1;
		while (j < len && isJsWs(s, j)) {
			if (s.charCodeAt(j) === 0x0a) lastNl = j;
			j++;
		}
		if (lastNl !== -1) return { start: i, end: lastNl + 1 };
		if (j === len) return { start: i, end: -1 };
		i = s.indexOf("\n", j);
	}
	return null;
}

function pushWindowSet(window: Set<string>[], counts: Map<string, number>, items: Set<string>, limit: number): void {
	for (const item of items) counts.set(item, (counts.get(item) ?? 0) + 1);
	window.push(items);
	if (window.length <= limit) return;
	const dropped = window.shift()!;
	for (const item of dropped) {
		const next = counts.get(item)! - 1;
		if (next <= 0) counts.delete(item);
		else counts.set(item, next);
	}
}

function isStructuredSegment(segment: string): boolean {
	if (segment.includes('"')) {
		const masked = segment.replace(JSON_STRING_TAIL, '""').replace(JSON_STRING_LEAD, '""').replace(JSON_STRING, '""');
		let fields = 0;
		let fieldChars = 0;
		for (const match of masked.matchAll(JSON_FIELD)) {
			fields++;
			fieldChars += match[0].length;
		}
		if (fields >= JSON_MIN_FIELDS && fieldChars >= masked.trim().length * JSON_MIN_FIELD_SHARE) return true;
	}
	if (!segment.includes("|")) return false;
	const lines = segment.split("\n").filter(line => line.trim() !== "");
	if (lines.length < TABLE_MIN_LINES) return false;
	const tableRows = lines.filter(
		line => /^\s*\|/.test(line) && (line.match(/\|/g)?.length ?? 0) >= TABLE_ROW_MIN_PIPES,
	).length;
	return tableRows >= lines.length * TABLE_ROW_MIN_SHARE;
}

function tokenizeSegment(segment: string): { tokens: string[]; normLen: number } {
	const tokens: string[] = [];
	let normLen = 0;
	if (!NON_ASCII_RE.test(segment)) {
		const len = segment.length;
		let start = -1;
		let hasLetter = false;
		for (let i = 0; i <= len; i++) {
			const c = i < len ? segment.charCodeAt(i) : 0;
			const isLetter = (c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a);
			const isDigit = c >= 0x30 && c <= 0x39;
			if (isLetter || isDigit) {
				if (start === -1) start = i;
				if (isLetter) hasLetter = true;
			} else if (start !== -1) {
				if (hasLetter) {
					const tok = segment.slice(start, i).toLowerCase();
					tokens.push(tok);
					normLen += tok.length;
				}
				start = -1;
				hasLetter = false;
			}
		}
		return { tokens, normLen: tokens.length > 0 ? normLen + tokens.length - 1 : 0 };
	}
	for (const [token, unspaced] of segment.toLowerCase().matchAll(SEGMENT_TOKEN)) {
		if (unspaced) {
			const chars = Array.from(unspaced);
			if (chars.length === 1) {
				tokens.push(unspaced);
				normLen += unspaced.length;
			}
			for (let i = 1; i < chars.length; i++) {
				const bigram = chars[i - 1] + chars[i];
				tokens.push(bigram);
				normLen += bigram.length;
			}
		} else if (UNICODE_LETTER_RE.test(token)) {
			tokens.push(token);
			normLen += token.length;
		}
	}
	return { tokens, normLen: tokens.length > 0 ? normLen + tokens.length - 1 : 0 };
}

function trigramShingles(words: readonly string[]): Set<string> {
	if (words.length < 3) return new Set(words.length > 0 ? [words.join(" ")] : []);
	const shingles = new Set<string>();
	for (let i = 0; i + 3 <= words.length; i++) shingles.add(`${words[i]} ${words[i + 1]} ${words[i + 2]}`);
	return shingles;
}

/** Exact integer test for `intersection / union >= SEGMENT_SIMILARITY` (0.8 = 4/5 -> 9*i >= 4*(a+b)). */
function meetsSimilarityFloor(a: Set<string>, b: Set<string>): boolean {
	if (a.size === 0 || b.size === 0) return false;
	const [small, large] = a.size < b.size ? [a, b] : [b, a];
	const needed = Math.ceil((4 * (a.size + b.size)) / 9);
	if (small.size < needed) return false;
	let intersection = 0;
	let remaining = small.size;
	for (const x of small) {
		remaining--;
		if (large.has(x)) {
			if (++intersection >= needed) return true;
		} else if (intersection + remaining < needed) {
			return false;
		}
	}
	return intersection >= needed;
}
