import { classifyJsonPrefix } from "@lina-agent-runtime/utils";
import type { ToolCall } from "../types";
import { parseToolCallArguments } from "../utils/tool-call-arguments";
import { asRecord, mintToolCallId, partialSuffixOverlapAny } from "./coercion";
import dialectPrompt from "./deepseek.md" with { type: "text" };
import { stringifyJson, walkTranscript } from "./rendering";
import { decodeValueWithRepair, findEarliestToken } from "./scan-utils";
import { TerminatorWait } from "./terminator-wait";
import type {
	DialectDefinition,
	DialectRenderOptions,
	DialectToolResult,
	InbandScanEvent,
	InbandScanner,
	InbandScannerOptions,
} from "./types";

export const DEEPSEEK_TOOL_CALLS_BEGIN = "<｜tool▁calls▁begin｜>";
export const DEEPSEEK_TOOL_CALLS_END = "<｜tool▁calls▁end｜>";
export const DEEPSEEK_TOOL_CALL_BEGIN = "<｜tool▁call▁begin｜>";
export const DEEPSEEK_TOOL_CALL_END = "<｜tool▁call▁end｜>";
export const DEEPSEEK_TOOL_SEPARATOR = "<｜tool▁sep｜>";
const TOOL_OUTPUT_BEGIN = "<｜tool▁output▁begin｜>";
const TOOL_OUTPUT_END = "<｜tool▁output▁end｜>";
const BOS = "<｜begin▁of▁sentence｜>";
const USER = "<｜User｜>";
const ASSISTANT = "<｜Assistant｜>";
const EOS = "<｜end▁of▁sentence｜>";
const THINK_OPEN = "<think>";
const THINK_CLOSE = "</think>";
const LEGACY_JSON_FENCE = "```json";
const DSML_OPEN_FW = "<｜DSML｜tool_calls>";
const DSML_CLOSE_FW = "</｜DSML｜tool_calls>";
const DSML_OPEN_ASCII = "<|DSML|tool_calls>";
const DSML_CLOSE_ASCII = "</|DSML|tool_calls>";
const DSML_INVOKE_CLOSE_FW = "</｜DSML｜invoke>";
const DSML_INVOKE_CLOSE_ASCII = "</|DSML|invoke>";
const DSML_PARAM_CLOSE_FW = "</｜DSML｜parameter>";
const DSML_PARAM_CLOSE_ASCII = "</|DSML|parameter>";

const CONTROL_TOKENS = [
	BOS,
	EOS,
	"<｜▁pad▁｜>",
	USER,
	ASSISTANT,
	"<|EOT|>",
	"<｜search▁begin｜>",
	"<｜search▁end｜>",
	"<｜fim▁hole｜>",
	"<｜fim▁begin｜>",
	"<｜fim▁end｜>",
	"<｜tool▁outputs▁begin｜>",
	"<｜tool▁outputs▁end｜>",
	TOOL_OUTPUT_BEGIN,
	TOOL_OUTPUT_END,
] as const;
const DSML_ORPHAN_CLOSERS = [
	DSML_INVOKE_CLOSE_FW,
	DSML_INVOKE_CLOSE_ASCII,
	DSML_PARAM_CLOSE_FW,
	DSML_PARAM_CLOSE_ASCII,
] as const;
const OUTSIDE_TOKENS = [
	DEEPSEEK_TOOL_CALLS_BEGIN,
	DEEPSEEK_TOOL_CALLS_END,
	DEEPSEEK_TOOL_CALL_BEGIN,
	THINK_OPEN,
	THINK_CLOSE,
	DSML_OPEN_FW,
	DSML_OPEN_ASCII,
	DSML_CLOSE_FW,
	DSML_CLOSE_ASCII,
	...DSML_ORPHAN_CLOSERS,
	...CONTROL_TOKENS,
] as const;
const DSML_SECTION_TOKENS = [DSML_CLOSE_FW, DSML_CLOSE_ASCII, "<｜DSML｜invoke", "<|DSML|invoke"] as const;
const DSML_INVOKE_TOKENS = [
	DSML_INVOKE_CLOSE_FW,
	DSML_INVOKE_CLOSE_ASCII,
	"<｜DSML｜parameter",
	"<|DSML|parameter",
] as const;
const DSML_PARAM_CLOSERS = [DSML_PARAM_CLOSE_FW, DSML_PARAM_CLOSE_ASCII] as const;

function tokenRecord(tokens: readonly string[]): Readonly<Record<string, true>> {
	const rec: Record<string, true> = Object.create(null);
	for (const token of tokens) rec[token] = true;
	return rec;
}

const SEPARATOR_TOKENS = tokenRecord([DEEPSEEK_TOOL_SEPARATOR]);
const ARGS_TERMINATOR_TOKENS = tokenRecord([DEEPSEEK_TOOL_CALL_END, DEEPSEEK_TOOL_CALLS_END, DEEPSEEK_TOOL_CALL_BEGIN]);
export const DEEPSEEK_TOOL_CALL_TOKENS = tokenRecord([
	DEEPSEEK_TOOL_CALLS_BEGIN,
	DEEPSEEK_TOOL_CALLS_END,
	DEEPSEEK_TOOL_CALL_BEGIN,
	DEEPSEEK_TOOL_CALL_END,
	DEEPSEEK_TOOL_SEPARATOR,
]);

// At least one fullwidth bar (U+FF5C) is required so ASCII `<|…|>` tokens from
// other dialects (Kimi, Harmony) and plain `<word>` XML stay untouched.
const TEMPLATE_SPELLING = /<(｜?)([A-Za-z]+(?:[▁_][A-Za-z]+)*)(｜?)>/gu;
const TEMPLATE_SPELLING_START = /<(｜?)([A-Za-z]+(?:[▁_][A-Za-z]+)*)(｜?)>/uy;
const TEMPLATE_PARTIAL = /^<｜?([A-Za-z▁_]*)(｜?)$/u;
const BARE_DSML_OPEN = /<[｜|]DSML[｜|](?:invoke|parameter)\b/u;

let tokenByKey: ReadonlyMap<string, string> | undefined;
let tokenKeys: readonly string[] = [];
let maxSpellingLen = 0;
let outsideDropped: ReadonlySet<string> = new Set();
let outsideTemplateTokens: Readonly<Record<string, true>> = Object.create(null);

function ensureTables(): ReadonlyMap<string, string> {
	if (tokenByKey) return tokenByKey;
	const map = new Map<string, string>();
	for (const token of [
		DEEPSEEK_TOOL_CALLS_BEGIN,
		DEEPSEEK_TOOL_CALLS_END,
		DEEPSEEK_TOOL_CALL_BEGIN,
		DEEPSEEK_TOOL_CALL_END,
		DEEPSEEK_TOOL_SEPARATOR,
		...CONTROL_TOKENS,
	]) {
		const name = /^<｜([A-Za-z]+(?:▁[A-Za-z]+)*)｜>$/u.exec(token)?.[1];
		if (name !== undefined) map.set(name.replaceAll("▁", "_"), token);
	}
	tokenKeys = [...map.keys()];
	maxSpellingLen = Math.max(...tokenKeys.map(k => k.length)) + 4;
	outsideDropped = new Set([DEEPSEEK_TOOL_CALLS_END, THINK_CLOSE, DSML_CLOSE_FW, DSML_CLOSE_ASCII, ...CONTROL_TOKENS]);
	outsideTemplateTokens = tokenRecord([
		DEEPSEEK_TOOL_CALLS_BEGIN,
		DEEPSEEK_TOOL_CALLS_END,
		DEEPSEEK_TOOL_CALL_BEGIN,
		...CONTROL_TOKENS,
	]);
	tokenByKey = map;
	return map;
}

export interface DeepSeekTokenMatch {
	readonly token: string;
	readonly raw: string;
	readonly index: number;
}

function resolveSpelling(match: RegExpExecArray): string | undefined {
	if (match[1]!.length === 0 && match[3]!.length === 0) return undefined;
	return ensureTables().get(match[2]!.replaceAll("▁", "_"));
}

export function findDeepSeekTemplateToken(
	text: string,
	tokens: Readonly<Record<string, true>>,
	from = 0,
): DeepSeekTokenMatch | undefined {
	TEMPLATE_SPELLING.lastIndex = from;
	for (let m = TEMPLATE_SPELLING.exec(text); m; m = TEMPLATE_SPELLING.exec(text)) {
		const token = resolveSpelling(m);
		if (token !== undefined && Object.hasOwn(tokens, token) && tokens[token] === true) {
			return { token, raw: m[0], index: m.index };
		}
	}
	return undefined;
}

function templateTokenAtStart(text: string): DeepSeekTokenMatch | undefined {
	TEMPLATE_SPELLING_START.lastIndex = 0;
	const m = TEMPLATE_SPELLING_START.exec(text);
	const token = m ? resolveSpelling(m) : undefined;
	return m && token !== undefined ? { token, raw: m[0], index: 0 } : undefined;
}

function templateTokenPartialLength(text: string): number {
	const map = ensureTables();
	const start = text.lastIndexOf("<");
	if (start === -1 || text.length - start >= maxSpellingLen) return 0;
	const m = TEMPLATE_PARTIAL.exec(text.slice(start));
	if (!m) return 0;
	const key = m[1]!.replaceAll("▁", "_");
	const viable = m[2]!.length > 0 ? map.has(key) : tokenKeys.some(k => k.startsWith(key));
	return viable ? text.length - start : 0;
}

interface CodeState {
	fence: number;
	run: number;
	newline: boolean;
}
const settleFence = (fence: number, run: number): number =>
	run === 0 ? fence : fence === 0 ? run : run === fence ? 0 : fence;

/** Advances Markdown backtick/paragraph state; when `probe` is set, returns whether an inline span closes. */
function stepCode(state: CodeState, text: string, from: number, probe: boolean, final: boolean): boolean | undefined {
	let { fence, run, newline } = state;
	for (let i = from; i < text.length; i++) {
		const c = text.charCodeAt(i);
		if (c === 0x60) {
			run++;
			newline = false;
			continue;
		}
		if (probe) {
			if (run === fence) return true;
		} else {
			fence = settleFence(fence, run);
		}
		run = 0;
		if (c === 0x0a) {
			if (newline) {
				if (probe) return false;
				if (fence < 3) fence = 0;
			}
			newline = true;
		} else if (!/\s/.test(text[i]!)) {
			newline = false;
		}
	}
	state.fence = fence;
	state.run = run;
	state.newline = newline;
	return probe && final ? run === fence : undefined;
}

type State =
	| "outside"
	| "thinking"
	| "section"
	| "header"
	| "args"
	| "legacyName"
	| "legacyArgs"
	| "dsmlSection"
	| "dsmlInvoke"
	| "dsmlParam";

export class DeepSeekInbandScanner implements InbandScanner {
	#buffer = "";
	#state: State = "outside";
	readonly #parseThinking: boolean;
	#inToolSection = false;
	#id = "";
	#name = "";
	#thinking = "";
	#dsmlArgs: Record<string, unknown> = {};
	#dsmlParamName = "";
	#dsmlParamIsString = true;
	#dsmlParamRaw = "";
	#pendingDsmlSection: string | undefined;
	#rawBlock = "";
	#stripLeadingWs = false;
	#bareDsmlOpenVisible = false;
	#visibleTail = "";
	#code: CodeState = { fence: 0, run: 0, newline: false };
	#inlineProbe: CodeState | undefined;
	readonly #closeWait = new TerminatorWait();

	constructor(options: InbandScannerOptions = {}) {
		ensureTables();
		this.#parseThinking = options.parseThinking ?? true;
	}

	feed(text: string): InbandScanEvent[] {
		if (text.length === 0) return [];
		if (this.#inlineProbe) {
			this.#buffer += text;
			if (stepCode(this.#inlineProbe, text, 0, true, false) === undefined) return [];
			this.#inlineProbe = undefined;
		} else {
			if (this.#closeWait.absorb(text)) return [];
			this.#buffer = this.#closeWait.release(this.#buffer) + text;
		}
		const events = this.#consume(false);
		if ((this.#state === "args" || this.#state === "legacyArgs") && templateTokenPartialLength(this.#buffer) === 0) {
			this.#closeWait.arm("｜", this.#buffer);
		}
		return events;
	}

	flush(): InbandScanEvent[] {
		this.#inlineProbe = undefined;
		this.#buffer = this.#closeWait.release(this.#buffer);
		return this.#consume(true);
	}

	#consume(final: boolean): InbandScanEvent[] {
		const events: InbandScanEvent[] = [];
		while (this.#buffer.length > 0) {
			if (this.#state === "outside") {
				this.#consumeOutside(final, events);
				if (this.#state !== "outside" && this.#buffer.length > 0) continue;
				break;
			}
			if (this.#state === "thinking") {
				this.#consumeThinking(final, events);
				if (!final && this.#state === "thinking") break;
				continue;
			}
			if (this.#state === "section") {
				if (!this.#consumeSection(final, events)) break;
				continue;
			}
			if (this.#state === "header") {
				if (!this.#consumeHeader(final, events)) break;
				continue;
			}
			if (this.#state === "legacyName") {
				if (!this.#consumeLegacyName(final, events)) break;
				continue;
			}
			if (this.#state === "args" || this.#state === "legacyArgs") {
				if (!this.#consumeArgs(final, events)) break;
				continue;
			}
			if (this.#state === "dsmlSection") {
				if (!this.#consumeDsmlSection(final, events)) break;
				continue;
			}
			if (this.#state === "dsmlInvoke") {
				if (!this.#consumeDsmlInvoke(final, events)) break;
				continue;
			}
			if (!this.#consumeDsmlParam(final, events)) break;
		}
		if (final && this.#state === "thinking") this.#endThinking(events);
		if (final && this.#pendingDsmlSection !== undefined) {
			this.#emitText(this.#pendingDsmlSection + this.#buffer, events);
			this.#pendingDsmlSection = undefined;
			this.#buffer = "";
			this.#state = "outside";
		}
		if (final && this.#buffer.length === 0 && this.#rawBlock.length > 0) this.#rawBlock = "";
		return events;
	}

	#consumeOutside(final: boolean, events: InbandScanEvent[]): void {
		while (this.#buffer.length > 0) {
			if (this.#stripLeadingWs) {
				const trimmed = this.#buffer.replace(/^\s+/u, "");
				if (trimmed.length === 0) {
					this.#buffer = "";
					return;
				}
				this.#buffer = trimmed;
				this.#stripLeadingWs = false;
			}
			if (!this.#buffer.includes("<")) {
				this.#emitText(this.#buffer, events);
				this.#buffer = "";
				return;
			}
			const match = this.#findOutsideToken(final);
			if (typeof match === "number") {
				this.#emitText(this.#buffer.slice(0, match), events);
				this.#buffer = this.#buffer.slice(match);
				return;
			}
			if (!match) {
				const hold = final
					? 0
					: Math.max(
							partialSuffixOverlapAny(this.#buffer, OUTSIDE_TOKENS),
							templateTokenPartialLength(this.#buffer),
						);
				this.#emitText(this.#buffer.slice(0, this.#buffer.length - hold), events);
				this.#buffer = this.#buffer.slice(this.#buffer.length - hold);
				return;
			}
			this.#emitText(this.#buffer.slice(0, match.index), events);
			this.#buffer = this.#buffer.slice(match.index + match.raw.length);
			if (match.raw !== match.token) {
				const fence = settleFence(this.#code.fence, this.#code.run);
				if (fence > 0 && fence < 3) this.#code = { fence: 0, run: 0, newline: false };
			}
			if (match.token === DEEPSEEK_TOOL_CALLS_BEGIN) {
				this.#inToolSection = true;
				this.#state = "section";
				return;
			}
			if (match.token === DEEPSEEK_TOOL_CALL_BEGIN) {
				this.#rawBlock = match.raw;
				this.#inToolSection = false;
				this.#state = "header";
				return;
			}
			if (match.token === THINK_OPEN) {
				this.#state = "thinking";
				this.#thinking = "";
				if (this.#parseThinking) events.push({ type: "thinkingStart" });
				return;
			}
			if (match.token === DSML_OPEN_FW || match.token === DSML_OPEN_ASCII) {
				this.#pendingDsmlSection = match.raw;
				this.#state = "dsmlSection";
				return;
			}
			if ((DSML_ORPHAN_CLOSERS as readonly string[]).includes(match.token)) {
				if (this.#bareDsmlOpenVisible) this.#emitText(match.raw, events);
				continue;
			}
			if (this.#bareDsmlOpenVisible && (match.token === DSML_CLOSE_FW || match.token === DSML_CLOSE_ASCII)) {
				this.#emitText(match.raw, events);
				this.#bareDsmlOpenVisible = false;
				continue;
			}
			if (outsideDropped.has(match.token)) this.#stripLeadingWs = true;
		}
	}

	#emitText(text: string, events: InbandScanEvent[]): void {
		if (text.length === 0) return;
		events.push({ type: "text", text });
		this.#visibleTail = (this.#visibleTail + text).slice(-48);
		stepCode(this.#code, text, 0, false, false);
		if (!this.#bareDsmlOpenVisible && BARE_DSML_OPEN.test(this.#visibleTail)) this.#bareDsmlOpenVisible = true;
	}

	#consumeThinking(final: boolean, events: InbandScanEvent[]): void {
		const close = this.#buffer.indexOf(THINK_CLOSE);
		const hold = close === -1 ? (final ? 0 : partialSuffixOverlapAny(this.#buffer, [THINK_CLOSE])) : 0;
		const delta = close === -1 ? this.#buffer.slice(0, this.#buffer.length - hold) : this.#buffer.slice(0, close);
		if (delta.length > 0) {
			if (this.#parseThinking) {
				this.#thinking += delta;
				events.push({ type: "thinkingDelta", delta });
			} else {
				events.push({ type: "text", text: delta });
			}
		}
		if (close === -1) {
			this.#buffer = this.#buffer.slice(this.#buffer.length - hold);
			if (final) this.#endThinking(events);
		} else {
			this.#buffer = this.#buffer.slice(close + THINK_CLOSE.length);
			this.#endThinking(events);
		}
	}

	#endThinking(events: InbandScanEvent[]): void {
		if (this.#parseThinking) events.push({ type: "thinkingEnd", thinking: this.#thinking });
		this.#thinking = "";
		this.#state = "outside";
	}

	#consumeSection(final: boolean, events: InbandScanEvent[]): boolean {
		while (this.#buffer.length > 0) {
			const indent = this.#buffer.length - this.#buffer.trimStart().length;
			const rest = this.#buffer.slice(indent);
			const lead = templateTokenAtStart(rest);
			if (lead) {
				this.#buffer = rest.slice(lead.raw.length);
				if (lead.token === DEEPSEEK_TOOL_CALLS_END) {
					this.#inToolSection = false;
					this.#state = "outside";
					return true;
				}
				if (lead.token === DEEPSEEK_TOOL_CALL_BEGIN) {
					this.#rawBlock = lead.raw;
					this.#state = "header";
					return true;
				}
				continue;
			}
			if (rest.length === 0 || templateTokenPartialLength(rest) === rest.length) {
				if (!final) return false;
				this.#buffer = "";
				return true;
			}
			const next = rest.indexOf("<", 1);
			const prose = this.#buffer.slice(0, next === -1 ? this.#buffer.length : indent + next).trimEnd();
			this.#emitText(prose, events);
			this.#buffer = this.#buffer.slice(prose.length);
		}
		return final;
	}

	#consumeHeader(final: boolean, events: InbandScanEvent[]): boolean {
		const sep = findDeepSeekTemplateToken(this.#buffer, SEPARATOR_TOKENS);
		if (!sep) {
			if (final) this.#resetTool();
			return false;
		}
		const rawEnd = sep.index + sep.raw.length;
		const head = this.#buffer.slice(0, sep.index).trim();
		this.#rawBlock += this.#buffer.slice(0, rawEnd);
		this.#buffer = this.#buffer.slice(rawEnd);
		if (head === "function") {
			this.#state = "legacyName";
		} else {
			this.#startTool(head, events);
			this.#state = "args";
		}
		return true;
	}

	#consumeLegacyName(final: boolean, events: InbandScanEvent[]): boolean {
		const fence = this.#buffer.indexOf(LEGACY_JSON_FENCE);
		if (fence === -1) {
			if (final) this.#resetTool();
			return false;
		}
		const rawEnd = fence + LEGACY_JSON_FENCE.length;
		const name = this.#buffer.slice(0, fence).trim();
		this.#rawBlock += this.#buffer.slice(0, rawEnd);
		this.#buffer = this.#buffer.slice(rawEnd);
		const br = this.#buffer.startsWith("\r\n") ? "\r\n" : this.#buffer.startsWith("\n") ? "\n" : "";
		if (br) {
			this.#rawBlock += br;
			this.#buffer = this.#buffer.slice(br.length);
		}
		this.#startTool(name, events);
		this.#state = "legacyArgs";
		return true;
	}

	#consumeArgs(final: boolean, events: InbandScanEvent[]): boolean {
		let end: DeepSeekTokenMatch | undefined;
		let rawArgs = "";
		for (
			let cand = findDeepSeekTemplateToken(this.#buffer, ARGS_TERMINATOR_TOKENS);
			cand;
			cand = findDeepSeekTemplateToken(this.#buffer, ARGS_TERMINATOR_TOKENS, cand.index + cand.raw.length)
		) {
			rawArgs = this.#buffer.slice(0, cand.index);
			if (this.#state === "legacyArgs") {
				const fence = rawArgs.lastIndexOf("```");
				if (fence !== -1) rawArgs = rawArgs.slice(0, fence);
			}
			const trimmed = rawArgs.trim();
			// Canonical close always terminates; re-spelled closes and fallbacks only terminate outside an open JSON prefix.
			if (cand.raw === DEEPSEEK_TOOL_CALL_END || trimmed.length === 0 || classifyJsonPrefix(trimmed) !== "prefix") {
				end = cand;
				break;
			}
		}
		if (!end) {
			if (final) this.#resetTool();
			return false;
		}
		const consumed = end.index + (end.token === DEEPSEEK_TOOL_CALL_END ? end.raw.length : 0);
		this.#rawBlock += this.#buffer.slice(0, consumed);
		const trimmed = rawArgs.trim();
		events.push({
			type: "toolEnd",
			id: this.#id,
			name: this.#name,
			arguments: trimmed.length === 0 ? {} : asRecord(parseToolCallArguments(trimmed)),
			rawBlock: this.#rawBlock,
		});
		this.#buffer = this.#buffer.slice(consumed);
		this.#resetTool(this.#inToolSection ? "section" : "outside");
		return true;
	}

	#consumeDsmlSection(final: boolean, events: InbandScanEvent[]): boolean {
		const initial = this.#buffer;
		while (this.#buffer.length > 0) {
			this.#skipWs();
			const close = this.#matchPrefix(DSML_CLOSE_FW, DSML_CLOSE_ASCII);
			if (close) {
				if (this.#pendingDsmlSection !== undefined) {
					this.#emitText(
						this.#pendingDsmlSection + initial.slice(0, initial.length - this.#buffer.length) + close,
						events,
					);
					this.#pendingDsmlSection = undefined;
				}
				this.#buffer = this.#buffer.slice(close.length);
				this.#state = "outside";
				return true;
			}
			const invoke = this.#matchDsmlOpen("invoke");
			if (invoke) {
				this.#pendingDsmlSection = undefined;
				this.#rawBlock = invoke.raw;
				this.#name = invoke.name;
				this.#id = mintToolCallId();
				this.#dsmlArgs = {};
				events.push({ type: "toolStart", id: this.#id, name: this.#name });
				this.#state = "dsmlInvoke";
				return true;
			}
			if (!final && this.#waitDsml("invoke", DSML_SECTION_TOKENS)) break;
			this.#buffer = this.#buffer.slice(1);
		}
		if (this.#pendingDsmlSection !== undefined) {
			this.#pendingDsmlSection += initial.slice(0, initial.length - this.#buffer.length);
		}
		return final;
	}

	#consumeDsmlInvoke(final: boolean, events: InbandScanEvent[]): boolean {
		while (this.#buffer.length > 0) {
			this.#rawBlock += this.#skipWs();
			const close = this.#matchPrefix(DSML_INVOKE_CLOSE_FW, DSML_INVOKE_CLOSE_ASCII);
			if (close) {
				this.#rawBlock += close;
				this.#buffer = this.#buffer.slice(close.length);
				events.push({
					type: "toolEnd",
					id: this.#id,
					name: this.#name,
					arguments: this.#dsmlArgs,
					rawBlock: this.#rawBlock,
				});
				this.#resetDsml();
				this.#state = "dsmlSection";
				return true;
			}
			const param = this.#matchDsmlOpen("parameter");
			if (param) {
				this.#rawBlock += param.raw;
				this.#dsmlParamName = param.name;
				this.#dsmlParamIsString = param.stringAttr !== "false";
				this.#state = "dsmlParam";
				return true;
			}
			if (!final && this.#waitDsml("parameter", DSML_INVOKE_TOKENS)) return false;
			this.#rawBlock += this.#buffer[0]!;
			this.#buffer = this.#buffer.slice(1);
		}
		return final;
	}

	#consumeDsmlParam(final: boolean, events: InbandScanEvent[]): boolean {
		const close = findEarliestToken(this.#buffer, DSML_PARAM_CLOSERS, true);
		if (!close) {
			const hold = final ? 0 : partialSuffixOverlapAny(this.#buffer, DSML_PARAM_CLOSERS);
			this.#streamDsmlParam(this.#buffer.slice(0, this.#buffer.length - hold), events);
			this.#buffer = this.#buffer.slice(this.#buffer.length - hold);
			if (final) this.#resetDsml();
			return false;
		}
		this.#streamDsmlParam(this.#buffer.slice(0, close.index), events);
		this.#dsmlArgs[this.#dsmlParamName] = decodeValueWithRepair(this.#dsmlParamRaw, this.#dsmlParamIsString);
		this.#rawBlock += close.token;
		this.#buffer = this.#buffer.slice(close.index + close.token.length);
		this.#dsmlParamName = "";
		this.#dsmlParamIsString = true;
		this.#dsmlParamRaw = "";
		this.#state = "dsmlInvoke";
		return true;
	}

	#matchPrefix(fw: string, ascii: string): string | undefined {
		return this.#buffer.startsWith(fw) ? fw : this.#buffer.startsWith(ascii) ? ascii : undefined;
	}

	#waitDsml(kind: "invoke" | "parameter", tokens: readonly string[]): boolean {
		return (
			((this.#buffer.startsWith(`<｜DSML｜${kind}`) || this.#buffer.startsWith(`<|DSML|${kind}`)) &&
				!this.#buffer.includes(">")) ||
			partialSuffixOverlapAny(this.#buffer, tokens) === this.#buffer.length
		);
	}

	#resetDsml(): void {
		this.#id = "";
		this.#name = "";
		this.#dsmlArgs = {};
		this.#dsmlParamName = "";
		this.#dsmlParamIsString = true;
		this.#dsmlParamRaw = "";
		this.#rawBlock = "";
	}

	#startTool(name: string, events: InbandScanEvent[]): void {
		this.#name = name;
		this.#id = mintToolCallId();
		events.push({ type: "toolStart", id: this.#id, name });
	}

	#streamDsmlParam(chunk: string, events: InbandScanEvent[]): void {
		if (chunk.length === 0) return;
		this.#dsmlParamRaw += chunk;
		this.#rawBlock += chunk;
		events.push({ type: "toolArgDelta", id: this.#id, name: this.#name, key: this.#dsmlParamName, delta: chunk });
	}

	#skipWs(): string {
		let i = 0;
		while (i < this.#buffer.length && /\s/.test(this.#buffer[i]!)) i++;
		const skipped = this.#buffer.slice(0, i);
		if (i > 0) this.#buffer = this.#buffer.slice(i);
		return skipped;
	}

	#findOutsideToken(final: boolean): DeepSeekTokenMatch | number | undefined {
		const literal = findEarliestToken(this.#buffer, OUTSIDE_TOKENS, true);
		let template = findDeepSeekTemplateToken(this.#buffer, outsideTemplateTokens);
		while (template && template.raw !== template.token && (!literal || template.index < literal.index)) {
			const code = { ...this.#code };
			stepCode(code, this.#buffer.slice(0, template.index), 0, false, false);
			const fence = settleFence(code.fence, code.run);
			if (fence === 0) break;
			if (fence < 3) {
				const probe: CodeState = { fence, run: 0, newline: false };
				const closes = stepCode(probe, this.#buffer, template.index + template.raw.length, true, final);
				if (closes === undefined) {
					this.#inlineProbe = probe;
					return template.index;
				}
				if (!closes) break;
			}
			template = findDeepSeekTemplateToken(
				this.#buffer,
				outsideTemplateTokens,
				template.index + template.raw.length,
			);
		}
		if (template && (!literal || template.index < literal.index)) return template;
		return literal && { token: literal.token, raw: literal.token, index: literal.index };
	}

	#matchDsmlOpen(
		kind: "invoke" | "parameter",
	): { name: string; stringAttr: string | undefined; raw: string } | undefined {
		if (!this.#buffer.startsWith(`<｜DSML｜${kind}`) && !this.#buffer.startsWith(`<|DSML|${kind}`)) return undefined;
		const end = this.#buffer.indexOf(">");
		if (end === -1) return undefined;
		const raw = this.#buffer.slice(0, end + 1);
		const name = /\sname="([^"]*)"/.exec(raw)?.[1];
		if (name === undefined) return undefined;
		this.#buffer = this.#buffer.slice(end + 1);
		return { name, stringAttr: /\sstring="(true|false)"/.exec(raw)?.[1], raw };
	}

	#resetTool(next: State = "outside"): void {
		this.#state = next;
		this.#id = "";
		this.#name = "";
		this.#rawBlock = "";
	}
}

export function buildDeepSeekDefinition(): DialectDefinition {
	const renderToolCall = (call: ToolCall, _options: DialectRenderOptions = {}): string =>
		`${DEEPSEEK_TOOL_CALL_BEGIN}${call.name}${DEEPSEEK_TOOL_SEPARATOR}${stringifyJson(call.arguments)}${DEEPSEEK_TOOL_CALL_END}`;
	const renderAssistantToolCalls = (calls: readonly ToolCall[], options: DialectRenderOptions = {}): string =>
		calls.length === 0
			? ""
			: `${DEEPSEEK_TOOL_CALLS_BEGIN}${calls.map(c => renderToolCall(c, options)).join("")}${DEEPSEEK_TOOL_CALLS_END}`;
	const renderToolResults = (results: readonly DialectToolResult[]): string =>
		results.map(r => `${TOOL_OUTPUT_BEGIN}${r.text}${TOOL_OUTPUT_END}`).join("\n");
	const renderThinking = (text: string): string => (text ? `${THINK_OPEN}\n${text}\n${THINK_CLOSE}` : "");
	return {
		dialect: "deepseek",
		prompt: dialectPrompt,
		createScanner: options => new DeepSeekInbandScanner(options),
		renderToolCall,
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: (messages, options = {}) => {
			if (messages.length === 0) return "";
			let out = BOS;
			walkTranscript(messages, {
				onAssistant: p => {
					out += `${ASSISTANT}${renderThinking(p.thinking)}${p.text}${renderAssistantToolCalls(p.toolCalls, options)}${EOS}`;
				},
				onToolResults: results => {
					out += renderToolResults(results);
				},
				onText: (role, text) => {
					out += `${role === "developer" ? "" : USER}${text}`;
				},
			});
			return out;
		},
	};
}

export default buildDeepSeekDefinition;
