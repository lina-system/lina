/**
 * Pure context compaction, handoff, and summarization logic.
 */

import {
	type AnthropicCompactionFiles,
	type Api,
	type ApiKey,
	type AssistantMessage,
	type Context,
	Effort,
	type FetchImpl,
	type Message,
	type MessageAttribution,
	type Model,
	type OneshotRetryOptions,
	type ProviderSessionState,
	type SimpleStreamOptions,
	type Tool,
	type Usage,
	withAuth,
} from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";
import {
	buildResponsesInput,
	calculateOpenAIUsageAccounting,
	resolveOpenAICompatPolicy,
} from "@lina-agent-runtime/ai/providers/openai-shared";
import { isSurvivingAssistant } from "@lina-agent-runtime/ai/providers/transform-messages";
import {
	stripOpenAIResponsesInternalMetadataForReplay,
	stripOpenAIResponsesOutputOnlyStatusesForReplay,
} from "@lina-agent-runtime/ai/utils";
import { joinTextContent } from "@lina-agent-runtime/ai/utils/text-content";
import { resolveCatalogPolicy } from "@lina-agent-runtime/catalog/compat/catalog-policy";
import { preferredDialect } from "@lina-agent-runtime/catalog/identity";
import { clampThinkingLevelForModel } from "@lina-agent-runtime/catalog/model-thinking";
import { calculateCost } from "@lina-agent-runtime/catalog/models";
import { isRecord, logger, prompt, withLoopPhase } from "@lina-agent-runtime/utils";
import { countContextOverrun } from "../output-budget";
import { type AgentTelemetry, instrumentedCompleteSimple } from "../telemetry";
import { ThinkingLevel } from "../thinking";
import { Tokenizer } from "../tokenizer";
import type { AgentMessage } from "../types";
import {
	buildAnthropicCompactionInstructions,
	findAnthropicCompactionCut,
	getPreservedAnthropicCompactionData,
	requestAnthropicNativeCompaction,
	shouldUseAnthropicNativeCompaction,
	withAnthropicCompactionPreserveData,
} from "./anthropic";
import {
	buildCompactionV2Request,
	getCompactionV2PreserveData,
	type ResponsesCompactionUsage,
	remoteCompactionPolicyModel,
	requestCompactionV2Streaming,
	shouldUseCompactionV2Streaming,
	storeCompactionV2PreserveData,
	V2_RETAINED_MESSAGE_TOKEN_BUDGET,
} from "./compaction-v2-streaming";
import type { CompactionEntry, SessionEntry } from "./entries";
import { NativeCompactionError } from "./errors";
import {
	type ConvertToLlm,
	createCompactionSummaryMessage,
	defaultConvertToLlm,
	getMessageFromEntry,
} from "./messages";
import {
	assertRemoteCompactionInputFits,
	buildOpenAiNativeHistory,
	degradeUnresolvedBlobHistoryItems,
	getPreservedOpenAiRemoteCompactionData,
	isOpenAiRemoteCompactionApi,
	requestOpenAiRemoteCompaction,
	requestRemoteCompaction,
	shouldUseOpenAiRemoteCompaction,
	trimRemoteCompactionInputToContextWindow,
	withOpenAiRemoteCompactionPreserveData,
} from "./openai";
import autoHandoffThresholdFocusPrompt from "./prompts/auto-handoff-threshold-focus.md" with { type: "text" };
import compactionShortSummaryPrompt from "./prompts/compaction-short-summary.md" with { type: "text" };
import compactionSummaryPrompt from "./prompts/compaction-summary.md" with { type: "text" };
import compactionTurnPrefixPrompt from "./prompts/compaction-turn-prefix.md" with { type: "text" };
import compactionUpdateSummaryPrompt from "./prompts/compaction-update-summary.md" with { type: "text" };
import handoffDocumentPrompt from "./prompts/handoff-document.md" with { type: "text" };
import {
	addSummaryFileOps,
	computeFileLists,
	createFileOps,
	escapeSummaryBoundaryTags,
	extractFileOpsFromMessage,
	type FileOperations,
	incompleteOutputError,
	SUMMARIZATION_SYSTEM_PROMPT,
	serializeConversationForSummary,
	upsertFileOperations,
} from "./utils";

export interface CompactionDetails {
	readFiles: string[];
	modifiedFiles: string[];
}

export interface CompactionResult<T = unknown> {
	summary: string;
	shortSummary?: string;
	firstKeptEntryId: string;
	tokensBefore: number;
	details?: T;
	preserveData?: Record<string, unknown>;
	providerReplayThroughEntryId?: string;
}

export interface CompactionSettings {
	enabled: boolean;
	strategy?: "context-full" | "handoff" | "shake" | "snapcompact" | "off";
	thresholdPercent?: number;
	thresholdTokens?: number;
	baseWindowTokens?: number;
	midTurnEnabled?: boolean;
	reserveTokens?: number;
	summaryMaxTokens?: number;
	keepRecentTokens: number;
	autoContinue?: boolean;
	remoteEnabled?: boolean;
	remoteEndpoint?: string;
	remoteStreamingV2Enabled?: boolean;
	v2RetainedMessageBudget?: number;
}

export const DEFAULT_RESERVE_TOKENS = 16384;
// Caps the default trigger on huge (e.g. 1M) windows so long cycles do not re-read unbounded prompt caches.
export const DEFAULT_THRESHOLD_CEILING_TOKENS = 690_000;
// Hysteresis band so maintenance counts as recovered only below 80% of threshold, avoiding immediate re-triggers.
export const COMPACTION_RECOVERY_BAND = 0.8;
// Hard cap on generated summaries because 15% of a 1M window would otherwise allow ~120k-token summaries.
export const MAX_SUMMARY_TOKENS = DEFAULT_RESERVE_TOKENS;

// `reserveTokens` stays omitted so unset (defaulted) vs explicit default stays distinguishable.
export const DEFAULT_COMPACTION_SETTINGS: CompactionSettings = {
	enabled: true,
	strategy: "context-full",
	thresholdPercent: -1,
	thresholdTokens: -1,
	midTurnEnabled: true,
	keepRecentTokens: 20000,
	autoContinue: true,
	remoteEnabled: true,
	remoteStreamingV2Enabled: true,
	v2RetainedMessageBudget: V2_RETAINED_MESSAGE_TOKEN_BUDGET,
};

const SUMMARIZATION_PROMPT = prompt.render(compactionSummaryPrompt);
const UPDATE_SUMMARIZATION_PROMPT = prompt.render(compactionUpdateSummaryPrompt);
const SHORT_SUMMARY_PROMPT = prompt.render(compactionShortSummaryPrompt);
const HANDOFF_DOCUMENT_PROMPT = prompt.render(handoffDocumentPrompt);
const TURN_PREFIX_SUMMARIZATION_PROMPT = prompt.render(compactionTurnPrefixPrompt);
export const AUTO_HANDOFF_THRESHOLD_FOCUS = prompt.render(autoHandoffThresholdFocusPrompt);

const DEFAULT_SUMMARY_INPUT_WINDOW = 200_000;
const MIN_SUMMARY_INPUT_TOKENS = 16_384;

function getOpenAiPreserve(preserveData: Record<string, unknown> | undefined) {
	return getCompactionV2PreserveData(preserveData) ?? getPreservedOpenAiRemoteCompactionData(preserveData);
}

export function shouldUseProviderNativeCompaction(
	model: Model,
	settings: Pick<CompactionSettings, "remoteEnabled" | "remoteStreamingV2Enabled">,
): boolean {
	if (settings.remoteEnabled === false) return false;
	return (
		shouldUseOpenAiRemoteCompaction(model) ||
		(settings.remoteStreamingV2Enabled !== false && shouldUseCompactionV2Streaming(model)) ||
		shouldUseAnthropicNativeCompaction(model)
	);
}

export function calculateContextTokens(
	usage: Pick<
		Usage,
		"input" | "output" | "cacheRead" | "cacheWrite" | "totalTokens" | "contextTokens" | "orchestration"
	>,
): number {
	if (usage.contextTokens !== undefined) return Math.max(0, usage.contextTokens);
	// Subtract orchestration-only tokens (subagent/routing overhead) so compaction
	// triggers reflect the model's live context rather than billed side-channel totals.
	const o = usage.orchestration;
	const orch = o ? (o.input ?? 0) + (o.output ?? 0) + (o.cacheRead ?? 0) : 0;
	const raw = usage.totalTokens || usage.input + usage.output + usage.cacheRead + usage.cacheWrite;
	return Math.max(0, raw - orch);
}

export function calculatePromptTokens(usage: Usage): number {
	if (usage.contextTokens !== undefined) return Math.max(0, usage.contextTokens);
	const promptTokens = usage.input + usage.cacheRead + usage.cacheWrite;
	return promptTokens > 0 ? promptTokens : calculateContextTokens(usage);
}

export function hasContextTokenUsage(usage: Usage): boolean {
	return (
		(usage.contextTokens ?? 0) > 0 ||
		usage.input + usage.cacheRead + usage.cacheWrite > 0 ||
		calculateContextTokens(usage) > usage.output
	);
}

// Aborted/errored turns lack valid occupancy reports, so skip them when locating the latest usage.
export function getLastAssistantUsage(entries: SessionEntry[]): Usage | undefined {
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i];
		if (entry.type !== "message" || entry.message.role !== "assistant") continue;
		const msg = entry.message as AssistantMessage;
		if (msg.stopReason !== "aborted" && msg.stopReason !== "error" && msg.usage) return msg.usage;
	}
	return undefined;
}

export function effectiveReserveTokens(contextWindow: number, settings: CompactionSettings): number {
	return Math.max(Math.floor(contextWindow * 0.15), settings.reserveTokens ?? DEFAULT_RESERVE_TOKENS);
}

// Recover a defaulted reserve that leaves no practical budget on small bundled windows.
export function resolveBudgetReserveTokens(contextWindow: number, settings: CompactionSettings): number {
	const reserve = effectiveReserveTokens(contextWindow, settings);
	const proportional = Math.max(1, Math.floor(contextWindow * 0.15));
	const defaultedImpossible = settings.reserveTokens === undefined && reserve >= contextWindow - proportional;
	return defaultedImpossible || reserve >= contextWindow ? proportional : reserve;
}

export function shouldCompact(contextTokens: number, contextWindow: number, settings: CompactionSettings): boolean {
	return (
		settings.enabled &&
		settings.strategy !== "off" &&
		contextWindow > 0 &&
		contextTokens > resolveThresholdTokens(contextWindow, settings)
	);
}

// Floor provider usage with a local estimate in case a request transform (e.g. compression) under-reports occupancy.
export function compactionContextTokens(providerContextTokens: number, storedConversationEstimate: number): number {
	return Math.max(0, providerContextTokens, storedConversationEstimate);
}

export function promptBudgetTokens(contextWindow: number, settings: CompactionSettings): number {
	return Math.max(0, Math.min(contextWindow - 1, contextWindow - resolveBudgetReserveTokens(contextWindow, settings)));
}

export function resolveThresholdTokens(contextWindow: number, settings: CompactionSettings): number {
	const fixed = settings.thresholdTokens;
	if (typeof fixed === "number" && Number.isFinite(fixed) && fixed > 0) {
		return fixed >= contextWindow
			? promptBudgetTokens(contextWindow, settings)
			: Math.min(contextWindow - 1, Math.max(1, fixed));
	}
	const base = settings.baseWindowTokens;
	const scaled = typeof base === "number" && Number.isFinite(base) && base > 0;
	if (scaled) contextWindow = Math.min(contextWindow, base);
	const pct = settings.thresholdPercent;
	if (typeof pct !== "number" || !Number.isFinite(pct) || pct <= 0) {
		const budget = promptBudgetTokens(contextWindow, settings);
		return scaled ? budget : Math.min(budget, DEFAULT_THRESHOLD_CEILING_TOKENS);
	}
	return Math.floor(contextWindow * (Math.min(99, Math.max(1, pct)) / 100));
}

const CUT_POINT_ROLES = new Set([
	"bashExecution",
	"hookMessage",
	"branchSummary",
	"compactionSummary",
	"user",
	"assistant",
]);

function findValidCutPoints(entries: SessionEntry[], startIndex: number, endIndex: number): number[] {
	const cuts: number[] = [];
	for (let i = startIndex; i < endIndex; i++) {
		const e = entries[i];
		if (
			(e.type === "message" && CUT_POINT_ROLES.has(e.message.role)) ||
			e.type === "branch_summary" ||
			(e.type === "custom_message" && !e.excludeFromContext)
		) {
			cuts.push(i);
		}
	}
	return cuts;
}

export function isTurnStartEntry(entry: SessionEntry): boolean {
	if (entry.type === "branch_summary" || (entry.type === "custom_message" && !entry.excludeFromContext)) return true;
	if (entry.type !== "message") return false;
	const role = entry.message.role as string;
	return role === "user" || role === "bashExecution";
}

export function findTurnStartIndex(entries: SessionEntry[], entryIndex: number, startIndex: number): number {
	for (let i = entryIndex; i >= startIndex; i--) {
		if (isTurnStartEntry(entries[i])) return i;
	}
	return -1;
}

export interface CutPointResult {
	firstKeptEntryIndex: number;
	turnStartIndex: number;
	isSplitTurn: boolean;
}

export function findCutPoint(
	entries: SessionEntry[],
	tokenizer: Tokenizer,
	startIndex: number,
	endIndex: number,
	keepRecentTokens: number,
): CutPointResult {
	const cutPoints = findValidCutPoints(entries, startIndex, endIndex);
	if (cutPoints.length === 0) return { firstKeptEntryIndex: startIndex, turnStartIndex: -1, isSplitTurn: false };
	let latestTurnIndex = -1;
	for (let i = entries.length - 1; i >= 0 && latestTurnIndex < 0; i--) {
		const message = getMessageFromEntry(entries[i]);
		if (message?.role === "assistant" && isSurvivingAssistant(message)) latestTurnIndex = i;
	}
	let accumulated = 0;
	let cutPointIndex = cutPoints.length - 1;
	let cutIndex = cutPoints[cutPointIndex];
	for (let i = endIndex - 1; i >= startIndex; i--) {
		const message = getMessageFromEntry(entries[i]);
		if (message) {
			accumulated += i === latestTurnIndex ? tokenizer.countLatestTurn(message) : tokenizer.countMessage(message);
		}
		if (i !== cutPoints[cutPointIndex]) continue;
		if (accumulated > keepRecentTokens) break;
		cutIndex = i;
		cutPointIndex--;
	}
	const isTurnStart = isTurnStartEntry(entries[cutIndex]);
	const turnStartIndex = isTurnStart ? -1 : findTurnStartIndex(entries, cutIndex, startIndex);
	// Include leading non-message entries (labels, model changes) back to the previous boundary.
	while (cutIndex > startIndex) {
		const prev = entries[cutIndex - 1];
		if (prev.type === "compaction" || prev.type === "reset_boundary" || getMessageFromEntry(prev)) break;
		cutIndex--;
	}
	return { firstKeptEntryIndex: cutIndex, turnStartIndex, isSplitTurn: !isTurnStart && turnStartIndex !== -1 };
}

function resolveCompactionEffort(model: Model, level: ThinkingLevel | undefined): Effort | undefined {
	if (level === ThinkingLevel.Off) return undefined;
	const requested: Effort = level === undefined || level === ThinkingLevel.Inherit ? Effort.High : level;
	return clampThinkingLevelForModel(model, requested);
}

function formatAdditionalContext(context: string[] | undefined): string {
	return context?.length
		? `<additional-context>\n${context.map(line => `- ${line}`).join("\n")}\n</additional-context>\n\n`
		: "";
}

function wrapSummaryPrompt(
	conversationText: string,
	instructions: string,
	extraContext?: string[],
	escapedPreviousSummary?: string,
): string {
	let text = `<conversation>\n${conversationText}\n</conversation>\n\n`;
	if (escapedPreviousSummary) text += `<previous-summary>\n${escapedPreviousSummary}\n</previous-summary>\n\n`;
	return `${text}${formatAdditionalContext(extraContext)}${instructions}`;
}

function createSummarizationError(prefix: string, response: AssistantMessage): Error {
	const text = `${prefix}: ${response.errorMessage || "Unknown error"}`;
	return response.errorStatus === undefined
		? new Error(text)
		: new AIError.ProviderHttpError(text, response.errorStatus);
}

export interface SummaryOptions {
	promptOverride?: string;
	extraContext?: string[];
	loadExtraContext?: () => Promise<string[] | undefined>;
	remoteEndpoint?: string;
	summaryMaxTokens?: number;
	remoteSystemPrompt?: string[];
	initiatorOverride?: MessageAttribution;
	metadata?: Record<string, unknown>;
	convertToLlm?: ConvertToLlm;
	buildProviderContext?: (
		summarized: AgentMessage[],
		retained: AgentMessage[],
		signal: AbortSignal | undefined,
		model: Model,
	) => Promise<Context>;
	isUserAuthored?: (message: AgentMessage) => boolean;
	telemetry?: AgentTelemetry;
	thinkingLevel?: ThinkingLevel;
	sessionId?: string;
	promptCacheKey?: string;
	remotePromptCacheKey?: string;
	providerSessionState?: Map<string, ProviderSessionState>;
	preferWebsockets?: boolean;
	tools?: Tool[];
	fetch?: FetchImpl;
	onPayload?: SimpleStreamOptions["onPayload"];
	completeImpl?: <TApi extends Api>(
		model: Model<TApi>,
		ctx: Context,
		options: SimpleStreamOptions,
	) => Promise<AssistantMessage>;
	onRemoteUsage?: (message: AssistantMessage) => void;
	oneshotRetry?: OneshotRetryOptions | false;
}

function summaryOneshotRetry(options: SummaryOptions | undefined): OneshotRetryOptions | undefined {
	return options?.oneshotRetry === false ? undefined : (options?.oneshotRetry ?? {});
}

function regularSummaryMaxTokens(model: Model, reserveTokens: number, configured: number | undefined): number {
	if (configured === undefined || !Number.isFinite(configured) || configured <= 0) {
		return Math.min(Math.floor(0.8 * reserveTokens), MAX_SUMMARY_TOKENS);
	}
	const requested = Math.floor(configured);
	return model.maxTokens && model.maxTokens > 0 ? Math.min(requested, model.maxTokens) : requested;
}

function minSummaryInputTokens(model: Model): number {
	const win = model.contextWindow && model.contextWindow > 0 ? model.contextWindow : DEFAULT_SUMMARY_INPUT_WINDOW;
	return Math.min(MIN_SUMMARY_INPUT_TOKENS, Math.max(1_024, Math.floor(win / 8)));
}

function summaryInputBudgetTokens(model: Model, maxTokens: number): number {
	const win = model.contextWindow && model.contextWindow > 0 ? model.contextWindow : DEFAULT_SUMMARY_INPUT_WINDOW;
	// 0.8 absorbs divergence between local and provider tokenizers on the rescue call.
	return Math.max(1, Math.floor(win * 0.8) - maxTokens);
}

function clampConversationToBudget(text: string, budgetTokens: number, tokens: number): string {
	if (tokens <= budgetTokens) return text;
	const keep = Math.max(1024, Math.floor((text.length * budgetTokens * 0.95) / tokens));
	return keep >= text.length
		? text
		: `${text.slice(0, keep)}\n\n[... ${text.length - keep} more characters truncated]`;
}

function completeSummaryPrompt(
	promptText: string,
	model: Model,
	maxTokens: number,
	apiKey: ApiKey,
	signal: AbortSignal | undefined,
	options: SummaryOptions | undefined,
	oneshotKind: string,
	disableReasoning = false,
): Promise<AssistantMessage> {
	return instrumentedCompleteSimple(
		model,
		{
			systemPrompt: [SUMMARIZATION_SYSTEM_PROMPT],
			messages: [{ role: "user", content: [{ type: "text", text: promptText }], timestamp: Date.now() }],
		},
		{
			maxTokens,
			signal,
			apiKey,
			...(disableReasoning
				? { disableReasoning: true }
				: { reasoning: resolveCompactionEffort(model, options?.thinkingLevel) }),
			initiatorOverride: options?.initiatorOverride,
			metadata: options?.metadata,
			fetch: options?.fetch,
			sessionId: options?.sessionId,
			promptCacheKey: options?.promptCacheKey,
			providerSessionState: options?.providerSessionState,
		},
		{
			telemetry: options?.telemetry,
			oneshotKind,
			completeImpl: options?.completeImpl,
			retry: summaryOneshotRetry(options),
		},
	);
}

async function requestRemoteSummary(
	endpoint: string,
	promptText: string,
	model: Model,
	maxTokens: number,
	apiKey: ApiKey,
	signal: AbortSignal | undefined,
	options: SummaryOptions,
): Promise<string> {
	const remote = await withAuth(
		apiKey,
		key =>
			requestRemoteCompaction(
				endpoint,
				{ systemPrompt: SUMMARIZATION_SYSTEM_PROMPT, prompt: promptText, maxTokens },
				signal,
				{ fetch: options.fetch, model, apiKey: key, onPayload: options.onPayload },
			),
		{ signal, missingKeyMessage: "Remote compaction credentials unavailable" },
	);
	return remote.summary;
}

function serializeForModel(messages: AgentMessage[], model: Model, convertToLlm?: ConvertToLlm): string {
	const llmMessages = (convertToLlm ?? defaultConvertToLlm)(messages);
	return serializeConversationForSummary(
		llmMessages,
		preferredDialect(model.id),
		resolveCatalogPolicy(model).classifierCotExtraction === true,
	);
}

export async function generateSummary(
	currentMessages: AgentMessage[],
	model: Model,
	reserveTokens: number,
	apiKey: ApiKey,
	signal?: AbortSignal,
	customInstructions?: string,
	previousSummary?: string,
	options?: SummaryOptions,
): Promise<string> {
	const maxTokens = regularSummaryMaxTokens(model, reserveTokens, options?.summaryMaxTokens);
	const llmMessages = (options?.convertToLlm ?? defaultConvertToLlm)(currentMessages);
	const dialect = preferredDialect(model.id);
	const dropThinking = resolveCatalogPolicy(model).classifierCotExtraction === true;
	const tokenizer = new Tokenizer(model);
	const catalogBudget = summaryInputBudgetTokens(model, maxTokens);
	let inputBudget = catalogBudget;
	let carriedSummary = previousSummary;
	let start = 0;
	let messageTokens: number[] | undefined;

	const nextWindow = (budgetTokens: number) => {
		if (start === 0 && inputBudget === catalogBudget) {
			const text = serializeConversationForSummary(llmMessages, dialect, dropThinking);
			const budget = tokenizer.checkTokenBudget(text, budgetTokens);
			if (budget.fits || llmMessages.length <= 1) return { text, budget, end: llmMessages.length };
		}
		messageTokens ??= [];
		let tokens = 0;
		let end = start;
		while (end < llmMessages.length) {
			const count = (messageTokens[end] ??= tokenizer.countTokens(
				serializeConversationForSummary([llmMessages[end]], dialect, dropThinking),
				"strict",
			));
			if (end > start && tokens + count > budgetTokens) break;
			tokens += count;
			end++;
		}
		for (;;) {
			const text = serializeConversationForSummary(llmMessages.slice(start, end), dialect, dropThinking);
			const budget = tokenizer.checkTokenBudget(text, budgetTokens);
			if (budget.fits || end <= start + 1) return { text, budget, end };
			end--;
		}
	};

	do {
		if (signal?.aborted) throw new AIError.AbortError("Summarization aborted", { cause: signal.reason });
		const escaped = carriedSummary && escapeSummaryBoundaryTags(carriedSummary);
		const carriedTokens = escaped ? tokenizer.countTokens(escaped, "strict") : 0;
		const budgetTokens = Math.max(1, inputBudget - carriedTokens);
		const { text, budget, end } = nextWindow(budgetTokens);
		const base = options?.promptOverride || (escaped ? UPDATE_SUMMARIZATION_PROMPT : SUMMARIZATION_PROMPT);
		const instructions = customInstructions ? `${base}\n\nAdditional focus: ${customInstructions}` : base;
		const promptText = wrapSummaryPrompt(
			budget.fits ? text : clampConversationToBudget(text, budgetTokens, budget.tokens),
			instructions,
			options?.extraContext,
			escaped,
		);
		try {
			if (options?.remoteEndpoint) {
				carriedSummary = await requestRemoteSummary(
					options.remoteEndpoint,
					promptText,
					model,
					maxTokens,
					apiKey,
					signal,
					options,
				);
			} else {
				const res = await completeSummaryPrompt(
					promptText,
					model,
					maxTokens,
					apiKey,
					signal,
					options,
					"compaction_summary",
				);
				if (res.stopReason === "aborted")
					throw new AIError.AbortError("Summarization aborted", { cause: signal?.reason });
				if (res.stopReason === "error") throw createSummarizationError("Summarization failed", res);
				if (res.stopReason === "length") throw new Error(incompleteOutputError("Summarization failed"));
				carriedSummary = joinTextContent(res.content);
			}
		} catch (error) {
			const sentTokens = budget.exact ? budget.tokens : tokenizer.countTokens(text, "strict");
			const sent = Math.min(budgetTokens, sentTokens);
			if (
				!AIError.is(AIError.classify(error), AIError.Flag.ContextOverflow) ||
				sent <= minSummaryInputTokens(model)
			) {
				throw error;
			}
			inputBudget = carriedTokens + Math.max(minSummaryInputTokens(model), Math.floor(sent / 2));
			continue;
		}
		start = end;
	} while (start < llmMessages.length);
	return carriedSummary ?? "";
}

export interface HandoffOptions {
	systemPrompt: string[];
	tools?: Tool[];
	customInstructions?: string;
	convertToLlm?: ConvertToLlm;
	initiatorOverride?: MessageAttribution;
	metadata?: Record<string, unknown>;
	telemetry?: AgentTelemetry;
	thinkingLevel?: ThinkingLevel;
}

export interface HandoffFromContextOptions {
	streamOptions: SimpleStreamOptions;
	completeImpl?: <TApi extends Api>(
		model: Model<TApi>,
		ctx: Context,
		options: SimpleStreamOptions,
	) => Promise<AssistantMessage>;
	telemetry?: AgentTelemetry;
	thinkingLevel?: ThinkingLevel;
}

export function renderHandoffPrompt(customInstructions?: string): string {
	return customInstructions
		? prompt.render(handoffDocumentPrompt, { additionalFocus: customInstructions })
		: HANDOFF_DOCUMENT_PROMPT;
}

export async function generateHandoffFromContext(
	context: Context,
	model: Model,
	options: HandoffFromContextOptions,
): Promise<string> {
	const overrun = countContextOverrun(context, model, new Tokenizer(model));
	if (overrun !== undefined) {
		throw new Error(
			`Handoff input does not fit ${model.provider}/${model.id}: at least ${overrun} prompt tokens ` +
				`leave no room for output in its ${model.contextWindow}-token window`,
		);
	}
	const reqOpts: SimpleStreamOptions = {
		...options.streamOptions,
		maxTokens: MAX_SUMMARY_TOKENS,
		reasoning: resolveCompactionEffort(model, options.thinkingLevel),
		toolChoice: "none",
	};
	const spanOpts = {
		telemetry: options.telemetry,
		oneshotKind: "handoff",
		completeImpl: options.completeImpl,
		retry: {},
	};
	let response = await instrumentedCompleteSimple(model, context, reqOpts, spanOpts);
	if (
		response.stopReason === "error" &&
		response.errorStatus === 400 &&
		/\btool_choice\b/i.test(response.errorMessage ?? "") &&
		/\bauto\b/i.test(response.errorMessage ?? "") &&
		/\bsupported\b/i.test(response.errorMessage ?? "")
	) {
		response = await instrumentedCompleteSimple(model, context, { ...reqOpts, toolChoice: "auto" }, spanOpts);
	}
	if (response.stopReason === "error") throw createSummarizationError("Handoff generation failed", response);
	if (response.stopReason === "length") throw new Error(incompleteOutputError("Handoff generation failed"));
	return joinTextContent(response.content);
}

export async function generateHandoff(
	messages: AgentMessage[],
	model: Model,
	apiKey: ApiKey,
	options: HandoffOptions,
	signal?: AbortSignal,
): Promise<string> {
	const llmMessages = (options.convertToLlm ?? defaultConvertToLlm)(messages);
	const requestMessages: Message[] = [
		...llmMessages,
		{
			role: "user",
			content: [{ type: "text", text: renderHandoffPrompt(options.customInstructions) }],
			attribution: "agent",
			timestamp: Date.now(),
		},
	];
	return generateHandoffFromContext(
		{ systemPrompt: options.systemPrompt, messages: requestMessages, tools: options.tools },
		model,
		{
			streamOptions: { apiKey, signal, initiatorOverride: options.initiatorOverride, metadata: options.metadata },
			telemetry: options.telemetry,
			thinkingLevel: options.thinkingLevel,
		},
	);
}

async function generateShortSummary(
	recentMessages: AgentMessage[],
	historySummary: string | undefined,
	model: Model,
	reserveTokens: number,
	apiKey: ApiKey,
	signal?: AbortSignal,
	options?: SummaryOptions,
): Promise<string | undefined> {
	const maxTokens = Math.min(512, Math.floor(0.2 * reserveTokens));
	const promptText = wrapSummaryPrompt(
		serializeForModel(recentMessages, model, options?.convertToLlm),
		SHORT_SUMMARY_PROMPT,
		options?.extraContext,
		historySummary && escapeSummaryBoundaryTags(historySummary),
	);
	let text: string | undefined;
	let error: string | undefined;
	let aborted = false;
	try {
		if (options?.remoteEndpoint) {
			text = await requestRemoteSummary(
				options.remoteEndpoint,
				promptText,
				model,
				maxTokens,
				apiKey,
				signal,
				options,
			);
		} else {
			const res = await completeSummaryPrompt(
				promptText,
				model,
				maxTokens,
				apiKey,
				signal,
				options,
				"compaction_short_summary",
				true,
			);
			if (res.stopReason === "aborted") aborted = true;
			else if (res.stopReason === "error") error = res.errorMessage || "Unknown error";
			else if (res.stopReason === "length") error = incompleteOutputError("Short summary failed");
			else text = res.content.flatMap(c => (c.type === "text" ? [c.text] : [])).join("\n");
		}
	} catch (err) {
		if (signal?.aborted) aborted = true;
		else error = err instanceof Error ? err.message : String(err);
	}
	if (aborted || signal?.aborted) throw new AIError.AbortError("Short summary aborted", { cause: signal?.reason });
	if (error !== undefined || !text?.trim()) {
		logger.warn("Compaction short summary skipped", {
			error: error ?? "empty answer",
			model: model.id,
			provider: model.provider,
		});
		return undefined;
	}
	return text;
}

export interface CompactionPreparation {
	firstKeptEntryId: string;
	messagesToSummarize: AgentMessage[];
	turnPrefixMessages: AgentMessage[];
	recentMessages: AgentMessage[];
	recentEntryIds?: string[];
	lastSummarizedEntryId?: string;
	isSplitTurn: boolean;
	tokensBefore: number;
	previousSummary?: string;
	previousSummaryTimestamp?: string;
	previousPreserveData?: Record<string, unknown>;
	fileOps: FileOperations;
	settings: CompactionSettings;
}

export function canReplayRemoteCompaction(
	preserveData: Record<string, unknown> | undefined,
	activeModel: Model,
): boolean {
	const remote = getOpenAiPreserve(preserveData);
	return !remote || (remote.provider === activeModel.provider && isOpenAiRemoteCompactionApi(activeModel.api));
}

export function canReplayRemoteCompactionFrom(compactor: Model, reader: Model): boolean {
	return (
		!isOpenAiRemoteCompactionApi(compactor.remoteCompaction?.api ?? compactor.api) ||
		(compactor.provider === reader.provider && isOpenAiRemoteCompactionApi(reader.api))
	);
}

export function remotePreserveReusable(
	preserveData: Record<string, unknown> | undefined,
	activeModel: Model,
	settings: CompactionSettings,
): boolean {
	const remote = getOpenAiPreserve(preserveData);
	if (!remote) return true;
	return (
		remote.provider === activeModel.provider &&
		isOpenAiRemoteCompactionApi(activeModel.api) &&
		shouldUseProviderNativeCompaction(activeModel, settings)
	);
}

export function findReadableCompactionIndex(
	pathEntries: SessionEntry[],
	settings: CompactionSettings,
	activeModel?: Model,
): number {
	for (let i = pathEntries.length - 1; i >= 0; i--) {
		const entry = pathEntries[i];
		if (entry.type !== "compaction") continue;
		if (activeModel && !remotePreserveReusable(entry.preserveData, activeModel, settings)) continue;
		return i;
	}
	return -1;
}

export function prepareCompaction(
	pathEntries: SessionEntry[],
	settings: CompactionSettings,
	activeModel?: Model,
	tokenizer: Tokenizer = new Tokenizer(activeModel),
): CompactionPreparation | undefined {
	return withLoopPhase("compaction.prepare", () => {
		const lastEntry = pathEntries[pathEntries.length - 1];
		if (
			lastEntry?.type === "compaction" &&
			!lastEntry.providerReplayThroughEntryId &&
			(!activeModel || remotePreserveReusable(lastEntry.preserveData, activeModel, settings))
		) {
			return undefined;
		}
		let prevCompactionIndex = findReadableCompactionIndex(pathEntries, settings, activeModel);
		let resetIndex = -1;
		for (let i = pathEntries.length - 1; i >= 0; i--) {
			if (pathEntries[i].type === "reset_boundary") {
				resetIndex = i;
				break;
			}
		}
		if (resetIndex > prevCompactionIndex) prevCompactionIndex = -1;
		const previousCompaction =
			prevCompactionIndex >= 0 ? (pathEntries[prevCompactionIndex] as CompactionEntry) : undefined;
		let boundaryStart = Math.max(prevCompactionIndex, resetIndex) + 1;
		if (previousCompaction) {
			if (getOpenAiPreserve(previousCompaction.preserveData)) {
				if (previousCompaction.providerReplayThroughEntryId) {
					const idx = pathEntries.findIndex(e => e.id === previousCompaction.providerReplayThroughEntryId);
					if (idx >= 0 && idx < prevCompactionIndex) boundaryStart = Math.max(idx, resetIndex) + 1;
				}
			} else {
				for (let i = 0; i < prevCompactionIndex; i++) {
					if (pathEntries[i].id === previousCompaction.firstKeptEntryId) {
						boundaryStart = i;
						break;
					}
				}
				if (previousCompaction.firstKeptEntryId === "" && previousCompaction.providerReplayThroughEntryId) {
					const idx = pathEntries.findIndex(e => e.id === previousCompaction.providerReplayThroughEntryId);
					if (idx >= 0 && idx < prevCompactionIndex) boundaryStart = idx + 1;
				}
			}
		}

		const compactionEntries: SessionEntry[] = [];
		const compactionMessages: AgentMessage[] = [];
		for (let i = boundaryStart; i < pathEntries.length; i++) {
			const message = getMessageFromEntry(pathEntries[i]);
			if (!message) continue;
			compactionEntries.push(pathEntries[i]);
			compactionMessages.push(message);
		}
		const postStart = Math.max(prevCompactionIndex, resetIndex) + 1;
		const lastUsage = getLastAssistantUsage(postStart > 0 ? pathEntries.slice(postStart) : pathEntries);
		const tokensBefore = lastUsage ? calculateContextTokens(lastUsage) : 0;
		let keepRecentTokens = settings.keepRecentTokens;
		if (activeModel?.contextWindow && activeModel.contextWindow > 0) {
			const win = activeModel.contextWindow;
			const recoveryBand = Math.floor(resolveThresholdTokens(win, settings) * COMPACTION_RECOVERY_BAND);
			const reserveFloor = Math.min(
				resolveBudgetReserveTokens(win, settings),
				settings.reserveTokens ?? DEFAULT_RESERVE_TOKENS,
			);
			const tailBudget = recoveryBand > reserveFloor ? recoveryBand - reserveFloor : Math.floor(recoveryBand / 2);
			keepRecentTokens = Math.min(keepRecentTokens, Math.max(1, tailBudget));
		}
		if (lastUsage) {
			const estimated = tokenizer.countMessages(compactionMessages);
			const ratio = estimated > 0 ? calculatePromptTokens(lastUsage) / estimated : 0;
			if (Number.isFinite(ratio) && ratio > 1) keepRecentTokens = Math.max(1, Math.floor(keepRecentTokens / ratio));
		}

		const cut = findCutPoint(compactionEntries, tokenizer, 0, compactionEntries.length, keepRecentTokens);
		const firstKeptEntryId = compactionEntries[cut.firstKeptEntryIndex]?.id;
		if (!firstKeptEntryId) return undefined;
		const historyEnd = cut.isSplitTurn ? cut.turnStartIndex : cut.firstKeptEntryIndex;
		const messagesToSummarize = compactionMessages.slice(0, historyEnd);
		const turnPrefixMessages = cut.isSplitTurn
			? compactionMessages.slice(cut.turnStartIndex, cut.firstKeptEntryIndex)
			: [];
		const recentMessages = compactionMessages.slice(cut.firstKeptEntryIndex);
		if (messagesToSummarize.length === 0 && turnPrefixMessages.length === 0) return undefined;

		const fileOps = createFileOps();
		if (previousCompaction && !previousCompaction.fromExtension && previousCompaction.details) {
			addSummaryFileOps(fileOps, previousCompaction.details as CompactionDetails);
		}
		for (const msg of messagesToSummarize) extractFileOpsFromMessage(msg, fileOps);
		for (const msg of turnPrefixMessages) extractFileOpsFromMessage(msg, fileOps);

		return {
			firstKeptEntryId,
			messagesToSummarize,
			turnPrefixMessages,
			recentMessages,
			recentEntryIds: compactionEntries.slice(cut.firstKeptEntryIndex).map(e => e.id),
			lastSummarizedEntryId: compactionEntries[cut.firstKeptEntryIndex - 1]?.id,
			isSplitTurn: cut.isSplitTurn,
			tokensBefore,
			previousSummary: previousCompaction?.summary,
			previousSummaryTimestamp: previousCompaction?.timestamp,
			previousPreserveData: previousCompaction?.preserveData,
			fileOps,
			settings,
		};
	});
}

function remoteCompactionUsageMessage(
	model: Model,
	usage: ResponsesCompactionUsage,
	startedAt: number,
): AssistantMessage {
	const target = remoteCompactionPolicyModel(model);
	const tokens = calculateOpenAIUsageAccounting({
		promptTokens: usage.inputTokens,
		outputTokens: usage.outputTokens,
		cachedTokens: usage.cachedInputTokens ?? 0,
		reasoningTokens: usage.reasoningOutputTokens ?? 0,
		cacheWriteOpenRouter: usage.cacheWriteTokens,
		cacheWriteDeepSeek: undefined,
		hasDeepSeekCacheHitAndMiss: false,
	});
	const billed: Usage = { ...tokens, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };
	billed.cost = calculateCost(model, billed);
	const now = Date.now();
	return {
		role: "assistant",
		content: [],
		api: target.api,
		provider: model.provider,
		model: target.id,
		usage: billed,
		stopReason: "stop",
		timestamp: now,
		duration: now - startedAt,
	};
}

function supportsImageDetailOriginal(model: Model): boolean {
	return (
		!!model.compat &&
		"supportsImageDetailOriginal" in model.compat &&
		model.compat.supportsImageDetailOriginal === true
	);
}

function buildResponsesCompactionInput(
	messages: Message[],
	model: Model<"openai-responses" | "azure-openai-responses" | "openai-codex-responses">,
	previousHistory: Array<Record<string, unknown>> | undefined,
): Array<Record<string, unknown>> {
	const input = buildResponsesInput({
		model,
		context: { messages },
		strictResponsesPairing: model.compat.strictResponsesPairing,
		supportsImageDetailOriginal: supportsImageDetailOriginal(model),
		nativeHistory: { replay: true, filterReasoning: false },
		includeThinkingSignatures: true,
		repairOrphanOutputs: true,
	});
	const items = input.map(item => {
		if (!isRecord(item)) throw new Error("OpenAI Responses compaction input contains a non-object item");
		return item;
	});
	const prev = previousHistory?.map(item => stripOpenAIResponsesInternalMetadataForReplay(item));
	return stripOpenAIResponsesOutputOnlyStatusesForReplay(prev ? [...prev, ...items] : items);
}

interface NativeFailure {
	error: unknown;
	transportRetried: boolean;
}

function pickNativeFailure(prev: NativeFailure | undefined, next: NativeFailure): NativeFailure {
	return prev && !AIError.is(AIError.classify(prev.error), AIError.Flag.AuthFailed) ? prev : next;
}

export async function compact(
	preparation: CompactionPreparation,
	model: Model,
	apiKey: ApiKey,
	customInstructions?: string,
	signal?: AbortSignal,
	options?: SummaryOptions,
): Promise<CompactionResult> {
	const {
		firstKeptEntryId,
		messagesToSummarize,
		turnPrefixMessages,
		recentMessages,
		recentEntryIds,
		lastSummarizedEntryId,
		isSplitTurn,
		tokensBefore,
		previousSummary,
		previousPreserveData,
		fileOps,
		settings,
	} = preparation;
	const reserveTokens = settings.reserveTokens ?? DEFAULT_RESERVE_TOKENS;
	const remoteEnabled = settings.remoteEnabled !== false;
	const summaryOptions: SummaryOptions = {
		...options,
		remoteEndpoint: remoteEnabled ? settings.remoteEndpoint : undefined,
		summaryMaxTokens: options?.summaryMaxTokens ?? settings.summaryMaxTokens,
		remotePromptCacheKey:
			options && Object.hasOwn(options, "remotePromptCacheKey")
				? options.remotePromptCacheKey
				: options?.promptCacheKey,
	};
	let extraContextLoaded = false;
	const ensureExtraContext = async (): Promise<void> => {
		if (extraContextLoaded || !options?.loadExtraContext) return;
		const loaded = await options.loadExtraContext();
		signal?.throwIfAborted();
		if (loaded?.length) summaryOptions.extraContext = [...(summaryOptions.extraContext ?? []), ...loaded];
		extraContextLoaded = true;
	};

	const previousNative = getOpenAiPreserve(previousPreserveData);
	const migrationMsg =
		remoteEnabled && previousSummary && !previousNative
			? createCompactionSummaryMessage(previousSummary, tokensBefore, new Date().toISOString())
			: undefined;
	let preserveData = withAnthropicCompactionPreserveData(
		withOpenAiRemoteCompactionPreserveData(previousPreserveData, undefined),
		undefined,
	);
	const remotePrefix: AgentMessage[] = [
		...(migrationMsg ? [migrationMsg] : []),
		...messagesToSummarize,
		...turnPrefixMessages,
	];
	const remoteWhole: AgentMessage[] = [...remotePrefix, ...recentMessages];
	const convertToLlm = summaryOptions.convertToLlm ?? defaultConvertToLlm;
	const canCompactBeforeTail = lastSummarizedEntryId !== undefined && recentMessages.length > 0;
	let usedRemote = false;
	let remoteReplayThroughEntryId: string | undefined;
	let nativeFailure: NativeFailure | undefined;

	const reportUsage = (usage: ResponsesCompactionUsage | undefined, startedAt: number) => {
		if (usage && summaryOptions.onRemoteUsage)
			summaryOptions.onRemoteUsage(remoteCompactionUsageMessage(model, usage, startedAt));
	};
	const sendWithPrefixFallback = async (sendWhole: () => Promise<void>, sendPrefix: () => Promise<boolean>) => {
		try {
			await sendWhole();
		} catch (err) {
			if (
				signal?.aborted ||
				!canCompactBeforeTail ||
				!AIError.is(AIError.classify(err), AIError.Flag.ContextOverflow)
			) {
				throw err;
			}
			logger.info("Remote compaction history overflows the context window; compacting before the kept tail", {
				model: model.id,
				provider: model.provider,
				keptMessages: recentMessages.length,
				error: err instanceof Error ? err.message : String(err),
			});
			if (!(await sendPrefix())) throw err;
			remoteReplayThroughEntryId = lastSummarizedEntryId;
		}
	};

	if (remoteEnabled && settings.remoteStreamingV2Enabled !== false && shouldUseCompactionV2Streaming(model)) {
		const prevV2 = getCompactionV2PreserveData(previousPreserveData);
		const prevHistory = prevV2?.provider === model.provider ? prevV2.replacementHistory : undefined;
		const isUserAuthored = summaryOptions.isUserAuthored ?? ((m: AgentMessage) => m.role === "user");
		const instructions = (summaryOptions.remoteSystemPrompt ?? [SUMMARIZATION_SYSTEM_PROMPT]).join("\n\n");
		const buildV2 = (includeTail: boolean) => {
			const messages = convertToLlm(includeTail ? remoteWhole : remotePrefix);
			const userMsgs = convertToLlm(
				[...messagesToSummarize, ...turnPrefixMessages, ...(includeTail ? recentMessages : [])].filter(
					isUserAuthored,
				),
			);
			const remoteHistory = degradeUnresolvedBlobHistoryItems(
				buildResponsesCompactionInput(messages, model, prevHistory),
			);
			const retainedUserItems: unknown[] = [...(prevHistory ?? [])];
			for (const msg of userMsgs) retainedUserItems.push(...buildResponsesCompactionInput([msg], model, undefined));
			return { remoteHistory, retainedUserItems };
		};
		const sendV2 = async (
			data: { remoteHistory: Array<Record<string, unknown>>; retainedUserItems: unknown[] },
			rewriteOutputs: boolean,
		) => {
			const tools = summaryOptions.tools
				? (await import("@lina-agent-runtime/ai/providers/openai-responses")).convertTools(
						summaryOptions.tools,
						model.compat.supportsStrictMode,
						model,
					)
				: undefined;
			const trimmed = trimRemoteCompactionInputToContextWindow(
				data.remoteHistory,
				new Tokenizer(model),
				model.contextWindow,
				instructions,
				tools,
				{ rewriteOutputs },
			);
			if (trimmed.rewrittenOutputs > 0) {
				logger.info("Rewrote trailing tool outputs before OpenAI V2 remote compaction", {
					model: model.id,
					provider: model.provider,
					rewrittenOutputs: trimmed.rewrittenOutputs,
					estimatedTokensBefore: trimmed.estimatedTokensBefore,
					estimatedTokensAfter: trimmed.estimatedTokensAfter,
					contextWindow: model.contextWindow,
				});
			}
			assertRemoteCompactionInputFits(trimmed, model);
			const policy = resolveOpenAICompatPolicy(model, {
				endpoint: "responses",
				reasoning: resolveCompactionEffort(model, summaryOptions.thinkingLevel),
			}).reasoning;
			const reasoning =
				policy.modelSupported &&
				!policy.disabled &&
				!policy.omitReasoningEffort &&
				policy.requestedEffort !== undefined
					? { effort: policy.wireEffort ?? policy.requestedEffort, summary: "auto" }
					: undefined;
			const req = buildCompactionV2Request(model, trimmed.input, instructions, {
				sessionId: summaryOptions.sessionId,
				promptCacheKey: summaryOptions.remotePromptCacheKey,
				retainedMessageBudget: settings.v2RetainedMessageBudget,
				retainedUserItems: data.retainedUserItems,
				tools,
				reasoning,
			});
			const startedAt = Date.now();
			const remote = await withAuth(
				apiKey,
				key =>
					requestCompactionV2Streaming(model, key, req, signal, {
						fetch: summaryOptions.fetch,
						providerSessionState: summaryOptions.providerSessionState,
						preferWebsockets: summaryOptions.preferWebsockets,
					}),
				{ signal },
			);
			reportUsage(remote.usage, startedAt);
			preserveData = { ...preserveData, ...storeCompactionV2PreserveData(remote, model) };
		};
		const whole = buildV2(true);
		if (whole.remoteHistory.length > 0) {
			try {
				await sendWithPrefixFallback(
					() => sendV2(whole, !canCompactBeforeTail),
					async () => {
						const prefix = buildV2(false);
						if (prefix.remoteHistory.length === 0) return false;
						await sendV2(prefix, true);
						return true;
					},
				);
				usedRemote = true;
			} catch (err) {
				if (signal?.aborted) throw err;
				nativeFailure = pickNativeFailure(nativeFailure, { error: err, transportRetried: true });
				logger.warn(
					shouldUseOpenAiRemoteCompaction(model)
						? "OpenAI V2 remote compaction failed, falling back to V1 remote compaction"
						: "OpenAI V2 remote compaction failed",
					{
						error: err instanceof Error ? err.message : String(err),
						model: model.id,
						provider: model.provider,
					},
				);
			}
		}
	}

	if (!usedRemote && remoteEnabled && shouldUseOpenAiRemoteCompaction(model)) {
		const prevV1 = getPreservedOpenAiRemoteCompactionData(previousPreserveData);
		const prevV2 = getCompactionV2PreserveData(previousPreserveData);
		const prevHistory =
			prevV1?.provider === model.provider
				? prevV1.replacementHistory
				: prevV2?.provider === model.provider
					? prevV2.replacementHistory
					: undefined;
		const origDetail = supportsImageDetailOriginal(model);
		const sendV1 = async (history: Array<Record<string, unknown>>, rewriteOutputs: boolean) => {
			const startedAt = Date.now();
			const { usage, ...remote } = await withAuth(
				apiKey,
				key =>
					requestOpenAiRemoteCompaction(
						model,
						key,
						history,
						summaryOptions.remoteSystemPrompt?.join("\n\n") ?? SUMMARIZATION_SYSTEM_PROMPT,
						signal,
						{
							fetch: summaryOptions.fetch,
							sessionId: summaryOptions.sessionId,
							promptCacheKey: summaryOptions.remotePromptCacheKey,
							providerSessionState: summaryOptions.providerSessionState,
							rewriteOutputs,
						},
					),
				{ signal },
			);
			reportUsage(usage, startedAt);
			preserveData = withOpenAiRemoteCompactionPreserveData(preserveData, remote);
		};
		const whole = buildOpenAiNativeHistory(convertToLlm(remoteWhole), model, prevHistory, origDetail);
		if (whole.length > 0) {
			try {
				await sendWithPrefixFallback(
					() => sendV1(whole, !canCompactBeforeTail),
					async () => {
						const prefix = buildOpenAiNativeHistory(convertToLlm(remotePrefix), model, prevHistory, origDetail);
						if (prefix.length === 0) return false;
						await sendV1(prefix, true);
						return true;
					},
				);
				usedRemote = true;
			} catch (err) {
				if (signal?.aborted) throw err;
				nativeFailure = pickNativeFailure(nativeFailure, { error: err, transportRetried: false });
				logger.warn("OpenAI remote compaction failed", {
					error: err instanceof Error ? err.message : String(err),
					model: model.id,
					provider: model.provider,
				});
			}
		}
	}

	let nativeSummary: string | undefined;
	let nativeFirstKeptEntryId = firstKeptEntryId;
	let nativeSignature: string | undefined;
	let nativeUsedTokens: number | undefined;
	let nativeRetainedFiles: AnthropicCompactionFiles[] | undefined;
	let nativeToolChanges: Record<string, unknown>[] | undefined;

	if (!usedRemote && remoteEnabled && shouldUseAnthropicNativeCompaction(model)) {
		const prevAnth = getPreservedAnthropicCompactionData(previousPreserveData);
		const firstReplayed = messagesToSummarize[0] ?? turnPrefixMessages[0] ?? recentMessages[0];
		const prevMsg = previousSummary
			? createCompactionSummaryMessage(
					previousSummary,
					tokensBefore,
					preparation.previousSummaryTimestamp ?? new Date().toISOString(),
					{
						historyRewriteAt: firstReplayed !== undefined ? firstReplayed.timestamp - 1 : undefined,
						providerPayload:
							prevAnth?.provider === model.provider
								? {
										type: "anthropicCompaction",
										provider: prevAnth.provider,
										content: prevAnth.content,
										...(prevAnth.signature ? { signature: prevAnth.signature } : {}),
										...(prevAnth.encryptedContent ? { encryptedContent: prevAnth.encryptedContent } : {}),
										...(prevAnth.filesText ? { filesText: prevAnth.filesText } : {}),
										...(prevAnth.retainedFiles ? { retainedFiles: prevAnth.retainedFiles } : {}),
										...(prevAnth.toolChanges ? { toolChanges: prevAnth.toolChanges } : {}),
										...(prevAnth.exactTail ? { exactTail: true as const } : {}),
									}
								: undefined,
					},
				)
			: undefined;
		const allMessages = [...messagesToSummarize, ...turnPrefixMessages, ...recentMessages];
		const origCut = messagesToSummarize.length + turnPrefixMessages.length;
		const nativeCut = findAnthropicCompactionCut(allMessages, origCut);
		const safeCut =
			nativeCut > origCut && nativeCut < allMessages.length && !recentEntryIds?.[nativeCut - origCut]
				? allMessages.length
				: nativeCut;
		nativeFirstKeptEntryId =
			safeCut === allMessages.length
				? ""
				: safeCut === origCut
					? firstKeptEntryId
					: (recentEntryIds?.[safeCut - origCut] ?? "");
		for (let i = origCut; i < safeCut; i++) extractFileOpsFromMessage(allMessages[i], fileOps);
		const summarized = [...(prevMsg ? [prevMsg] : []), ...allMessages.slice(0, safeCut)];
		const firstRetained = allMessages[safeCut];
		const filesDueBefore =
			firstRetained === undefined
				? undefined
				: firstRetained.role === "assistant"
					? firstRetained.timestamp
					: (allMessages.slice(0, safeCut).findLast(m => m.role !== "toolResult")?.timestamp ??
						Number.NEGATIVE_INFINITY);
		const prevPayload = prevMsg?.providerPayload;
		if (
			filesDueBefore !== undefined &&
			prevMsg &&
			prevPayload?.type === "anthropicCompaction" &&
			prevPayload.exactTail
		) {
			const carried = [
				...(prevPayload.retainedFiles ?? []),
				...(prevPayload.filesText ? [{ text: prevPayload.filesText, after: prevMsg.timestamp }] : []),
			].filter(f => f.after >= filesDueBefore);
			if (carried.length > 0) nativeRetainedFiles = carried;
		}
		await ensureExtraContext();
		try {
			const context = summaryOptions.buildProviderContext
				? await summaryOptions.buildProviderContext(summarized, allMessages.slice(safeCut), signal, model)
				: {
						systemPrompt: summaryOptions.remoteSystemPrompt ?? [],
						messages: convertToLlm(summarized),
						tools: summaryOptions.tools,
					};
			const remote = await requestAnthropicNativeCompaction(
				model,
				apiKey,
				{
					context,
					filesDueBefore,
					instructions: buildAnthropicCompactionInstructions(
						summaryOptions.promptOverride ?? SUMMARIZATION_PROMPT,
						customInstructions,
						formatAdditionalContext(summaryOptions.extraContext).trim() || undefined,
					),
					maxTokens: Math.min(Math.floor(0.8 * reserveTokens), MAX_SUMMARY_TOKENS),
					reasoning: resolveCompactionEffort(model, summaryOptions.thinkingLevel),
				},
				signal,
				{
					initiatorOverride: summaryOptions.initiatorOverride,
					metadata: summaryOptions.metadata,
					fetch: summaryOptions.fetch,
					sessionId: summaryOptions.sessionId,
					promptCacheKey: summaryOptions.promptCacheKey,
					providerSessionState: summaryOptions.providerSessionState,
					completeImpl: summaryOptions.completeImpl,
					telemetry: summaryOptions.telemetry,
					retry: summaryOneshotRetry(summaryOptions),
				},
			);
			nativeSummary = remote.content;
			nativeSignature = remote.signature;
			nativeToolChanges = remote.toolChanges;
			nativeUsedTokens = calculatePromptTokens(remote.usage);
			usedRemote = true;
		} catch (err) {
			if (signal?.aborted) throw err;
			nativeFailure = pickNativeFailure(nativeFailure, {
				error: err,
				transportRetried: model.api === "anthropic-messages",
			});
			logger.warn("Anthropic server-side compaction failed", {
				error: err instanceof Error ? err.message : String(err),
				model: model.id,
				provider: model.provider,
			});
		}
	}

	if (!usedRemote && nativeFailure && !summaryOptions.remoteEndpoint) {
		throw new NativeCompactionError(nativeFailure.error, nativeFailure.transportRetried);
	}
	if (!usedRemote) await ensureExtraContext();

	let summary: string;
	if (nativeSummary !== undefined) {
		summary = nativeSummary;
	} else if (usedRemote) {
		const used = getCompactionV2PreserveData(preserveData)?.usedTokens ?? 0;
		summary = `Remote compaction preserved provider-native history for this session.${used > 0 ? ` Compaction processed ${used} input tokens.` : ""}`;
	} else if (isSplitTurn && turnPrefixMessages.length > 0) {
		const splitAbort = new AbortController();
		const sSig = signal ? AbortSignal.any([signal, splitAbort.signal]) : splitAbort.signal;
		const reqs = [
			messagesToSummarize.length > 0 || previousSummary
				? generateSummary(
						messagesToSummarize,
						model,
						reserveTokens,
						apiKey,
						sSig,
						customInstructions,
						previousSummary,
						summaryOptions,
					)
				: Promise.resolve("No prior history."),
			generateTurnPrefixSummary(turnPrefixMessages, model, reserveTokens, apiKey, sSig, summaryOptions),
		] as const;
		const [historyResult, prefixResult] = await Promise.all(reqs).catch(async err => {
			splitAbort.abort(err);
			await Promise.allSettled(reqs);
			throw err;
		});
		summary = `${historyResult}\n\n---\n\n**Turn Context (split turn):**\n\n${prefixResult}`;
	} else if (messagesToSummarize.length > 0) {
		summary = await generateSummary(
			messagesToSummarize,
			model,
			reserveTokens,
			apiKey,
			signal,
			customInstructions,
			previousSummary,
			summaryOptions,
		);
	} else {
		summary = previousSummary || "No prior history.";
	}

	const shortSummary = usedRemote
		? "Remote compaction"
		: await generateShortSummary(recentMessages, summary, model, reserveTokens, apiKey, signal, summaryOptions);
	const { readFiles, modifiedFiles } = computeFileLists(fileOps);
	summary = upsertFileOperations(summary, readFiles, modifiedFiles, fileOps.read);
	if (nativeSummary !== undefined) {
		const filesText = upsertFileOperations("", readFiles, modifiedFiles, fileOps.read) || undefined;
		preserveData = withAnthropicCompactionPreserveData(preserveData, {
			provider: model.provider,
			content: nativeSummary,
			...(nativeSignature ? { signature: nativeSignature } : {}),
			...(nativeToolChanges ? { toolChanges: nativeToolChanges } : {}),
			...(filesText ? { filesText } : {}),
			...(nativeRetainedFiles ? { retainedFiles: nativeRetainedFiles } : {}),
			exactTail: true,
			model: model.id,
			usedTokens: nativeUsedTokens,
		});
	}
	if (!firstKeptEntryId) throw new Error("First kept entry has no ID - session may need migration");
	return {
		summary,
		...(shortSummary !== undefined ? { shortSummary } : {}),
		firstKeptEntryId: nativeSummary !== undefined ? nativeFirstKeptEntryId : firstKeptEntryId,
		tokensBefore,
		details: { readFiles, modifiedFiles } as CompactionDetails,
		preserveData,
		...(remoteReplayThroughEntryId ? { providerReplayThroughEntryId: remoteReplayThroughEntryId } : {}),
	};
}

async function generateTurnPrefixSummary(
	messages: AgentMessage[],
	model: Model,
	reserveTokens: number,
	apiKey: ApiKey,
	signal?: AbortSignal,
	options?: SummaryOptions,
): Promise<string> {
	const maxTokens = Math.min(Math.floor(0.5 * reserveTokens), MAX_SUMMARY_TOKENS);
	const promptText = wrapSummaryPrompt(
		serializeForModel(messages, model, options?.convertToLlm),
		TURN_PREFIX_SUMMARIZATION_PROMPT,
		options?.extraContext,
	);
	const res = await completeSummaryPrompt(
		promptText,
		model,
		maxTokens,
		apiKey,
		signal,
		options,
		"compaction_turn_prefix",
	);
	if (res.stopReason === "error") throw createSummarizationError("Turn prefix summarization failed", res);
	if (res.stopReason === "length") throw new Error(incompleteOutputError("Turn prefix summarization failed"));
	return joinTextContent(res.content);
}
