import { parseJsonWithRepair } from "@lina-agent-runtime/utils";
import type { ToolCall } from "../types";
import { parseToolCallArguments } from "../utils/tool-call-arguments";
import { matchClose, type SpanSkip, splitTopLevel, topLevelIndexOf } from "./bracket-scan";
import {
	asRecord,
	emitTextHolding,
	mintToolCallId,
	normalizeKimiFunctionName,
	parseCompleteToolName,
	partialSuffixOverlapAny,
} from "./coercion";
import geminiPrompt from "./gemini.md" with { type: "text" };
import gemmaPrompt from "./gemma.md" with { type: "text" };
import harmonyPrompt from "./harmony.md" with { type: "text" };
import hermesPrompt from "./hermes.md" with { type: "text" };
import kimiPrompt from "./kimi.md" with { type: "text" };
import qwen3Prompt from "./qwen3.md" with { type: "text" };
import {
	collectToolResultRun,
	harmonyRecipient,
	joinUserBodies,
	kimiCallId,
	pyValue,
	renderChatMlTranscript,
	renderDelimitedThinking,
	renderToolResponseResults,
	stringifyJson,
	walkTranscript,
} from "./rendering";
import { BufferedScanner, findEarliestToken, FramedScanner } from "./scan-utils";
import type {
	DialectDefinition,
	DialectToolResult,
	InbandScanEvent,
	InbandScanner,
	InbandScannerOptions,
} from "./types";

const THINK_OPEN = "<think>";
const THINK_CLOSE = "</think>";
const HERMES_OPEN = "<tool_call>";
const HERMES_CLOSE = "</tool_call>";
const HERMES_HOLD = [HERMES_OPEN, HERMES_CLOSE, THINK_OPEN, THINK_CLOSE] as const;

function createJsonTagScanner(
	parseThinking: boolean,
	holdAll: boolean,
	closeThinkingOnFlush: boolean,
	flushUnclosedAsText: boolean,
): InbandScanner {
	let id = "";
	let started = false;
	const openers = parseThinking ? ([HERMES_OPEN, THINK_OPEN] as const) : ([HERMES_OPEN] as const);
	const reset = (): void => {
		id = "";
		started = false;
	};
	return new FramedScanner({
		openers,
		hold: holdAll ? HERMES_HOLD : openers,
		thinkOpen: THINK_OPEN,
		thinkClose: THINK_CLOSE,
		closeThinkingOnFlush,
		waitTag: () => (started ? HERMES_CLOSE : undefined),
		onOpener: (_s, opener) => {
			if (opener === THINK_OPEN) return "thinking";
			id = mintToolCallId();
			started = false;
			return "body";
		},
		onBody: (scanner, final, events) => {
			const close = scanner.buffer.indexOf(HERMES_CLOSE);
			const body = close === -1 ? scanner.buffer : scanner.buffer.slice(0, close);
			if (!started) {
				const name = parseCompleteToolName(body);
				if (name) {
					started = true;
					events.push({ type: "toolStart", id, name });
				}
			}
			if (close === -1) {
				if (final) {
					reset();
					// Qwen3 flushes an unclosed tool call's raw body as visible text; Hermes drops it.
					return flushUnclosedAsText ? "outside" : "pause";
				}
				return "pause";
			}
			try {
				const parsed = parseJsonWithRepair<{ name?: unknown; arguments?: unknown }>(body.trim());
				if (typeof parsed.name === "string" && parsed.name.length > 0) {
					const args =
						typeof parsed.arguments === "string" ? parseToolCallArguments(parsed.arguments) : parsed.arguments;
					if (!started) events.push({ type: "toolStart", id, name: parsed.name });
					events.push({
						type: "toolEnd",
						id,
						name: parsed.name,
						arguments: asRecord(args),
						rawBlock: `${HERMES_OPEN}${body}${HERMES_CLOSE}`,
					});
				}
			} catch {
				// Ignore malformed JSON tool block.
			}
			scanner.buffer = scanner.buffer.slice(close + HERMES_CLOSE.length);
			reset();
			return "outside";
		},
	});
}

const renderHermesToolCall = (call: ToolCall): string =>
	`${HERMES_OPEN}\n${stringifyJson({ name: call.name, arguments: call.arguments })}\n${HERMES_CLOSE}`;
const renderHermesToolCalls = (calls: readonly ToolCall[]): string => calls.map(renderHermesToolCall).join("\n");

export function buildHermesDefinition(): DialectDefinition {
	const renderThinking = (text: string): string => renderDelimitedThinking(THINK_OPEN, THINK_CLOSE, text);
	return {
		dialect: "hermes",
		prompt: hermesPrompt,
		createScanner: (opts: InbandScannerOptions = {}) =>
			createJsonTagScanner(opts.parseThinking === true, true, false, false),
		renderToolCall: renderHermesToolCall,
		renderAssistantToolCalls: renderHermesToolCalls,
		renderToolResults: renderToolResponseResults,
		renderThinking,
		renderTranscript: (messages, options = {}) =>
			renderChatMlTranscript(messages, options, {
				toolResultRole: "tool",
				renderThinking,
				renderCalls: renderHermesToolCalls,
				renderResultsBody: renderToolResponseResults,
			}),
	};
}

export function buildQwen3Definition(): DialectDefinition {
	const renderThinking = (text: string): string => (text ? `${THINK_OPEN}\n${text}\n${THINK_CLOSE}` : "");
	return {
		dialect: "qwen3",
		prompt: qwen3Prompt,
		createScanner: (opts: InbandScannerOptions = {}) =>
			createJsonTagScanner(opts.parseThinking !== false, false, true, true),
		renderToolCall: renderHermesToolCall,
		renderAssistantToolCalls: renderHermesToolCalls,
		renderToolResults: renderToolResponseResults,
		renderThinking,
		renderTranscript: (messages, options = {}) =>
			renderChatMlTranscript(messages, options, {
				toolResultRole: "user",
				renderThinking,
				renderCalls: renderHermesToolCalls,
				renderResultsBody: renderToolResponseResults,
			}),
	};
}

const KIMI_SECTION_BEGIN = "<|tool_calls_section_begin|>";
const KIMI_SECTION_END = "<|tool_calls_section_end|>";
const KIMI_CALL_BEGIN = "<|tool_call_begin|>";
const KIMI_CALL_END = "<|tool_call_end|>";
const KIMI_ARG_BEGIN = "<|tool_call_argument_begin|>";
const KIMI_TOKENS = [KIMI_SECTION_BEGIN, KIMI_SECTION_END, KIMI_CALL_BEGIN, KIMI_CALL_END, KIMI_ARG_BEGIN] as const;
const KIMI_TOKENS_THINK = [...KIMI_TOKENS, THINK_OPEN] as const;

function createKimiScanner(parseThinking: boolean): InbandScanner {
	let sub: "section" | "header" | "args" = "section";
	let id = "";
	let name = "";
	let rawBlock = "";
	const reset = (): void => {
		id = "";
		name = "";
		rawBlock = "";
	};
	return new FramedScanner({
		openers: parseThinking ? KIMI_TOKENS_THINK : KIMI_TOKENS,
		thinkOpen: THINK_OPEN,
		thinkClose: THINK_CLOSE,
		closeThinkingOnFlush: true,
		waitTag: () => (sub === "args" ? KIMI_CALL_END : undefined),
		onOpener: (_s, opener, events) => {
			if (parseThinking && opener === THINK_OPEN) return "thinking";
			if (opener === KIMI_SECTION_BEGIN) {
				sub = "section";
				return "body";
			}
			events.push({ type: "text", text: opener });
			return "outside";
		},
		onBody: (scanner, final, events) => {
			if (sub === "section") {
				scanner.buffer = scanner.buffer.replace(/^[ \t\n\r\v\f]+/, "");
				if (scanner.buffer.length === 0) return "pause";
				const token = KIMI_TOKENS.find(t => scanner.buffer.startsWith(t));
				if (token) {
					scanner.buffer = scanner.buffer.slice(token.length);
					if (token === KIMI_SECTION_END) return "outside";
					if (token === KIMI_CALL_BEGIN) sub = "header";
					return "body";
				}
				if (!final && partialSuffixOverlapAny(scanner.buffer, KIMI_TOKENS) === scanner.buffer.length)
					return "pause";
				scanner.buffer = scanner.buffer.slice(1);
				return "body";
			}
			if (sub === "header") {
				const sep = scanner.buffer.indexOf(KIMI_ARG_BEGIN);
				if (sep === -1) {
					if (!final) return "pause";
					scanner.buffer = "";
					reset();
					return "outside";
				}
				const rawHeader = scanner.buffer.slice(0, sep);
				id = rawHeader.trim();
				name = normalizeKimiFunctionName(id);
				rawBlock = `${KIMI_CALL_BEGIN}${rawHeader}${KIMI_ARG_BEGIN}`;
				events.push({ type: "toolStart", id, name });
				scanner.buffer = scanner.buffer.slice(sep + KIMI_ARG_BEGIN.length);
				sub = "args";
				return "body";
			}
			const end = scanner.buffer.indexOf(KIMI_CALL_END);
			if (end === -1) {
				if (!final) return "pause";
				scanner.buffer = "";
				reset();
				return "outside";
			}
			const rawArgsBlock = scanner.buffer.slice(0, end);
			const rawArgs = rawArgsBlock.trim();
			events.push({
				type: "toolEnd",
				id,
				name,
				arguments: rawArgs.length === 0 ? {} : asRecord(parseToolCallArguments(rawArgs)),
				rawBlock: `${rawBlock}${rawArgsBlock}${KIMI_CALL_END}`,
			});
			scanner.buffer = scanner.buffer.slice(end + KIMI_CALL_END.length);
			reset();
			sub = "section";
			return "body";
		},
	});
}

const kimiInvocation = (call: ToolCall, index: number): string =>
	`${KIMI_CALL_BEGIN}${kimiCallId(call.name, call.id, index)}${KIMI_ARG_BEGIN}${stringifyJson(call.arguments)}${KIMI_CALL_END}`;
const kimiTurn = (role: "assistant" | "system" | "user", name: string, body: string): string =>
	`<|im_${role}|>${name}<|im_middle|>${body}<|im_end|>`;

export function buildKimiDefinition(): DialectDefinition {
	const renderAssistantToolCalls = (calls: readonly ToolCall[]): string =>
		calls.length === 0 ? "" : `${KIMI_SECTION_BEGIN}${calls.map(kimiInvocation).join("")}${KIMI_SECTION_END}`;
	const renderToolResults = (results: readonly DialectToolResult[]): string =>
		results
			.map(r => kimiTurn("system", r.name, `## Return of ${kimiCallId(r.name, r.id, r.index)}\n${r.text}`))
			.join("");
	const renderThinking = (text: string): string => (text ? `${THINK_OPEN}\n${text}\n${THINK_CLOSE}` : "");
	return {
		dialect: "kimi",
		prompt: kimiPrompt,
		createScanner: (opts: InbandScannerOptions = {}) => createKimiScanner(opts.parseThinking !== false),
		renderToolCall: call => kimiInvocation(call, 0),
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: messages => {
			let out = "";
			walkTranscript(messages, {
				onAssistant: p => {
					out += kimiTurn(
						"assistant",
						"assistant",
						`${renderThinking(p.thinking)}${p.text}${renderAssistantToolCalls(p.toolCalls)}`,
					);
				},
				onToolResults: results => {
					out += renderToolResults(results);
				},
				onText: (role, text) => {
					const r = role === "developer" ? "system" : role;
					out += kimiTurn(r, r, text);
				},
			});
			return out;
		},
	};
}

function parseKvArgs(
	text: string,
	sep: string,
	skip: SpanSkip,
	parseVal: (raw: string) => unknown,
): Record<string, unknown> {
	const out: Record<string, unknown> = {};
	for (const seg of splitTopLevel(text, ",", skip)) {
		const trimmed = seg.trim();
		const idx = trimmed ? topLevelIndexOf(trimmed, sep, skip) : -1;
		if (idx === -1) continue;
		const key = trimmed.slice(0, idx).trim();
		if (/^[A-Za-z_]\w*$/.test(key)) out[key] = parseVal(trimmed.slice(idx + 1).trim());
	}
	return out;
}

const parseList = (inner: string, skip: SpanSkip, parseVal: (raw: string) => unknown): unknown[] =>
	splitTopLevel(inner, ",", skip)
		.map(p => p.trim())
		.filter(Boolean)
		.map(parseVal);

function parseNumber(t: string): number | undefined {
	if (!/^[+-]?(\d|\.)/.test(t)) return undefined;
	const num = Number(t);
	return Number.isNaN(num) ? undefined : num;
}

const GEMINI_CODE_OPEN = "```tool_code";
const GEMINI_OUTPUT_OPEN = "```tool_outputs";
const GEMINI_FENCE = "```";
const GEMINI_THINK_OPEN = "```thinking\n";

function skipPyString(body: string, i: number): number {
	const quote = body[i]!;
	const triple = quote + quote + quote;
	if (body.startsWith(triple, i)) {
		const close = body.indexOf(triple, i + 3);
		return close === -1 ? body.length : close + 3;
	}
	for (let j = i + 1; j < body.length; j++) {
		if (body[j] === "\\") j++;
		else if (body[j] === quote) return j + 1;
	}
	return body.length;
}

const skipPySpan: SpanSkip = (body, i) => {
	const ch = body[i];
	if (ch === '"' || ch === "'") return skipPyString(body, i);
	if (ch === "#") {
		const nl = body.indexOf("\n", i + 1);
		return nl === -1 ? body.length : nl + 1;
	}
	return -1;
};

function stripPyComments(body: string): string {
	let out = "";
	for (let i = 0; i < body.length;) {
		const ch = body[i]!;
		if (ch === '"' || ch === "'") {
			const end = skipPyString(body, i);
			out += body.slice(i, end);
			i = end;
		} else if (ch === "#") {
			const nl = body.indexOf("\n", i + 1);
			if (nl === -1) break;
			out += "\n";
			i = nl + 1;
		} else {
			out += ch;
			i++;
		}
	}
	return out;
}

function stringPrefixLen(t: string): number | undefined {
	for (const len of [2, 1, 0]) {
		const p = t.slice(0, len).toLowerCase();
		if (
			(p === "" || p === "r" || p === "u" || p === "b" || p === "br" || p === "rb") &&
			(t[len] === '"' || t[len] === "'")
		) {
			return len;
		}
	}
	return undefined;
}

const PY_ESCAPES: Record<string, string> = { n: "\n", t: "\t", r: "\r", "\\": "\\", "'": "'", '"': '"', "0": "\0" };
const PY_HEX: Record<string, number> = { x: 2, u: 4, U: 8 };

function decodePyString(t: string): string {
	const prefix = stringPrefixLen(t) ?? 0;
	const raw = t.slice(0, prefix).toLowerCase().includes("r");
	const quote = t[prefix]!;
	const triple = quote + quote + quote;
	const inner =
		t.startsWith(triple, prefix) && t.length >= prefix + 6 && t.endsWith(triple)
			? t.slice(prefix + 3, -3)
			: t.endsWith(quote) && t.length >= prefix + 2
				? t.slice(prefix + 1, -1)
				: t.slice(prefix + 1);
	if (raw || !inner.includes("\\")) return inner;
	let out = "";
	for (let i = 0; i < inner.length;) {
		if (inner[i] !== "\\") {
			out += inner[i++];
			continue;
		}
		const next = inner[i + 1];
		if (next && /^[0-7]$/.test(next)) {
			const oct = /^[0-7]{1,3}/.exec(inner.slice(i + 1))![0];
			out += String.fromCharCode(Number.parseInt(oct, 8));
			i += oct.length + 1;
		} else if (next && next in PY_ESCAPES) {
			out += PY_ESCAPES[next]!;
			i += 2;
		} else if (next && next in PY_HEX) {
			const w = PY_HEX[next]!;
			const hex = inner.slice(i + 2, i + 2 + w);
			if (hex.length === w && /^[0-9a-fA-F]+$/.test(hex)) {
				const code = Number.parseInt(hex, 16);
				out += next === "U" ? String.fromCodePoint(code) : String.fromCharCode(code);
				i += 2 + w;
			} else {
				out += next;
				i += 2;
			}
		} else {
			out += next ?? "\\";
			i += next === undefined ? 1 : 2;
		}
	}
	return out;
}

function parsePyValue(raw: string): unknown {
	const t = raw.trim();
	if (t.length === 0) return "";
	if (t === "True" || t === "true") return true;
	if (t === "False" || t === "false") return false;
	if (t === "None" || t === "null") return null;
	if (stringPrefixLen(t) !== undefined) return decodePyString(t);
	if (t[0] === "[")
		return parseList(stripPyComments(t.slice(1, t.endsWith("]") ? -1 : undefined)), skipPySpan, parsePyValue);
	if (t[0] === "{") {
		const out: Record<string, unknown> = {};
		for (const seg of splitTopLevel(stripPyComments(t.slice(1, t.endsWith("}") ? -1 : undefined)), ",", skipPySpan)) {
			const trimmed = seg.trim();
			const colon = topLevelIndexOf(trimmed, ":", skipPySpan);
			if (colon === -1) continue;
			const keyRaw = trimmed.slice(0, colon).trim();
			out[stringPrefixLen(keyRaw) !== undefined ? decodePyString(keyRaw) : keyRaw] = parsePyValue(
				trimmed.slice(colon + 1).trim(),
			);
		}
		return out;
	}
	return parseNumber(t) ?? t;
}

function parseGeminiCalls(body: string): { name: string; arguments: Record<string, unknown> }[] {
	const calls: { name: string; arguments: Record<string, unknown> }[] = [];
	for (let i = 0; i < body.length;) {
		const skipped = skipPySpan(body, i);
		if (skipped !== -1) {
			i = skipped;
			continue;
		}
		if (body[i] === "(") {
			let j = i - 1;
			while (j >= 0 && /\s/.test(body[j]!)) j--;
			const endName = j + 1;
			while (j >= 0 && /[A-Za-z0-9_]/.test(body[j]!)) j--;
			const name = body.slice(j + 1, endName);
			if (name !== "print" && /^[A-Za-z_]\w*$/.test(name)) {
				const end = matchClose(body, i, "(", ")", skipPySpan);
				if (end !== -1) {
					calls.push({
						name,
						arguments: parseKvArgs(stripPyComments(body.slice(i + 1, end)), "=", skipPySpan, parsePyValue),
					});
					i = end + 1;
					continue;
				}
			}
		}
		i++;
	}
	return calls;
}

const geminiTurn = (role: "model" | "user", body: string): string => `<start_of_turn>${role}\n${body}<end_of_turn>\n`;

export function buildGeminiDefinition(): DialectDefinition {
	// Always escaped single-line literals: unescapePyString would corrupt verbatim `"""` blocks with backslashes.
	const renderToolCall = (call: ToolCall): string => {
		let kwargs = "";
		for (const key in call.arguments) kwargs += `${kwargs ? ", " : ""}${key}=${pyValue(call.arguments[key])}`;
		return `default_api.${call.name}(${kwargs})`;
	};
	const renderAssistantToolCalls = (calls: readonly ToolCall[]): string => {
		const body = calls.length === 1 ? renderToolCall(calls[0]!) : `[${calls.map(renderToolCall).join(", ")}]`;
		return `${GEMINI_CODE_OPEN}\n${body}\n${GEMINI_FENCE}`;
	};
	const renderToolResults = (results: readonly DialectToolResult[]): string =>
		results.map(r => `${GEMINI_OUTPUT_OPEN}\n${r.text}\n${GEMINI_FENCE}`).join("\n");
	const renderThinking = (text: string): string => (text ? `${GEMINI_THINK_OPEN}${text}\n${GEMINI_FENCE}` : "");
	return {
		dialect: "gemini",
		prompt: geminiPrompt,
		createScanner: (opts: InbandScannerOptions = {}) =>
			new FramedScanner({
				openers: opts.parseThinking !== false ? [GEMINI_CODE_OPEN, GEMINI_THINK_OPEN] : [GEMINI_CODE_OPEN],
				thinkOpen: GEMINI_THINK_OPEN,
				fenced: true,
				waitTag: () => GEMINI_FENCE,
				onBody: (scanner, final, events) => {
					const close = scanner.buffer.indexOf(GEMINI_FENCE);
					if (close === -1) {
						if (!final) return "pause";
						scanner.buffer = "";
						return "outside";
					}
					const body = scanner.buffer.slice(0, close);
					const rawBlock = `${GEMINI_CODE_OPEN}${body}${GEMINI_FENCE}`;
					for (const call of parseGeminiCalls(body)) {
						const id = mintToolCallId();
						events.push({ type: "toolStart", id, name: call.name });
						events.push({ type: "toolEnd", id, name: call.name, arguments: call.arguments, rawBlock });
					}
					scanner.buffer = scanner.buffer.slice(close + GEMINI_FENCE.length);
					return "outside";
				},
			}),
		renderToolCall,
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: messages => {
			if (messages.length === 0) return "";
			let out = "<bos>";
			let preamble = "";
			const flush = () => {
				if (!preamble) return;
				out += geminiTurn("user", preamble);
				preamble = "";
			};
			walkTranscript(messages, {
				onAssistant: p => {
					flush();
					out += geminiTurn(
						"model",
						`${p.thinking ? `${renderThinking(p.thinking)}\n` : ""}${p.text}${renderAssistantToolCalls(p.toolCalls)}`,
					);
				},
				onToolResults: results => {
					flush();
					out += geminiTurn("user", renderToolResults(results));
				},
				onText: (role, text) => {
					if (role === "developer") preamble = joinUserBodies(preamble, text);
					else {
						out += geminiTurn("user", joinUserBodies(preamble, text));
						preamble = "";
					}
				},
			});
			flush();
			return out;
		},
	};
}

const GEMMA_CALL_OPEN = "<|tool_call>";
const GEMMA_CALL_CLOSE = "<tool_call|>";
const GEMMA_STR = '<|"|>';
const GEMMA_THOUGHT_OPEN = "<|channel>thought\n";
const GEMMA_THOUGHT_CLOSE = "<channel|>";
const GEMMA_CALL_HEAD = /^call:\s*([A-Za-z_]\w*)\s*\{/;

const skipGemmaSpan: SpanSkip = (text, i) => {
	if (!text.startsWith(GEMMA_STR, i)) return -1;
	const close = text.indexOf(GEMMA_STR, i + GEMMA_STR.length);
	return close === -1 ? text.length : close + GEMMA_STR.length;
};

function parseGemmaValue(raw: string): unknown {
	const t = raw.trim();
	if (t.startsWith(GEMMA_STR)) {
		const close = t.indexOf(GEMMA_STR, GEMMA_STR.length);
		return close === -1 ? t.slice(GEMMA_STR.length) : t.slice(GEMMA_STR.length, close);
	}
	if (t.startsWith("[")) {
		const end = matchClose(t, 0, "[", "]", skipGemmaSpan);
		return parseList(end === -1 ? t.slice(1) : t.slice(1, end), skipGemmaSpan, parseGemmaValue);
	}
	if (t.startsWith("{")) {
		const end = matchClose(t, 0, "{", "}", skipGemmaSpan);
		return parseKvArgs(end === -1 ? t.slice(1) : t.slice(1, end), ":", skipGemmaSpan, parseGemmaValue);
	}
	if (t === "true") return true;
	if (t === "false") return false;
	if (t === "null" || t === "none" || t === "None") return null;
	return parseNumber(t) ?? t;
}

function gemmaValue(value: unknown): string {
	if (value === null || value === undefined) return "null";
	if (typeof value === "boolean") return value ? "true" : "false";
	if (typeof value === "number") return String(value);
	if (typeof value === "string") return `${GEMMA_STR}${value}${GEMMA_STR}`;
	if (Array.isArray(value)) return `[${value.map(gemmaValue).join(",")}]`;
	if (typeof value === "object") {
		return `{${Object.entries(value as Record<string, unknown>)
			.map(([k, v]) => `${k}:${gemmaValue(v)}`)
			.join(",")}}`;
	}
	return `${GEMMA_STR}${String(value)}${GEMMA_STR}`;
}

function createGemmaScanner(parseThinking: boolean): InbandScanner {
	let closeScan = 0;
	let inString = false;
	const reset = (): void => {
		closeScan = 0;
		inString = false;
	};
	return new FramedScanner({
		openers: parseThinking ? [GEMMA_CALL_OPEN, GEMMA_THOUGHT_OPEN] : [GEMMA_CALL_OPEN],
		thinkOpen: GEMMA_THOUGHT_OPEN,
		thinkClose: GEMMA_THOUGHT_CLOSE,
		closeThinkingOnFlush: true,
		onBody: (scanner, final, events) => {
			const text = scanner.buffer;
			const lastClose = text.length - GEMMA_CALL_CLOSE.length;
			let close = -1;
			for (let i = closeScan; ;) {
				if (inString) {
					const end = text.indexOf(GEMMA_STR, i);
					if (end === -1) {
						closeScan = Math.max(i, text.length - GEMMA_STR.length + 1);
						break;
					}
					i = end + GEMMA_STR.length;
					inString = false;
				}
				if (i > lastClose) {
					closeScan = i;
					break;
				}
				if (text.startsWith(GEMMA_STR, i)) {
					inString = true;
					i += GEMMA_STR.length;
					continue;
				}
				if (text.startsWith(GEMMA_CALL_CLOSE, i)) {
					close = i;
					break;
				}
				i++;
			}
			if (close === -1) {
				if (!final) return "pause";
				scanner.buffer = "";
				reset();
				return "outside";
			}
			const body = text.slice(0, close);
			const trimmed = body.trim();
			const head = GEMMA_CALL_HEAD.exec(trimmed);
			if (head) {
				const brace = head[0].length - 1;
				const end = matchClose(trimmed, brace, "{", "}", skipGemmaSpan);
				const id = mintToolCallId();
				const args = parseKvArgs(
					end === -1 ? trimmed.slice(brace + 1) : trimmed.slice(brace + 1, end),
					":",
					skipGemmaSpan,
					parseGemmaValue,
				);
				events.push({ type: "toolStart", id, name: head[1]! });
				events.push({
					type: "toolEnd",
					id,
					name: head[1]!,
					arguments: args,
					rawBlock: `${GEMMA_CALL_OPEN}${body}${GEMMA_CALL_CLOSE}`,
				});
			}
			scanner.buffer = text.slice(close + GEMMA_CALL_CLOSE.length);
			reset();
			return "outside";
		},
	});
}

const gemmaTurn = (role: "model" | "system" | "user", body: string): string => `<|turn>${role}\n${body}<turn|>`;

export function buildGemmaDefinition(): DialectDefinition {
	const renderToolCall = (call: ToolCall): string =>
		`${GEMMA_CALL_OPEN}call:${call.name}{${Object.entries(call.arguments)
			.map(([k, v]) => `${k}:${gemmaValue(v)}`)
			.join(",")}}${GEMMA_CALL_CLOSE}`;
	const renderAssistantToolCalls = (calls: readonly ToolCall[]): string => calls.map(renderToolCall).join("");
	const renderToolResults = (results: readonly DialectToolResult[]): string =>
		results
			.map(r => {
				let parsed: unknown = r.text;
				try {
					parsed = JSON.parse(r.text) as unknown;
				} catch {
					// keep raw text
				}
				return `<|tool_response>response:${r.name}{output:${gemmaValue(parsed)}}<tool_response|>`;
			})
			.join("");
	const renderThinking = (text: string): string => (text ? `${GEMMA_THOUGHT_OPEN}${text}${GEMMA_THOUGHT_CLOSE}` : "");
	return {
		dialect: "gemma",
		prompt: gemmaPrompt,
		createScanner: (opts: InbandScannerOptions = {}) => createGemmaScanner(opts.parseThinking !== false),
		renderToolCall,
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: messages => {
			if (messages.length === 0) return "";
			let out = "<bos>";
			walkTranscript(messages, {
				onAssistant: (p, next) => {
					let body = `${renderThinking(p.thinking)}${p.text}${renderAssistantToolCalls(p.toolCalls)}`;
					if (next < messages.length && messages[next]!.role === "toolResult") {
						const run = collectToolResultRun(messages, next);
						body += renderToolResults(run.results);
						next = run.next;
					}
					out += gemmaTurn("model", body);
					return next;
				},
				onToolResults: results => {
					out += gemmaTurn("model", renderToolResults(results));
				},
				onText: (role, text) => {
					out += gemmaTurn(role === "developer" ? "system" : role, text);
				},
			});
			return out;
		},
	};
}

const H_START = "<|start|>";
const H_END = "<|end|>";
const H_MESSAGE = "<|message|>";
const H_CHANNEL = "<|channel|>";
const H_CONSTRAIN = "<|constrain|>";
const H_RETURN = "<|return|>";
const H_CALL = "<|call|>";
const H_ALL = [H_START, H_END, H_MESSAGE, H_CHANNEL, H_CONSTRAIN, H_RETURN, H_CALL] as const;
const H_BODY = [H_END, H_CALL, H_RETURN, H_START, H_CHANNEL, H_MESSAGE, H_CONSTRAIN] as const;

class HarmonyScanner extends BufferedScanner {
	#state: "outside" | "header" | "body" = "outside";
	#mode: "text" | "thinking" | "tool" | "skip" = "skip";
	#id = "";
	#name = "";
	#toolArgs = "";
	#thinking = "";
	#rawBlock = "";

	override consume(final: boolean): InbandScanEvent[] {
		const events: InbandScanEvent[] = [];
		while (this.buffer.length > 0) {
			if (this.#state === "outside") {
				const next = findEarliestToken(this.buffer, H_ALL);
				if (!next) {
					this.buffer = emitTextHolding(this.buffer, H_ALL, final, events);
					break;
				}
				if (next.index > 0) events.push({ type: "text", text: this.buffer.slice(0, next.index) });
				if (next.token === H_START || next.token === H_CHANNEL) {
					this.#rawBlock = next.token === H_START ? H_START : "";
					this.buffer = this.buffer.slice(next.index + (next.token === H_START ? H_START.length : 0));
					this.#state = "header";
				} else {
					this.buffer = this.buffer.slice(next.index + next.token.length);
				}
				continue;
			}
			if (this.#state === "header") {
				const msgIdx = this.buffer.indexOf(H_MESSAGE);
				if (msgIdx === -1) {
					if (final) {
						this.buffer = "";
						this.#state = "outside";
						this.#clearBody(true);
					}
					break;
				}
				const rawHeader = this.buffer.slice(0, msgIdx);
				this.#rawBlock += this.buffer.slice(0, msgIdx + H_MESSAGE.length);
				this.buffer = this.buffer.slice(msgIdx + H_MESSAGE.length);
				this.#enterBody(rawHeader, events);
				continue;
			}
			const next = findEarliestToken(this.buffer, H_BODY);
			if (!next) {
				const hold = final ? 0 : partialSuffixOverlapAny(this.buffer, H_BODY);
				this.#emitBody(this.buffer.slice(0, this.buffer.length - hold), events);
				this.buffer = this.buffer.slice(this.buffer.length - hold);
				if (final && this.buffer.length === 0) {
					this.#finishBody(events);
					this.#state = "outside";
				}
				break;
			}
			this.#emitBody(this.buffer.slice(0, next.index), events);
			if (next.token === H_END || next.token === H_CALL || next.token === H_RETURN) {
				if (this.#mode === "tool") this.#rawBlock += next.token;
				this.buffer = this.buffer.slice(next.index + next.token.length);
				this.#finishBody(events);
				this.#state = "outside";
			} else if (next.token === H_START || next.token === H_CHANNEL) {
				this.#finishBody(events);
				this.#rawBlock = next.token === H_START ? H_START : "";
				this.buffer = this.buffer.slice(next.index + (next.token === H_START ? H_START.length : 0));
				this.#state = "header";
			} else {
				if (this.#mode === "tool") this.#rawBlock += next.token;
				this.buffer = this.buffer.slice(next.index + next.token.length);
			}
		}
		return events;
	}

	#enterBody(rawHeader: string, events: InbandScanEvent[]): void {
		this.#clearBody(false);
		this.#state = "body";
		const chIdx = rawHeader.indexOf(H_CHANNEL);
		const role = firstWord(chIdx === -1 ? rawHeader : rawHeader.slice(0, chIdx));
		const channel = chIdx === -1 ? "" : firstWord(rawHeader.slice(chIdx + H_CHANNEL.length));
		const recipient = /(?:^|\s)to=([^\s<]+)/.exec(rawHeader)?.[1] ?? "";
		if (role !== "" && role !== "assistant") this.#mode = "skip";
		else if (recipient.length > 0 && recipient !== "assistant") {
			this.#mode = "tool";
			this.#id = mintToolCallId();
			this.#name = recipient.startsWith("functions.") ? recipient.slice(10) : recipient;
			events.push({ type: "toolStart", id: this.#id, name: this.#name });
		} else if (channel === "analysis") {
			this.#mode = "thinking";
			events.push({ type: "thinkingStart" });
		} else this.#mode = "text";
	}

	#emitBody(chunk: string, events: InbandScanEvent[]): void {
		if (chunk.length === 0) return;
		if (this.#mode === "text") events.push({ type: "text", text: chunk });
		else if (this.#mode === "thinking") {
			this.#thinking += chunk;
			events.push({ type: "thinkingDelta", delta: chunk });
		} else if (this.#mode === "tool") {
			this.#rawBlock += chunk;
			this.#toolArgs += chunk;
		}
	}

	#finishBody(events: InbandScanEvent[]): void {
		if (this.#mode === "thinking") events.push({ type: "thinkingEnd", thinking: this.#thinking });
		else if (this.#mode === "tool" && this.#name.length > 0) {
			const raw = this.#toolArgs.trim();
			events.push({
				type: "toolEnd",
				id: this.#id,
				name: this.#name,
				arguments: raw.length === 0 ? {} : asRecord(parseToolCallArguments(raw)),
				rawBlock: this.#rawBlock,
			});
		}
		this.#clearBody(true);
	}

	#clearBody(resetRaw: boolean): void {
		this.#mode = "skip";
		this.#id = "";
		this.#name = "";
		this.#toolArgs = "";
		this.#thinking = "";
		if (resetRaw) this.#rawBlock = "";
	}
}

function firstWord(text: string): string {
	const trimmed = text.trimStart();
	let end = 0;
	while (end < trimmed.length && trimmed[end] !== "<" && !/\s/.test(trimmed[end]!)) end++;
	return trimmed.slice(0, end);
}

export function buildHarmonyDefinition(): DialectDefinition {
	const renderToolCall = (call: ToolCall): string =>
		`${H_START}assistant${H_CHANNEL}commentary to=${harmonyRecipient(call.name)}${H_MESSAGE}${stringifyJson(call.arguments)}${H_CALL}`;
	const renderAssistantToolCalls = (calls: readonly ToolCall[]): string => calls.map(renderToolCall).join("");
	const renderToolResults = (results: readonly DialectToolResult[]): string =>
		results
			.map(
				r =>
					`${H_START}${harmonyRecipient(r.name)} to=assistant${H_CHANNEL}commentary${H_MESSAGE}${r.text}${H_END}`,
			)
			.join("");
	const renderThinking = (text: string): string =>
		text ? `${H_START}assistant${H_CHANNEL}analysis${H_MESSAGE}${text}${H_END}` : "";
	return {
		dialect: "harmony",
		prompt: harmonyPrompt,
		createScanner: () => new HarmonyScanner(),
		renderToolCall,
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: messages => {
			let out = "";
			walkTranscript(messages, {
				onAssistant: p => {
					const prev = out.length;
					if (p.thinking) out += renderThinking(p.thinking);
					if (p.text) out += `${H_START}assistant${H_CHANNEL}final${H_MESSAGE}${p.text}${H_END}`;
					if (p.toolCalls.length > 0) out += renderAssistantToolCalls(p.toolCalls);
					if (out.length === prev) out += `${H_START}assistant${H_CHANNEL}final${H_MESSAGE}${H_END}`;
				},
				onToolResults: results => {
					out += renderToolResults(results);
				},
				onText: (role, text) => {
					out += `${H_START}${role}${H_MESSAGE}${text}${H_END}`;
				},
			});
			return out;
		},
	};
}
