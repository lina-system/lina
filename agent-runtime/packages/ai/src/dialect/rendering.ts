import { stringifyJson as stringifyJsonValue } from "@lina-agent-runtime/utils";
import type { AssistantMessage, Message, ToolCall, ToolResultMessage } from "../types";
import { buildArgShapes, type ToolArgShape } from "./coercion";
import type { DialectRenderOptions, DialectToolResult } from "./types";

export const renderToolResponseResults = (results: readonly DialectToolResult[]): string =>
	results.map(r => `<tool_response>\n${r.text}\n</tool_response>`).join("\n");

export function kimiCallId(name: string, id: string, index: number): string {
	const trimmed = id.trim();
	return trimmed.startsWith("functions.") ? trimmed : `functions.${name}:${index}`;
}

export const harmonyRecipient = (name: string): string => (name.startsWith("functions.") ? name : `functions.${name}`);

export const stringifyJson = (value: unknown): string => stringifyJsonValue(value) ?? "null";

/** Render `name(k=v, …)` with Python literals; multiline safe top-level strings stay verbatim `"""…"""`. */
export function pyCall(name: string, args: Record<string, unknown>): string {
	let kwargs = "";
	for (const key in args) {
		const v = args[key];
		const safe =
			typeof v === "string" &&
			v.includes("\n") &&
			!v.includes('"""') &&
			!v.startsWith('"') &&
			!v.endsWith('"') &&
			!v.endsWith("\\");
		kwargs += `${kwargs ? ", " : ""}${key}=${safe ? `"""${v}"""` : pyValue(v)}`;
	}
	return `${name}(${kwargs})`;
}

export function pyValue(value: unknown): string {
	if (value === null || value === undefined) return "None";
	if (typeof value === "boolean") return value ? "True" : "False";
	if (typeof value === "number") return Number.isFinite(value) ? String(value) : pyString(String(value));
	if (typeof value === "string") return pyString(value);
	if (Array.isArray(value)) return `[${value.map(pyValue).join(", ")}]`;
	if (typeof value === "object") {
		const rec = value as Record<string, unknown>;
		let entries = "";
		for (const key in rec) entries += `${entries ? ", " : ""}${pyString(key)}: ${pyValue(rec[key])}`;
		return `{${entries}}`;
	}
	return pyString(String(value));
}

const pyString = (value: string): string =>
	`"${value
		.replaceAll("\\", "\\\\")
		.replaceAll('"', '\\"')
		.replaceAll("\n", "\\n")
		.replaceAll("\r", "\\r")
		.replaceAll("\t", "\\t")}"`;

export const escapeXmlAttr = (value: string): string =>
	value.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

/** Render one Anthropic-style `<invoke>`; declared string args stay raw, everything else is JSON. */
export function renderInvoke(call: ToolCall, shape: ToolArgShape | undefined): string {
	let body = `<invoke name="${escapeXmlAttr(call.name)}">`;
	for (const key in call.arguments) {
		const value = call.arguments[key];
		const rendered = shape?.stringArgs.has(key) === true && typeof value === "string" ? value : stringifyJson(value);
		body += `<parameter name="${escapeXmlAttr(key)}">${rendered}</parameter>`;
	}
	return `${body}</invoke>`;
}

export function renderInvokes(calls: readonly ToolCall[], tools: NonNullable<DialectRenderOptions["tools"]>): string {
	const shapes = buildArgShapes(tools);
	return calls.map(call => renderInvoke(call, shapes.get(call.name))).join("\n");
}

export type AssistantTranscriptParts = {
	readonly text: string;
	readonly thinking: string;
	readonly toolCalls: readonly ToolCall[];
};
export type ToolCallRenderer = (calls: readonly ToolCall[], options?: DialectRenderOptions) => string;
export type ToolResultRenderer = (results: readonly DialectToolResult[], options?: DialectRenderOptions) => string;
export type ChatMlTranscriptConfig = {
	readonly bos?: string;
	readonly toolResultRole: "tool" | "user";
	readonly renderThinking: (text: string) => string;
	readonly renderCalls: ToolCallRenderer;
	readonly renderResultsBody: ToolResultRenderer;
};
export type LegacyTextTranscriptConfig = {
	readonly renderThinking: (text: string) => string;
	readonly renderCalls: ToolCallRenderer;
	readonly renderResults: ToolResultRenderer;
};

export function walkTranscript(
	messages: readonly Message[],
	handlers: {
		onAssistant: (parts: AssistantTranscriptParts, nextIndex: number) => number | void;
		onToolResults: (results: readonly DialectToolResult[]) => void;
		onText: (role: "developer" | "user", text: string) => void;
	},
): void {
	for (let i = 0; i < messages.length;) {
		const msg = messages[i]!;
		if (msg.role === "assistant") {
			i = handlers.onAssistant(assistantTranscriptParts(msg), i + 1) ?? i + 1;
		} else if (msg.role === "toolResult") {
			const run = collectToolResultRun(messages, i);
			handlers.onToolResults(run.results);
			i = run.next;
		} else {
			handlers.onText(msg.role, messageContentText(msg.content));
			i++;
		}
	}
}

export function renderChatMlTranscript(
	messages: readonly Message[],
	options: DialectRenderOptions,
	config: ChatMlTranscriptConfig,
): string {
	if (messages.length === 0) return "";
	let out = config.bos ?? "";
	walkTranscript(messages, {
		onAssistant: p => {
			out += chatMlTurn(
				"assistant",
				`${config.renderThinking(p.thinking)}${p.text}${config.renderCalls(p.toolCalls, options)}`,
			);
		},
		onToolResults: results => {
			out += chatMlTurn(config.toolResultRole, config.renderResultsBody(results, options));
		},
		onText: (role, text) => {
			out += chatMlTurn(role === "developer" ? "system" : role, text);
		},
	});
	return out;
}

export function renderLegacyTextTranscript(
	messages: readonly Message[],
	options: DialectRenderOptions,
	config: LegacyTextTranscriptConfig,
): string {
	let out = "";
	walkTranscript(messages, {
		onAssistant: p => {
			out += `\n\nAssistant: ${config.renderThinking(p.thinking)}${p.text}${config.renderCalls(p.toolCalls, options)}`;
		},
		onToolResults: results => {
			out += `\n\nHuman: ${config.renderResults(results, options)}`;
		},
		onText: (role, text) => {
			out = role === "developer" ? (text ? (out ? `${out}\n\n${text}` : text) : out) : `${out}\n\nHuman: ${text}`;
		},
	});
	return out;
}

export function assistantTranscriptParts(message: AssistantMessage): AssistantTranscriptParts {
	let text = "";
	const thinking: string[] = [];
	const toolCalls: ToolCall[] = [];
	for (const block of message.content) {
		if (block.type === "text") text += block.text;
		else if (block.type === "thinking") thinking.push(block.thinking);
		else if (block.type === "toolCall") toolCalls.push(block);
	}
	return { text, thinking: thinking.join("\n"), toolCalls };
}

export function collectToolResultRun(
	messages: readonly Message[],
	start: number,
): { readonly results: readonly DialectToolResult[]; readonly next: number } {
	const results: DialectToolResult[] = [];
	let next = start;
	while (next < messages.length && messages[next]!.role === "toolResult") {
		const msg = messages[next] as ToolResultMessage;
		results.push({
			id: msg.toolCallId,
			name: msg.toolName,
			index: results.length,
			text: messageContentText(msg.content),
			isError: msg.isError,
		});
		next++;
	}
	return { results, next };
}

export function messageContentText(
	content: string | readonly { readonly type: string; readonly text?: string; readonly mimeType?: string }[],
): string {
	if (typeof content === "string") return content;
	let text = "";
	for (const block of content) {
		if (block.type === "text" && block.text !== undefined) text += block.text;
		else if (block.type === "image") text += block.mimeType ? `[Image: ${block.mimeType}]` : "[Image]";
	}
	return text;
}

const isWs = (code: number): boolean => (code >= 9 && code <= 13) || code === 32;
const trimStartIdx = (text: string, s: number, e: number): number => {
	while (s < e && isWs(text.charCodeAt(s))) s++;
	return s;
};
const trimEndIdx = (text: string, s: number, e: number): number => {
	while (e > s && isWs(text.charCodeAt(e - 1))) e--;
	return e;
};

function findClose(open: string, close: string, text: string, start: number, end: number): number {
	let depth = 1;
	for (let cursor = start; cursor < end;) {
		const nextClose = text.indexOf(close, cursor);
		if (nextClose < 0 || nextClose >= end) return -1;
		const nextOpen = text.indexOf(open, cursor);
		if (nextOpen >= 0 && nextOpen < nextClose) {
			depth++;
			cursor = nextOpen + open.length;
			continue;
		}
		if (--depth === 0) return nextClose;
		cursor = nextClose + close.length;
	}
	return -1;
}

function unwrapThinking(open: string, close: string, text: string): string {
	const end = trimEndIdx(text, 0, text.length);
	let cursor = trimStartIdx(text, 0, end);
	if (cursor >= end || !text.startsWith(open, cursor)) return text;
	const segments: string[] = [];
	while (cursor < end) {
		if (!text.startsWith(open, cursor)) return text;
		const innerStart = cursor + open.length;
		const innerEnd = findClose(open, close, text, innerStart, end);
		if (innerEnd < 0) return text;
		const tEnd = trimEndIdx(text, innerStart, innerEnd);
		segments.push(unwrapThinking(open, close, text.slice(trimStartIdx(text, innerStart, tEnd), tEnd)));
		cursor = trimStartIdx(text, innerEnd + close.length, end);
	}
	return segments.join("\n");
}

export const renderDelimitedThinking = (open: string, close: string, text: string): string =>
	text ? `${open}\n${unwrapThinking(open, close, text)}\n${close}` : "";

export const chatMlTurn = (role: "assistant" | "system" | "tool" | "user", body: string): string =>
	`<|im_start|>${role}\n${body}<|im_end|>\n`;

export const joinUserBodies = (left: string, right: string): string =>
	!left ? right : !right ? left : `${left}\n${right}`;
