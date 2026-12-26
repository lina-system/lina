/**
 * Tool output pruning utilities for compaction (cache-aware supersede + age passes).
 */

import type { ToolResultMessage } from "@lina-agent-runtime/ai";
import type { Tokenizer } from "../tokenizer";
import type { AgentMessage, AgentToolCall } from "../types";
import type { SessionEntry, SessionMessageEntry } from "./entries";
import { invalidateMessageCache } from "./message-cache";
import { type ConvertToLlm, defaultConvertToLlm, getMessageFromEntry } from "./messages";
import {
	collectToolCallsById,
	getToolResultMessage,
	isProtectedToolResult,
	isSkillReadToolResult,
	type ProtectedToolMatcher,
} from "./tool-protection";
import { isAlternateFormReadSelector, splitReadSelector } from "./utils";

export interface CacheLookbackConfig {
	cacheLookbackPositions?: number;
	convertToLlm?: ConvertToLlm;
}

export interface PruneConfig extends CacheLookbackConfig {
	protectTokens: number;
	minimumSavings: number;
	protectedTools: ProtectedToolMatcher[];
	supersedeKey?: SupersedeKeyFn;
	supersedeComplete?: SupersedeCompleteFn;
	pruneUseless?: boolean;
	// Entries before `firstKeptEntryId` are summarized away and never sent; mutating them only churns history.
	keepBoundaryId?: string;
	// Prompt-cache guard: skip mutating results whose suffix exceeds this so warm prefixes are not rewritten.
	cacheWarmSuffixTokens?: number;
}

export interface PruneResult {
	prunedCount: number;
	tokensSaved: number;
	undo(): void;
}

export type SupersedeKeyFn = (toolName: string, args: Record<string, unknown>) => string | undefined;
export type SupersedeCompleteFn = (message: ToolResultMessage) => boolean;

export interface SupersedePruneConfig extends CacheLookbackConfig {
	supersedeKey?: SupersedeKeyFn;
	supersedeComplete?: SupersedeCompleteFn;
	pruneUseless?: boolean;
	suffixTokenLimit?: number;
	// Cold-cache flush threshold: must exceed cache retention (Anthropic "long" = 1h) or it busts warm prefixes.
	idleFlushMs?: number;
	now?: number;
	// Entries before `firstKeptEntryId` are skipped in every path, including idle flush, to avoid history churn.
	keepBoundaryId?: string;
	protectedTools: ProtectedToolMatcher[];
}

export const DEFAULT_PRUNE_CONFIG: PruneConfig = {
	protectTokens: 40_000,
	minimumSavings: 20_000,
	protectedTools: ["skill", isSkillReadToolResult],
	pruneUseless: true,
};
export const SUPERSEDED_NOTICE = "[Superseded by a newer read of this file]";
export const USELESS_NOTICE = "[Uneventful result elided]";
// Below this floor, blanking to a placeholder (~8 tokens) saves nothing and churns the prompt cache.
export const MIN_PRUNE_TOKENS = 50;

const NOTHING_PRUNED: PruneResult = { prunedCount: 0, tokensSaved: 0, undo: () => {} };
const DEFAULT_SUFFIX_TOKEN_LIMIT = 8_000;
const DEFAULT_IDLE_FLUSH_MS = 30 * 60_000;
// Kept free for the next request's own input and unmodeled projection blocks.
const RESERVED_LOOKBACK_POSITIONS = 6;

function estimateSavings(tokens: number, notice: string): number {
	return Math.max(0, tokens - Math.ceil(notice.length / 4));
}

function resolveBoundaryIndex(entries: readonly SessionEntry[], keepBoundaryId: string | undefined): number {
	if (keepBoundaryId === undefined) return 0;
	for (let i = entries.length - 1; i >= 0; i--) {
		if (entries[i].id === keepBoundaryId) return i;
	}
	return 0;
}

class SentToolCalls {
	readonly #sent: Map<string, AgentToolCall>;
	#prefix: Map<string, AgentToolCall> | undefined;

	constructor(
		readonly entries: readonly SessionEntry[],
		readonly start: number,
	) {
		this.#sent = collectToolCallsById(entries, start);
	}

	get(id: string): AgentToolCall | undefined {
		const call = this.#sent.get(id);
		if (call !== undefined || this.start === 0) return call;
		this.#prefix ??= collectToolCallsById(this.entries, 0, this.start);
		return this.#prefix.get(id);
	}
}

interface Candidate {
	entry: SessionMessageEntry;
	message: ToolResultMessage;
	index: number;
	tokens: number;
	notice: string;
}

// Pruning mutates entries in place; `undo()` lets callers roll back memory if persistence fails.
function applyPrunes(candidates: Candidate[]): PruneResult {
	if (candidates.length === 0) return NOTHING_PRUNED;
	let tokensSaved = 0;
	const prunedAt = Date.now();
	const restores = candidates.map(({ message, tokens, notice }) => {
		tokensSaved += estimateSavings(tokens, notice);
		const { content, prunedAt: prev } = message;
		message.content = [{ type: "text", text: notice }];
		message.prunedAt = prunedAt;
		invalidateMessageCache(message as AgentMessage);
		return () => {
			message.content = content;
			message.prunedAt = prev;
			invalidateMessageCache(message as AgentMessage);
		};
	});
	return {
		prunedCount: candidates.length,
		tokensSaved,
		undo: () => {
			for (const restore of restores) restore();
		},
	};
}

// Oldest tool result whose rewrite still keeps the next request within the provider's cache lookback window.
function cacheLookbackFloor(
	entries: readonly SessionEntry[],
	start: number,
	lookback: number | undefined,
	convertToLlm: ConvertToLlm,
): number {
	if (lookback === undefined) return start;
	let positions = RESERVED_LOOKBACK_POSITIONS;
	let later: "tool_use" | "tool_result" | undefined;
	let runHoistsImages = false;
	let newerIsAssistant = false;
	let floor = entries.length;
	const add = (block: "tool_use" | "tool_result" | undefined) => {
		if (block === undefined || block !== later) positions++;
		later = block;
	};
	for (let i = entries.length - 1; i >= start; i--) {
		const message = getMessageFromEntry(entries[i]);
		const sent = message === undefined ? [] : convertToLlm([message]);
		for (let m = sent.length - 1; m >= 0; m--) {
			const llm = sent[m];
			if (llm.role === "toolResult") {
				if (later !== "tool_result") runHoistsImages = false;
				add("tool_result");
				if (llm.isError) {
					const images = llm.content.filter(b => b.type === "image").length;
					if (images > 0) {
						positions += runHoistsImages ? images : images + 1;
						runHoistsImages = true;
					}
				}
				newerIsAssistant = false;
			} else if (llm.role === "assistant") {
				// Converter pads consecutive assistant turns with a synthetic user turn and drops empty blocks/images.
				let pad = newerIsAssistant;
				for (let b = llm.content.length - 1; b >= 0; b--) {
					const block = llm.content[b];
					if (block.type === "image" || (block.type === "text" && !block.text.trim())) continue;
					if (pad) {
						add(undefined);
						pad = false;
					}
					add(block.type === "toolCall" ? "tool_use" : undefined);
					newerIsAssistant = true;
				}
			} else {
				const blocks = typeof llm.content === "string" ? (llm.content.trim() ? 1 : 0) : llm.content.length;
				for (let b = blocks; b > 0; b--) add(undefined);
				if (blocks > 0) newerIsAssistant = false;
			}
		}
		if (positions >= lookback) return floor;
		if (message?.role === "assistant") floor = i;
	}
	return start;
}

function collectSuperseded(
	entries: readonly SessionEntry[],
	start: number,
	tokenizer: Tokenizer,
	toolCalls: SentToolCalls,
	supersedeKey: SupersedeKeyFn,
	supersedeComplete: SupersedeCompleteFn | undefined,
	protectedTools: readonly ProtectedToolMatcher[],
): Candidate[] {
	const out: Candidate[] = [];
	const newerByKey = new Map<string, { success: boolean; complete: boolean }>();
	for (let i = entries.length - 1; i >= start; i--) {
		const entry = entries[i];
		const message = getToolResultMessage(entry);
		if (!message || message.prunedAt !== undefined) continue;
		const call = toolCalls.get(message.toolCallId);
		if (!call || isProtectedToolResult(message, call, protectedTools)) continue;
		const key = supersedeKey(call.name, call.arguments as Record<string, unknown>);
		if (key === undefined) continue;
		const sep = key.indexOf("\u0000");
		const same = newerByKey.get(key);
		const parent = sep >= 0 ? newerByKey.get(key.slice(0, sep)) : undefined;
		const superseded = message.isError
			? same !== undefined || parent?.success === true
			: same?.success === true || parent?.complete === true;
		const newer = same ?? { success: false, complete: false };
		if (!message.isError && !newer.success) {
			newer.success = true;
			newer.complete = supersedeComplete?.(message) ?? true;
		}
		newerByKey.set(key, newer);
		if (superseded) {
			out.push({
				entry: entry as SessionMessageEntry,
				message,
				index: i,
				tokens: tokenizer.countMessage(message as AgentMessage),
				notice: SUPERSEDED_NOTICE,
			});
		}
	}
	return out.reverse();
}

function collectUseless(
	entries: readonly SessionEntry[],
	start: number,
	tokenizer: Tokenizer,
	toolCalls: SentToolCalls,
	protectedTools: readonly ProtectedToolMatcher[],
	exclude: ReadonlySet<ToolResultMessage>,
): Candidate[] {
	const out: Candidate[] = [];
	for (let i = start; i < entries.length; i++) {
		const entry = entries[i];
		const message = getToolResultMessage(entry);
		if (
			message?.useless !== true ||
			message.prunedAt !== undefined ||
			message.isError === true ||
			exclude.has(message)
		)
			continue;
		if (isProtectedToolResult(message, toolCalls.get(message.toolCallId), protectedTools)) continue;
		const tokens = tokenizer.countMessage(message as AgentMessage);
		if (estimateSavings(tokens, USELESS_NOTICE) > 0) {
			out.push({ entry: entry as SessionMessageEntry, message, index: i, tokens, notice: USELESS_NOTICE });
		}
	}
	return out;
}

export function pruneSupersededToolResults(
	entries: readonly SessionEntry[],
	tokenizer: Tokenizer,
	config: SupersedePruneConfig,
): PruneResult {
	const start = resolveBoundaryIndex(entries, config.keepBoundaryId);
	const toolCalls = new SentToolCalls(entries, start);
	const candidates = config.supersedeKey
		? collectSuperseded(
				entries,
				start,
				tokenizer,
				toolCalls,
				config.supersedeKey,
				config.supersedeComplete,
				config.protectedTools,
			)
		: [];
	if (config.pruneUseless) {
		const exclude = new Set(candidates.map(c => c.message));
		candidates.push(...collectUseless(entries, start, tokenizer, toolCalls, config.protectedTools, exclude));
		candidates.sort((a, b) => a.index - b.index);
	}
	if (candidates.length === 0) return NOTHING_PRUNED;

	let lastTimestamp: number | undefined;
	for (let i = entries.length - 1; i >= 0; i--) {
		const entry = entries[i];
		if (entry.type !== "message") continue;
		if (typeof entry.message.timestamp === "number") lastTimestamp = entry.message.timestamp;
		break;
	}
	const idle =
		lastTimestamp !== undefined &&
		(config.now ?? Date.now()) - lastTimestamp >= (config.idleFlushMs ?? DEFAULT_IDLE_FLUSH_MS);
	if (idle) return applyPrunes(candidates);

	const suffixLimit = config.suffixTokenLimit ?? DEFAULT_SUFFIX_TOKEN_LIMIT;
	const floor = cacheLookbackFloor(
		entries,
		start,
		config.cacheLookbackPositions,
		config.convertToLlm ?? defaultConvertToLlm,
	);
	const toPrune: Candidate[] = [];
	let suffix = 0;
	let next = candidates.length - 1;
	for (let i = entries.length - 1; next >= 0 && suffix <= suffixLimit && i >= floor; i--) {
		while (next >= 0 && candidates[next].index === i) toPrune.push(candidates[next--]);
		const entry = entries[i];
		if (entry.type === "message") suffix += tokenizer.countMessage(entry.message as AgentMessage);
	}
	return applyPrunes(toPrune.reverse());
}

export function pruneToolOutputs(
	entries: readonly SessionEntry[],
	tokenizer: Tokenizer,
	config: PruneConfig = DEFAULT_PRUNE_CONFIG,
): PruneResult {
	const start = resolveBoundaryIndex(entries, config.keepBoundaryId);
	const toolCalls = new SentToolCalls(entries, start);
	const superseded = config.supersedeKey
		? new Set(
				collectSuperseded(
					entries,
					start,
					tokenizer,
					toolCalls,
					config.supersedeKey,
					config.supersedeComplete,
					config.protectedTools,
				).map(c => c.message),
			)
		: undefined;
	const useless =
		config.pruneUseless !== false
			? new Set(
					collectUseless(entries, start, tokenizer, toolCalls, config.protectedTools, superseded ?? new Set()).map(
						c => c.message,
					),
				)
			: undefined;
	const warmLimit = config.cacheWarmSuffixTokens;
	const floor =
		warmLimit === undefined
			? start
			: cacheLookbackFloor(
					entries,
					start,
					config.cacheLookbackPositions,
					config.convertToLlm ?? defaultConvertToLlm,
				);

	const candidates: Candidate[] = [];
	let accumulated = 0;
	let messageSuffix = 0;
	for (let i = entries.length - 1; i >= start; i--) {
		const entry = entries[i];
		const suffixAfter = messageSuffix;
		const message = getToolResultMessage(entry);
		if (!message) {
			if (warmLimit !== undefined && entry.type === "message")
				messageSuffix += tokenizer.countMessage(entry.message as AgentMessage);
			continue;
		}
		const tokens = tokenizer.countMessage(message as AgentMessage);
		messageSuffix += tokens;
		if (warmLimit !== undefined && (suffixAfter > warmLimit || i < floor)) break;
		const isSup = superseded?.has(message) ?? false;
		const isUse = useless?.has(message) ?? false;
		if (
			message.prunedAt === undefined &&
			(isSup ||
				isUse ||
				(accumulated >= config.protectTokens &&
					tokens >= MIN_PRUNE_TOKENS &&
					!isProtectedToolResult(message, toolCalls.get(message.toolCallId), config.protectedTools)))
		) {
			const notice = isSup ? SUPERSEDED_NOTICE : isUse ? USELESS_NOTICE : `[Output truncated - ${tokens} tokens]`;
			candidates.push({ entry: entry as SessionMessageEntry, message, index: i, tokens, notice });
		}
		accumulated += tokens;
	}
	const savings = candidates.reduce((sum, c) => sum + estimateSavings(c.tokens, c.notice), 0);
	return savings < config.minimumSavings ? NOTHING_PRUNED : applyPrunes(candidates);
}

export function readToolSupersedeKey(toolName: string, args: Record<string, unknown>): string | undefined {
	if (toolName !== "read") return undefined;
	const path = args.path;
	if (typeof path !== "string" || path.length === 0 || path.includes("://")) return undefined;
	const { path: base, sel } = splitReadSelector(path);
	if (sel === undefined) return base;
	return `${base}${isAlternateFormReadSelector(sel) ? "\u0001" : "\u0000"}${sel}`;
}
