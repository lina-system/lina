import type { Api, AssistantMessage, Model } from "@lina-agent-runtime/ai";
import { renderDemotedThinking } from "@lina-agent-runtime/ai/dialect/demotion";
import {
	completionsDropsOwnThinking,
	getReasoningOpaqueReplay,
	isLiteLLMThinkingSignature,
} from "@lina-agent-runtime/ai/providers/openai-completions";
import {
	getNativeResponsesHistoryItems,
	getReplayableNativeResponsesHistoryItems,
	replaysNativeResponsesTurn,
} from "@lina-agent-runtime/ai/providers/openai-shared";
import {
	dropsForeignReasoningPayload,
	isSameModelTurn,
	shouldDropTruncatedThinkingOnlyAssistant,
} from "@lina-agent-runtime/ai/providers/transform-messages";
import {
	parseReasoningDetailsSignature,
	replaysSignedReasoningText,
} from "@lina-agent-runtime/ai/utils/reasoning-source";
import {
	type ImageTokenization,
	resolveImageTokenization,
} from "@lina-agent-runtime/catalog/compat/image-tokenization";
import {
	resolveThinkingReplayTokens,
	type ThinkingReplayTokens,
} from "@lina-agent-runtime/catalog/compat/thinking-replay";
import type { ModelTokenizer } from "@lina-agent-runtime/catalog/types";
import * as natives from "@lina-agent-runtime/natives";
import { isRecord, materializeString, stringifyJson } from "@lina-agent-runtime/utils";
import { LRUCache } from "@lina-agent-runtime/utils/lru";
import { isEstimateCacheable, messageEstimateVersion } from "./compaction/message-cache";
import { base64ImageSize, estimateImageTokens, type ImageDetail, type ImageSize } from "./image-tokens";
import type { AgentMessage } from "./types";

const testEnv = Bun.env.NODE_ENV === "test";
const FRAME_TOKEN_ESTIMATE = 1_568;
const NATIVE_CACHE_MAX_LENGTH = 16 * 1024;

const NATIVE_ENCODING: Record<ModelTokenizer, natives.Encoding> = {
	"claude-v3": natives.Encoding.ClaudeV3,
	"claude-v47": natives.Encoding.ClaudeV47,
	"claude-v5": natives.Encoding.ClaudeV5,
	"claude-v5-sonnet": natives.Encoding.ClaudeV5Sonnet,
	qwen3: natives.Encoding.Qwen3,
	"deepseek-v3": natives.Encoding.DeepSeekV3,
	"kimi-k2": natives.Encoding.KimiK2,
	glm5: natives.Encoding.Glm5,
	qwen2: natives.Encoding.Qwen2,
	minimax: natives.Encoding.MiniMax,
	llama4: natives.Encoding.Llama4,
	gemma3: natives.Encoding.Gemma3,
	gemma4: natives.Encoding.Gemma4,
	gemini4: natives.Encoding.Gemini4,
	cl100k: natives.Encoding.Cl100kBase,
	o200k: natives.Encoding.O200kBase,
};

type TokenizerModel = Pick<Model, "tokenizer"> & {
	api?: Api;
	provider?: string;
	id?: string;
	compat?: Model["compat"];
	compatConfig?: Model["compatConfig"];
	thinking?: Model["thinking"];
	reasoning?: boolean;
	requestModelId?: string;
};

interface ModelIdentity {
	api: Api;
	provider: string;
	id: string;
}

export interface TokenizerOptions {
	nativeHistoryReplay?: boolean;
}

export type TokenCountMode = "strict" | "approximate" | "upperbound";

export interface MessageCountOptions {
	excludeEncryptedReasoning?: boolean;
}

export interface TokenBudgetCheck {
	fits: boolean;
	tokens: number;
	exact: boolean;
}

type RebuiltThinkingTurns = "all-turns" | "tool-calls";

export function tokenizerEncodingForModel(model: Pick<Model, "tokenizer"> | null | undefined): natives.Encoding | null {
	return model?.tokenizer ? NATIVE_ENCODING[model.tokenizer] : null;
}

function modelIdentity(model: TokenizerModel | null | undefined): ModelIdentity | undefined {
	return model?.api && model.provider && model.id
		? { api: model.api, provider: model.provider, id: model.id }
		: undefined;
}

function filtersReasoning(model: TokenizerModel | null | undefined): boolean {
	const c = model?.compat;
	return c !== undefined && "filterReasoningHistory" in c && c.filterReasoningHistory === true;
}

// `buildParams` gates reconstruction on effort unseen here; non-reasoning models never reconstruct.
function rebuiltThinkingTurns(model: TokenizerModel | null | undefined): RebuiltThinkingTurns | null {
	const c = model?.compat;
	if (model?.reasoning !== true || !filtersReasoning(model) || !c) return null;
	if (!("allowsSyntheticReasoningContentForToolCalls" in c) || c.allowsSyntheticReasoningContentForToolCalls !== true)
		return null;
	if ("requiresReasoningContentForAllAssistantTurns" in c && c.requiresReasoningContentForAllAssistantTurns === true)
		return "all-turns";
	return "requiresReasoningContentForToolCalls" in c && c.requiresReasoningContentForToolCalls === true
		? "tool-calls"
		: null;
}

// Unknown request effort reserves summary tokens if either compat view can replay them.
function opaqueReplayPolicy(model: TokenizerModel | null | undefined): "none" | "optional" | "always" {
	const c = (model?.compat ?? model?.compatConfig) as
		| { reasoningOpaqueReplay?: boolean; whenThinking?: { reasoningOpaqueReplay?: boolean } }
		| undefined;
	if (!c) return "none";
	const t = model?.reasoning ? c.whenThinking : undefined;
	const base = c.reasoningOpaqueReplay === true;
	const whenT = t !== undefined && (t.reasoningOpaqueReplay ?? base);
	if (!base && !whenT) return "none";
	return base && (t === undefined || whenT) ? "always" : "optional";
}

export function reasoningReplayKey(model: TokenizerModel | null | undefined): string {
	const r = filtersReasoning(model) ? undefined : modelIdentity(model);
	return r ? `${r.api}\0${r.provider}\0${r.id}` : "";
}

function byteLength(text: string): number {
	return Buffer.byteLength(text, "utf-8");
}

function byteEstimate(text: string): number {
	return (Buffer.byteLength(text, "utf-8") + 3) >> 2;
}

function sumFragments(text: string | string[], fn: (t: string) => number): number {
	return Array.isArray(text) ? text.reduce((s, t) => s + fn(t), 0) : fn(text);
}

function isUnknownEncodingError(error: unknown): boolean {
	return (
		error instanceof Error &&
		(error.message.includes("does not match any variant of enum") || error.message.includes("unknown enum variant"))
	);
}

function countNativeFragment(
	text: string,
	encoding: natives.Encoding | null | undefined,
	cache: LRUCache<string, number>,
): number {
	if (text.length > NATIVE_CACHE_MAX_LENGTH) return natives.countTokens(text, encoding);
	const cached = cache.get(text);
	if (cached !== undefined) return cached;
	const tokens = natives.countTokens(text, encoding);
	// Detach string slices so small keys do not pin large source buffers.
	cache.set(materializeString(text), tokens);
	return tokens;
}

function countTokensNat(
	text: string | string[],
	encoding: natives.Encoding | null | undefined,
	mode: TokenCountMode,
	cache: LRUCache<string, number>,
): { tokens: number; exact: boolean } {
	try {
		let tokens: number;
		if (typeof text === "string") tokens = countNativeFragment(text, encoding, cache);
		else if (text.length > 0 && text.length < 16) {
			tokens = 0;
			for (const f of text) tokens += countNativeFragment(f, encoding, cache);
		} else tokens = natives.countTokens(text, encoding);
		return { tokens, exact: encoding !== natives.Encoding.Gemini4 };
	} catch (error) {
		if (!isUnknownEncodingError(error)) throw error;
		return { tokens: sumFragments(text, mode === "approximate" ? byteEstimate : byteLength), exact: false };
	}
}

// Immutable encoding per instance so cached counts can never straddle two encodings.
export class Tokenizer {
	readonly #encoding: natives.Encoding | null;
	readonly #imageRule: ImageTokenization | undefined;
	readonly frameBillingKey: string;
	readonly #reasoningReader: ModelIdentity | undefined;
	readonly #model: ModelIdentity | undefined;
	readonly #filtersReasoning: boolean;
	readonly #rebuiltTurns: RebuiltThinkingTurns | null;
	readonly #dropsCompletionsThinking: boolean;
	readonly #opaquePolicy: "none" | "optional" | "always";
	readonly #readsDeploymentSignatures: boolean;
	readonly reasoningReplayKey: string;
	readonly thinkingReplayTokens: ThinkingReplayTokens;
	readonly nativeHistoryReplay: boolean;
	readonly #counter: natives.MessageCounter;
	readonly #nativeCounts = new LRUCache<string, number>({
		max: 256,
		maxSize: 512 * 1024,
		sizeCalculation: (_t, s) => s.length * 2 + 64,
	});
	#estimates = new WeakMap<AgentMessage, { version: number; default?: number; floored?: number }>();

	constructor(model?: TokenizerModel | null, options?: TokenizerOptions) {
		this.#encoding = tokenizerEncodingForModel(model);
		this.#imageRule = model ? resolveImageTokenization(model) : undefined;
		this.frameBillingKey = this.#imageRule ? JSON.stringify(this.#imageRule) : "default";
		this.#filtersReasoning = filtersReasoning(model);
		this.#model = modelIdentity(model);
		this.#reasoningReader = this.#filtersReasoning ? undefined : this.#model;
		this.#rebuiltTurns = rebuiltThinkingTurns(model);
		this.#dropsCompletionsThinking = completionsDropsOwnThinking(model);
		this.#opaquePolicy = opaqueReplayPolicy(model);
		const compat = model?.compat;
		// Claude's own API and prefix-bound hosts retain another model's signature from their deployment.
		this.#readsDeploymentSignatures =
			model?.api === "anthropic-messages" &&
			((compat !== undefined && "officialEndpoint" in compat && compat.officialEndpoint) ||
				model.thinking?.prefixBinding === true);
		this.reasoningReplayKey = reasoningReplayKey(model);
		this.thinkingReplayTokens = resolveThinkingReplayTokens(model ?? {});
		this.nativeHistoryReplay = options?.nativeHistoryReplay ?? true;

		// Hooks capture only `imageRule` and `model` — never `this` — so MessageCounter cannot pin Tokenizer.
		const imageRule = this.#imageRule;
		const modelId = this.#model;
		const counterOpts: natives.MessageCounterOptions = {
			encoding: this.#encoding ?? undefined,
			estimate: testEnv,
			image: img => {
				if (isRecord(img) && img.type === "image" && typeof img.data === "string") {
					const detail = (img as { detail?: ImageDetail }).detail;
					return estimateImageTokens(base64ImageSize(img.data), detail, imageRule);
				}
				return 0;
			},
			frame: data => {
				const size = base64ImageSize(data);
				return size ? estimateImageTokens(size, undefined, imageRule) : FRAME_TOKEN_ESTIMATE;
			},
			demote: thinking => (modelId && thinking.trim() ? renderDemotedThinking(modelId.id, thinking) : undefined),
			keepsThinking: sig => isLiteLLMThinkingSignature(sig) || replaysSignedReasoningText(sig),
			json: value => stringifyJson(value) ?? "null",
		};
		try {
			this.#counter = new natives.MessageCounter(counterOpts);
		} catch (error) {
			if (!isUnknownEncodingError(error)) throw error;
			this.#counter = new natives.MessageCounter({ ...counterOpts, encoding: undefined, estimate: true });
		}
	}

	get encoding(): natives.Encoding | null {
		return this.#encoding;
	}

	countTokens(text: string | string[], mode: TokenCountMode = "approximate"): number {
		if (mode === "upperbound" && this.#encoding === natives.Encoding.Gemini4) return sumFragments(text, byteLength);
		if (testEnv && mode !== "strict") return sumFragments(text, mode === "upperbound" ? byteLength : byteEstimate);
		return countTokensNat(text, this.#encoding, mode, this.#nativeCounts).tokens;
	}

	checkTokenBudget(text: string | string[], budget: number): TokenBudgetCheck {
		const bound = sumFragments(text, byteLength);
		if (bound <= budget || this.#encoding === natives.Encoding.Gemini4)
			return { fits: bound <= budget, tokens: bound, exact: false };
		const res = countTokensNat(text, this.#encoding, "strict", this.#nativeCounts);
		return { fits: res.tokens <= budget, tokens: res.tokens, exact: res.exact };
	}

	countMessage(message: AgentMessage, options?: MessageCountOptions): number {
		const floored = options?.excludeEncryptedReasoning === true;
		if (!isEstimateCacheable(message)) return this.#measure(message, floored, false);
		const version = messageEstimateVersion(message);
		let entry = this.#estimates.get(message);
		if (!entry || entry.version !== version) {
			entry = { version };
			this.#estimates.set(message, entry);
		}
		const cached = floored ? entry.floored : entry.default;
		if (cached !== undefined) return cached;
		const count = this.#measure(message, floored, false);
		if (floored) entry.floored = count;
		else entry.default = count;
		return count;
	}

	countLatestTurn(message: AgentMessage, options?: MessageCountOptions): number {
		return this.#measure(message, options?.excludeEncryptedReasoning === true, true);
	}

	countMessages(messages: readonly AgentMessage[], options?: MessageCountOptions): number {
		let total = 0;
		for (const m of messages) total += this.countMessage(m, options);
		return total;
	}

	imageTokens(size: ImageSize | null | undefined, detail?: ImageDetail): number {
		return estimateImageTokens(size, detail, this.#imageRule);
	}

	replayedReasoningTokens(messages: readonly AgentMessage[]): number {
		let total = 0;
		for (const m of messages) {
			if (m.role !== "assistant") continue;
			const replayed = this.#replayedReasoning(m);
			total +=
				replayed === null
					? this.countMessage(m) - this.countMessage(m, { excludeEncryptedReasoning: true })
					: (replayed ?? 0);
		}
		return total;
	}

	#measure(message: AgentMessage, floored: boolean, latestTurn: boolean): number {
		if (message.role !== "assistant") return this.#counter.count(message);
		const plan = this.#replayPlan(message, floored, latestTurn);
		if (!message.content.some(b => b.type === "thinking" && b.thinkingSignature?.includes("reasoningOpaque"))) {
			return this.#counter.count(message, plan);
		}
		const invalidStop = message.stopReason === "aborted" || message.stopReason === "error";
		const keepsLatest = latestTurn && message.api === "anthropic-messages";
		const abandoned =
			!keepsLatest &&
			!invalidStop &&
			message.stopReason !== "toolUse" &&
			message.content.some(b => b.type === "toolCall");
		const replaysOpaque =
			(this.#opaquePolicy === "always" || (!floored && this.#opaquePolicy === "optional")) &&
			!abandoned &&
			!shouldDropTruncatedThinkingOnlyAssistant(message);
		const opaque = replaysOpaque ? getReasoningOpaqueReplay(message, this.#reasoningReader, true) : undefined;
		const extra = opaque?.text ? this.countTokens(opaque.text) : 0;
		const content: AssistantMessage["content"] = [];
		for (const b of message.content) {
			if (b.type !== "thinking") {
				content.push(b);
				continue;
			}
			const sig = parseReasoningDetailsSignature(b.thinkingSignature);
			if (opaque && (b.thinkingSignature === "reasoning_text" || sig?.field === "reasoning_text")) {
				if (sig?.reasoningDetails) {
					content.push({
						...b,
						thinking: "",
						thinkingSignature: JSON.stringify({
							reasoningDetails: sig.reasoningDetails,
							...(sig.field ? { field: sig.field } : {}),
						}),
					});
				}
				continue;
			}
			if (sig?.reasoningOpaque !== undefined) {
				content.push({
					...b,
					thinkingSignature: sig.reasoningDetails
						? JSON.stringify({
								reasoningDetails: sig.reasoningDetails,
								...(sig.field ? { field: sig.field } : {}),
							})
						: undefined,
				});
				continue;
			}
			content.push(b);
		}
		const adjusted: AssistantMessage = { ...message, content };
		return extra + this.#counter.count(adjusted, plan);
	}

	#replayPlan(message: AssistantMessage, floored: boolean, latestTurn: boolean): natives.ReplayPlan {
		const replayed = this.#replayedReasoning(message);
		const replaysPayload = typeof replayed === "number";
		const sigPriced = this.thinkingReplayTokens === "signature";
		const reader = this.#reasoningReader;
		const chargesPayload =
			!floored && sigPriced && (reader === undefined || !dropsForeignReasoningPayload(message, reader));
		const nativeReplay =
			reader !== undefined &&
			message.api === reader.api &&
			message.provider === reader.provider &&
			(message.model === reader.id || this.#readsDeploymentSignatures);
		return {
			thinking: this.#thinkingReplay(message),
			signatures: chargesPayload && !replaysPayload,
			redacted: chargesPayload,
			serverTools: !floored,
			reasoningTokens: replaysPayload ? replayed : 0,
			outputFloor:
				!floored && !sigPriced && nativeReplay
					? message.usage.output - (message.elidedOutputTokens ?? 0)
					: undefined,
			keepsAbandonedSignatures: latestTurn && message.api === "anthropic-messages",
		};
	}

	#thinkingReplay(message: AssistantMessage): natives.ThinkingReplay {
		if (this.#filtersReasoning && this.#model) {
			if (!isSameModelTurn(message, this.#model)) return natives.ThinkingReplay.Demoted;
			const t = this.#rebuiltTurns;
			const rebuilt =
				t !== null &&
				message.stopReason !== "error" &&
				(t === "all-turns" || message.content.some(b => b.type === "toolCall")) &&
				message.content.some(b => b.type === "text" || b.type === "toolCall");
			return rebuilt ? natives.ThinkingReplay.Text : natives.ThinkingReplay.Dropped;
		}
		if (this.#dropsCompletionsThinking && this.#reasoningReader && isSameModelTurn(message, this.#reasoningReader)) {
			return natives.ThinkingReplay.SignatureGated;
		}
		return natives.ThinkingReplay.Native;
	}

	#replayedReasoning(message: AssistantMessage): number | null | undefined {
		if (!getNativeResponsesHistoryItems(message, this.#reasoningReader)) return undefined;
		const replay = getReplayableNativeResponsesHistoryItems(message, this.#reasoningReader);
		if (!replay || !replaysNativeResponsesTurn(replay, this.nativeHistoryReplay)) return 0;
		if (!replay.some(i => i.type === "reasoning") || shouldDropTruncatedThinkingOnlyAssistant(message)) return 0;
		return message.usage?.reasoningTokens ?? null;
	}

	countsAlike(model: TokenizerModel | null | undefined, options?: TokenizerOptions): boolean {
		const img = model ? resolveImageTokenization(model) : undefined;
		return (
			tokenizerEncodingForModel(model) === this.#encoding &&
			(img ? JSON.stringify(img) : "default") === this.frameBillingKey &&
			reasoningReplayKey(model) === this.reasoningReplayKey &&
			filtersReasoning(model) === this.#filtersReasoning &&
			rebuiltThinkingTurns(model) === this.#rebuiltTurns &&
			resolveThinkingReplayTokens(model ?? {}) === this.thinkingReplayTokens &&
			completionsDropsOwnThinking(model) === this.#dropsCompletionsThinking &&
			opaqueReplayPolicy(model) === this.#opaquePolicy &&
			(options?.nativeHistoryReplay ?? true) === this.nativeHistoryReplay
		);
	}
}
