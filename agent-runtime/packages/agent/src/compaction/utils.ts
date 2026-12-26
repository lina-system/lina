/**
 * Shared file-operation tracking and transcript serialization for compaction.
 */

import type { Message, TextContent, ToolCall } from "@lina-agent-runtime/ai";
import { type Dialect, getDialectDefinition } from "@lina-agent-runtime/ai/dialect";
import { escapeHarmonyControlTokens } from "@lina-agent-runtime/ai/utils/harmony-leak";
import { joinTextContent } from "@lina-agent-runtime/ai/utils/text-content";
import { formatGroupedPaths, prompt, stringifyJson } from "@lina-agent-runtime/utils";
import type { AgentMessage } from "../types";
import summarizationSystemPrompt from "./prompts/summarization-system.md" with { type: "text" };

export interface FileOperations {
	read: Set<string>;
	written: Set<string>;
	edited: Set<string>;
}

export interface FileLists {
	readFiles: string[];
	modifiedFiles: string[];
}

export const SUMMARIZATION_SYSTEM_PROMPT = prompt.render(summarizationSystemPrompt);

const URL_SCHEME_RE = /[a-z][a-z0-9+.-]*:\/\//i;
const FILE_LIMIT = 20;
const TOOL_RESULT_MAX_CHARS = 2000;
const RANGE_CHUNK_SRC = String.raw`L?\d+(?:(?:[-+]|\.\.)L?\d+|-|\.\.)?`;
const RANGE_LIST_SRC = `${RANGE_CHUNK_SRC}(?:,${RANGE_CHUNK_SRC})*`;
const READ_SELECTOR_RE = new RegExp(`^(?:${RANGE_LIST_SRC}|raw|conflicts)$`, "i");
const READ_RANGE_RE = new RegExp(`^${RANGE_LIST_SRC}$`, "i");
const READ_RAW_RE = /^raw$/i;
const READ_ALT_RE = /^(?:raw|conflicts)$/i;
const BOUNDARY_TAG_RE = /<\s*\/?\s*(?:conversation|previous-summary)\s*>/gi;

export function createFileOps(): FileOperations {
	return { read: new Set(), written: new Set(), edited: new Set() };
}

export function isUrlSchemePath(path: string): boolean {
	return URL_SCHEME_RE.test(path);
}

export function computeFileLists(fileOps: FileOperations): FileLists {
	const modified = new Set([...fileOps.edited, ...fileOps.written].filter(f => !isUrlSchemePath(f)));
	return {
		readFiles: [...fileOps.read].filter(f => !isUrlSchemePath(f) && !modified.has(f)).sort(),
		modifiedFiles: [...modified].sort(),
	};
}

export function formatFileOperations(
	readFiles: string[],
	modifiedFiles: string[],
	readSet?: ReadonlySet<string>,
): string {
	if (readFiles.length === 0 && modifiedFiles.length === 0) return "";
	const mode = new Map<string, "Read" | "Write" | "RW">();
	for (const f of readFiles) mode.set(f, "Read");
	for (const f of modifiedFiles) mode.set(f, readSet?.has(f) ? "RW" : "Write");
	const all = [...mode.keys()].sort();
	let files = formatGroupedPaths(all.slice(0, FILE_LIMIT), p => ` (${mode.get(p)})`);
	if (all.length > FILE_LIMIT) files += `\n[…${all.length - FILE_LIMIT} files elided…]`;
	return files ? `<files>\n${files}\n</files>` : "";
}

export function upsertFileOperations(
	summary: string,
	readFiles: string[],
	modifiedFiles: string[],
	readSet?: ReadonlySet<string>,
): string {
	const base = summary
		.replace(/<files>[\s\S]*?<\/files>\s*/g, "")
		.replace(/<read-files>[\s\S]*?<\/read-files>\s*/g, "")
		.replace(/<modified-files>[\s\S]*?<\/modified-files>\s*/g, "")
		.trimEnd();
	const ops = formatFileOperations(readFiles, modifiedFiles, readSet);
	return !ops ? base : !base ? ops : `${base}\n\n${ops}`;
}

export function incompleteOutputError(prefix: string): string {
	return `${prefix}: model output ended incomplete (stopReason: length)`;
}

export function splitReadSelector(path: string): { path: string; sel?: string } {
	const colon = path.lastIndexOf(":");
	if (colon <= 0) return { path };
	const outer = path.slice(colon + 1);
	if (!READ_SELECTOR_RE.test(outer)) return { path };
	const base = path.slice(0, colon);
	const inner = base.lastIndexOf(":");
	if (inner > 0) {
		const innerSel = base.slice(inner + 1);
		if (
			(READ_RAW_RE.test(innerSel) && READ_RANGE_RE.test(outer)) ||
			(READ_RANGE_RE.test(innerSel) && READ_RAW_RE.test(outer))
		) {
			return { path: base.slice(0, inner), sel: `${innerSel}:${outer}` };
		}
	}
	return { path: base, sel: outer };
}

export function stripReadSelector(path: string): string {
	return splitReadSelector(path).path;
}

export function isAlternateFormReadSelector(sel: string): boolean {
	return sel.split(":").some(part => READ_ALT_RE.test(part));
}

export function extractFileOpsFromMessage(message: AgentMessage, fileOps: FileOperations): void {
	if (message.role !== "assistant" || !("content" in message) || !Array.isArray(message.content)) return;
	for (const block of message.content) {
		if (typeof block !== "object" || block === null || !("type" in block) || block.type !== "toolCall") continue;
		const path =
			typeof (block.arguments as Record<string, unknown> | undefined)?.path === "string"
				? ((block.arguments as Record<string, unknown>).path as string)
				: undefined;
		if (!path || isUrlSchemePath(path)) continue;
		if (block.name === "read") fileOps.read.add(stripReadSelector(path));
		else if (block.name === "write") fileOps.written.add(path);
		else if (block.name === "edit") fileOps.edited.add(path);
	}
}

export function addSummaryFileOps(
	fileOps: FileOperations,
	details: { readFiles: readonly string[]; modifiedFiles: readonly string[] },
): void {
	if (Array.isArray(details.readFiles)) for (const f of details.readFiles) fileOps.read.add(stripReadSelector(f));
	if (Array.isArray(details.modifiedFiles)) for (const f of details.modifiedFiles) fileOps.edited.add(f);
}

export function truncateToolResultForSummary(text: string): string {
	return text.length <= TOOL_RESULT_MAX_CHARS
		? text
		: `${text.slice(0, TOOL_RESULT_MAX_CHARS)}\n\n[... ${text.length - TOOL_RESULT_MAX_CHARS} more characters truncated]`;
}

export function toolResultSummaryText(content: readonly (TextContent | { type: string })[]): string {
	const text = joinTextContent(content, "");
	return text ? truncateToolResultForSummary(text) : "";
}

export function escapeSummaryBoundaryTags(text: string): string {
	return text.replace(BOUNDARY_TAG_RE, tag => `&lt;${tag.slice(1)}`);
}

export function serializeConversationForSummary(messages: Message[], dialect?: Dialect, dropThinking = false): string {
	const text = serializeConversation(messages, dialect, dropThinking);
	return escapeSummaryBoundaryTags(dialect === "harmony" ? escapeHarmonyControlTokens(text) : text);
}

export function serializeConversation(messages: Message[], dialect?: Dialect, dropThinking = false): string {
	const useless = new Set<string>();
	for (const m of messages) {
		if (m.role === "toolResult" && m.useless === true && m.isError !== true) useless.add(m.toolCallId);
	}
	if (dialect) {
		const processed: Message[] = [];
		for (const m of messages) {
			if (m.role === "assistant") {
				const content = m.content.filter(
					b => (b.type !== "toolCall" || !useless.has(b.id)) && (!dropThinking || b.type !== "thinking"),
				);
				if (content.length) processed.push(content.length === m.content.length ? m : { ...m, content });
			} else if (m.role === "toolResult") {
				if (useless.has(m.toolCallId)) continue;
				const text = toolResultSummaryText(m.content);
				if (text) processed.push({ ...m, content: [{ type: "text", text }] });
			} else {
				processed.push(m);
			}
		}
		return getDialectDefinition(dialect).renderTranscript(processed);
	}
	const parts: string[] = [];
	for (const m of messages) {
		if (m.role === "user") {
			const text = typeof m.content === "string" ? m.content : joinTextContent(m.content, "");
			if (text) parts.push(`[User]: ${text}`);
		} else if (m.role === "assistant") {
			const texts: string[] = [];
			const thinks: string[] = [];
			const calls: ToolCall[] = [];
			for (const b of m.content) {
				if (b.type === "text") texts.push(b.text);
				else if (b.type === "thinking") thinks.push(b.thinking);
				else if (b.type === "toolCall" && !useless.has(b.id)) calls.push(b);
			}
			if (thinks.length) parts.push(`[Think]: ${thinks.join("\n")}`);
			if (texts.length) parts.push(`[Assistant]: ${texts.join("\n")}`);
			if (calls.length) {
				parts.push(
					`[Tool Call]: ${calls
						.map(
							c =>
								`${c.name}(${Object.entries(c.arguments as Record<string, unknown>)
									.map(([k, v]) => `${k}=${stringifyJson(v) ?? "null"}`)
									.join(", ")})`,
						)
						.join("; ")}`,
				);
			}
		} else if (m.role === "toolResult" && !useless.has(m.toolCallId)) {
			const text = toolResultSummaryText(m.content);
			if (text) parts.push(`[Tool Result]: ${text}`);
		}
	}
	return parts.join("\n\n");
}
