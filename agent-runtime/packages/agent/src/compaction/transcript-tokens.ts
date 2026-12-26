/**
 * Provider-anchored transcript token accounting: reuse the newest trustworthy
 * assistant `usage` report and tokenize only the tail appended after it.
 */

import type { AssistantMessage, Message, ToolCall } from "@lina-agent-runtime/ai";
import { isCursorExecResolved } from "@lina-agent-runtime/ai/utils/block-symbols";
import type { MessageCountOptions, Tokenizer } from "../tokenizer";
import type { AgentMessage } from "../types";
import { calculateContextTokens, hasContextTokenUsage } from "./compaction";

export interface TranscriptUsageAnchor {
	index: number;
	message: AssistantMessage;
	tokens: number;
}

export interface TranscriptUsageAnchorOptions {
	skipPrunedAnchors?: boolean;
}

export interface TranscriptTokenOptions {
	anchorFromIndex?: number;
	skipPrunedAnchors?: boolean;
	countFromIndex?: number;
	excludeEncryptedReasoning?: boolean;
}

// Single home for anchor trust rules so stale-usage checks cannot drift across walkers.
export function isTranscriptUsageAnchor(message: AgentMessage): message is AssistantMessage {
	if (message.role !== "assistant") return false;
	const a = message as AssistantMessage;
	return (
		a.stopReason !== "aborted" && a.stopReason !== "error" && a.usage !== undefined && hasContextTokenUsage(a.usage)
	);
}

// Cursor runs exec-channel tools server-side within the turn, so its anchor already covers those resolved results.
export function usageTailStart(messages: readonly AgentMessage[], anchorIndex: number): number {
	const anchor = messages[anchorIndex];
	let index = anchorIndex + 1;
	if (anchor?.role !== "assistant" || anchor.api !== "cursor-agent") return index;
	const calls = new Map<string, ToolCall>();
	for (const block of anchor.content) if (block.type === "toolCall") calls.set(block.id, block);
	if (calls.size === 0) return index;
	const completedAt = anchor.completedAt;
	for (; index < messages.length; index++) {
		const message = messages[index];
		if (message.role !== "toolResult") break;
		const call = calls.get(message.toolCallId);
		if (!call || (!isCursorExecResolved(call) && !(completedAt !== undefined && message.timestamp <= completedAt))) {
			break;
		}
	}
	return index;
}

export function findTranscriptUsageAnchor(
	messages: readonly AgentMessage[],
	fromIndex = 0,
	options?: TranscriptUsageAnchorOptions,
): TranscriptUsageAnchor | undefined {
	let rewriteAt = Number.NEGATIVE_INFINITY;
	if (options?.skipPrunedAnchors === true) {
		for (const m of messages) {
			if (m.role === "toolResult" && m.prunedAt !== undefined) rewriteAt = Math.max(rewriteAt, m.prunedAt);
		}
	}
	for (let i = messages.length - 1; i >= fromIndex; i--) {
		const m = messages[i];
		if (isTranscriptUsageAnchor(m) && m.timestamp > rewriteAt) {
			return { index: i, message: m, tokens: calculateContextTokens(m.usage) };
		}
	}
	return undefined;
}

// Request contexts lack a compaction index, so staleness comes from rewrite timestamps (`historyRewriteAt`/`prunedAt`).
export function findRequestUsageAnchor(messages: readonly Message[]): TranscriptUsageAnchor | undefined {
	let rewriteAt = Number.NEGATIVE_INFINITY;
	let anchorIndex = -1;
	let anchor: AssistantMessage | undefined;
	for (let i = 0; i < messages.length; i++) {
		const m = messages[i];
		if (m.role === "user" && m.historyRewriteAt !== undefined) {
			rewriteAt = Math.max(rewriteAt, m.historyRewriteAt, m.timestamp);
		} else if (m.role === "toolResult" && m.prunedAt !== undefined) {
			rewriteAt = Math.max(rewriteAt, m.prunedAt);
		} else if (isTranscriptUsageAnchor(m) && m.timestamp > rewriteAt) {
			anchorIndex = i;
			anchor = m;
		}
	}
	return anchor && { index: anchorIndex, message: anchor, tokens: calculateContextTokens(anchor.usage) };
}

export function estimateTranscriptTokens(
	messages: readonly AgentMessage[],
	tokenizer: Tokenizer,
	options?: TranscriptTokenOptions,
): number {
	const countOpts: MessageCountOptions | undefined =
		options?.excludeEncryptedReasoning === true ? { excludeEncryptedReasoning: true } : undefined;
	const anchor = findTranscriptUsageAnchor(messages, options?.anchorFromIndex ?? 0, {
		skipPrunedAnchors: options?.skipPrunedAnchors,
	});
	let total = anchor?.tokens ?? 0;
	const tailStart = anchor ? usageTailStart(messages, anchor.index) : (options?.countFromIndex ?? 0);
	for (let i = tailStart; i < messages.length; i++) total += tokenizer.countMessage(messages[i], countOpts);
	return total;
}
