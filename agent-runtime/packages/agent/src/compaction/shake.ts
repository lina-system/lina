/**
 * Pure surgical context reduction ("shake"): locates heavy tool results and
 * fenced/XML blocks and replaces them in place with placeholders.
 */

import type { TextContent, ToolResultMessage } from "@lina-agent-runtime/ai";
import type { Tokenizer } from "../tokenizer";
import type { AgentMessage } from "../types";
import type { CustomMessageEntry, SessionEntry, SessionMessageEntry } from "./entries";
import { invalidateMessageCache } from "./message-cache";
import {
	collectToolCallsById,
	getToolResultMessage,
	isArtifactRecoveryToolResult,
	isProtectedToolResult,
	isSkillReadToolResult,
	type ProtectedToolMatcher,
} from "./tool-protection";

export interface ShakeConfig {
	protectTokens: number;
	minSavings: number;
	protectedTools: ProtectedToolMatcher[];
	fenceMinTokens: number;
	keepBoundaryId?: string;
}

export const DEFAULT_SHAKE_CONFIG: ShakeConfig = {
	protectTokens: 16_000,
	minSavings: 4_000,
	protectedTools: ["skill", isSkillReadToolResult, isArtifactRecoveryToolResult],
	fenceMinTokens: 400,
};

export const AGGRESSIVE_SHAKE_CONFIG: ShakeConfig = {
	protectTokens: 4_000,
	minSavings: 0,
	protectedTools: ["skill", isSkillReadToolResult],
	fenceMinTokens: 400,
};

// Rescue must elide the newest oversized result even inside the recent-tail window (#7776).
export const RESCUE_SHAKE_CONFIG: ShakeConfig = {
	...AGGRESSIVE_SHAKE_CONFIG,
	protectTokens: 0,
	protectedTools: [...AGGRESSIVE_SHAKE_CONFIG.protectedTools, isArtifactRecoveryToolResult],
};

// Placeholder cost floors tool-result regions and feeds the savings gate.
const PLACEHOLDER_TOKEN_ESTIMATE = 16;
const OPENING_XML = /^<([a-z_-]+)(?:\s+[^>]*)?>$/;
const CLOSING_XML = /^<\/([a-z_-]+)>$/;

export interface ToolResultShakeRegion {
	kind: "toolResult";
	entry: SessionMessageEntry;
	tokens: number;
	originalText: string;
	label: string;
}

export interface BlockShakeRegion {
	kind: "block";
	entry: SessionMessageEntry | CustomMessageEntry;
	blockIndex: number;
	start: number;
	end: number;
	tokens: number;
	originalText: string;
	label: string;
}

export type ShakeRegion = ToolResultShakeRegion | BlockShakeRegion;

function entryTokens(entry: SessionEntry, tokenizer: Tokenizer): number {
	if (entry.type === "message") return tokenizer.countMessage(entry.message);
	if (entry.type !== "custom_message") return 0;
	if (typeof entry.content === "string") return entry.content ? tokenizer.countTokens(entry.content) : 0;
	const texts = entry.content.flatMap(b => (b.type === "text" ? [b.text] : []));
	return texts.length ? tokenizer.countTokens(texts) : 0;
}

function scanBlockRanges(text: string): Array<{ start: number; end: number }> {
	const ranges: Array<{ start: number; end: number }> = [];
	const tagStack: string[] = [];
	let fenceStart = -1;
	let xmlStart = -1;
	let lineStart = 0;

	for (let i = 0; i <= text.length; i++) {
		if (i !== text.length && text[i] !== "\n") continue;
		const line = text.slice(lineStart, i);
		const trimmed = line.trimStart();
		if (trimmed.startsWith("```") || trimmed.startsWith("~~~")) {
			if (fenceStart < 0) fenceStart = lineStart;
			else {
				ranges.push({ start: fenceStart, end: i });
				fenceStart = -1;
			}
		} else if (fenceStart < 0) {
			const open = line.length === trimmed.length ? OPENING_XML.exec(trimmed) : null;
			if (open) {
				if (tagStack.length === 0) xmlStart = lineStart;
				tagStack.push(open[1]);
			} else {
				const close = CLOSING_XML.exec(trimmed);
				if (close && tagStack.at(-1) === close[1]) {
					tagStack.pop();
					if (tagStack.length === 0 && xmlStart >= 0) {
						ranges.push({ start: xmlStart, end: i });
						xmlStart = -1;
					}
				}
			}
		}
		lineStart = i + 1;
	}
	// XML detection is suppressed inside fences so overlap means containment; keep the earliest outer span.
	if (ranges.length <= 1) return ranges;
	ranges.sort((a, b) => a.start - b.start);
	const kept: Array<{ start: number; end: number }> = [];
	let lastEnd = -1;
	for (const r of ranges) {
		if (r.start >= lastEnd) {
			kept.push(r);
			lastEnd = r.end;
		}
	}
	return kept;
}

function pushBlockRegions(
	entry: SessionMessageEntry | CustomMessageEntry,
	content: unknown,
	label: string,
	tokenizer: Tokenizer,
	config: ShakeConfig,
	out: ShakeRegion[],
): void {
	const scan = (blockIndex: number, text: string) => {
		for (const range of scanBlockRanges(text)) {
			const slice = text.slice(range.start, range.end);
			if (!slice) continue;
			const tokens = tokenizer.countTokens(slice);
			if (tokens >= config.fenceMinTokens) {
				out.push({
					kind: "block",
					entry,
					blockIndex,
					start: range.start,
					end: range.end,
					tokens,
					originalText: slice,
					label,
				});
			}
		}
	};
	if (typeof content === "string") {
		scan(-1, content);
		return;
	}
	if (!Array.isArray(content)) return;
	for (let bi = 0; bi < content.length; bi++) {
		const block = content[bi] as { type?: string; text?: unknown };
		if (block?.type === "text" && typeof block.text === "string") scan(bi, block.text);
	}
}

export function collectShakeRegions(entries: SessionEntry[], tokenizer: Tokenizer, config: ShakeConfig): ShakeRegion[] {
	const n = entries.length;
	if (n === 0) return [];
	const accumulatedAfter = new Array<number>(n);
	let acc = 0;
	for (let i = n - 1; i >= 0; i--) {
		accumulatedAfter[i] = acc;
		acc += entryTokens(entries[i], tokenizer);
	}
	const toolCallsById = collectToolCallsById(entries);
	const boundaryIndex =
		config.keepBoundaryId === undefined
			? 0
			: Math.max(
					0,
					entries.findIndex(e => e.id === config.keepBoundaryId),
				);

	const regions: ShakeRegion[] = [];
	for (let i = boundaryIndex; i < n; i++) {
		const entry = entries[i];
		const toolResult = getToolResultMessage(entry);
		const isUseless = toolResult !== undefined && toolResult.useless === true && toolResult.isError !== true;
		if (!isUseless && accumulatedAfter[i] < config.protectTokens) continue;
		if (toolResult) {
			if (toolResult.prunedAt !== undefined) continue;
			if (isProtectedToolResult(toolResult, toolCallsById.get(toolResult.toolCallId), config.protectedTools))
				continue;
			const fragments = toolResult.content.flatMap(b => (b.type === "text" && b.text ? [b.text] : []));
			if (fragments.length === 0) continue;
			const tokens = tokenizer.countTokens(fragments);
			if (tokens > PLACEHOLDER_TOKEN_ESTIMATE) {
				regions.push({
					kind: "toolResult",
					entry: entry as SessionMessageEntry,
					tokens,
					originalText: fragments.join("\n"),
					label: toolResult.toolName,
				});
			}
			continue;
		}
		if (entry.type === "message") {
			const msg = entry.message;
			if (msg.role === "assistant" || msg.role === "user" || msg.role === "developer") {
				pushBlockRegions(entry, msg.content, msg.role, tokenizer, config, regions);
			}
		} else if (entry.type === "custom_message") {
			pushBlockRegions(entry, entry.content, entry.customType, tokenizer, config, regions);
		}
	}
	const savings = regions.reduce((sum, r) => sum + Math.max(0, r.tokens - PLACEHOLDER_TOKEN_ESTIMATE), 0);
	return savings < config.minSavings ? [] : regions;
}

export function applyShakeRegion(region: ShakeRegion, replacement: string, replacementTokens: number): void {
	if (region.kind === "toolResult") {
		const message = region.entry.message as ToolResultMessage;
		const idx = message.content.findIndex(b => b.type === "text" && b.text.length > 0);
		if (idx < 0) return;
		message.content = message.content
			.filter((b, i) => b.type !== "text" || i === idx)
			.map(b => (b.type === "text" ? { type: "text", text: replacement } : b));
		message.prunedAt = Date.now();
		invalidateMessageCache(message as AgentMessage);
		return;
	}
	const holder = (region.entry.type === "message" ? region.entry.message : region.entry) as { content: unknown };
	if (region.blockIndex === -1) {
		if (typeof holder.content !== "string") return;
		holder.content = holder.content.slice(0, region.start) + replacement + holder.content.slice(region.end);
	} else {
		if (!Array.isArray(holder.content)) return;
		const block = holder.content[region.blockIndex] as TextContent | undefined;
		if (block?.type !== "text") return;
		block.text = block.text.slice(0, region.start) + replacement + block.text.slice(region.end);
	}
	if (region.entry.type !== "message") return;
	const message = region.entry.message;
	if (message.role === "assistant") {
		message.elidedOutputTokens = (message.elidedOutputTokens ?? 0) + Math.max(0, region.tokens - replacementTokens);
	}
	invalidateMessageCache(message);
}

export function applyShakeRegions(
	items: Array<{ region: ShakeRegion; replacement: string; replacementTokens: number }>,
): void {
	// Highest-start-first keeps earlier offsets valid when multiple blocks share one text.
	const ordered = [...items].sort(
		(a, b) => (b.region.kind === "block" ? b.region.start : -1) - (a.region.kind === "block" ? a.region.start : -1),
	);
	for (const item of ordered) applyShakeRegion(item.region, item.replacement, item.replacementTokens);
}
