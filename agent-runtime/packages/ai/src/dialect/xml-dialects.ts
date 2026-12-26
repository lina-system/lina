import { escapeXmlText } from "@lina-agent-runtime/utils";
import type { ToolCall } from "../types";
import anthropicPrompt from "./anthropic.md" with { type: "text" };
import {
	buildArgShapes,
	buildStringArgsResolver,
	decodeValue,
	mintToolCallId,
	partialSuffixOverlap,
	partialSuffixOverlapAny,
} from "./coercion";
import { DeepSeekInbandScanner } from "./deepseek";
import glmPrompt from "./glm.md" with { type: "text" };
import minimaxPrompt from "./minimax.md" with { type: "text" };
import {
	renderDelimitedThinking,
	renderInvoke,
	renderInvokes,
	renderLegacyTextTranscript,
	renderToolResponseResults,
	stringifyJson,
	type ToolResultRenderer,
	walkTranscript,
} from "./rendering";
import { BufferedScanner, decodeValueWithRepair, FramedScanner } from "./scan-utils";
import { ThinkingBlock } from "./thinking-block";
import type {
	DialectDefinition,
	DialectRenderOptions,
	DialectToolResult,
	InbandScanEvent,
	InbandScanner,
	InbandScannerOptions,
} from "./types";
import xmlPrompt from "./xml.md" with { type: "text" };

const MAX_PARTIAL_TAG_LENGTH = 256;
const MAX_PARAMETER_VALUE_LENGTH = 1_000_000;
const WRAPPER_TAGS: ReadonlySet<string> = new Set(["function_calls", "tool_calls"]);
const MINIMAX_WRAPPER_TAGS: ReadonlySet<string> = new Set(["tool_call"]);
const THINKING_TAGS: ReadonlySet<string> = new Set(["thinking", "think", "scratchpad"]);
const ANTHROPIC_THINK_PREFIXES = [
	"<thinking",
	"</thinking",
	"<think",
	"</think",
	"<scratchpad",
	"</scratchpad",
	"<antml:thinking",
	"</antml:thinking",
	"<antml:think",
	"</antml:think",
	"<antml:scratchpad",
	"</antml:scratchpad",
] as const;
const ANTHROPIC_BASE_PREFIXES = [
	"<function_calls",
	"</function_calls",
	"<tool_calls",
	"</tool_calls",
	"<invoke",
	"</invoke",
	"<parameter",
	"</parameter",
	"<antml:function_calls",
	"</antml:function_calls",
	"<antml:tool_calls",
	"</antml:tool_calls",
	"<antml:invoke",
	"</antml:invoke",
	"<antml:parameter",
	"</antml:parameter",
] as const;
const MINIMAX_BASE_PREFIXES = [
	"<minimax:tool_call",
	"</minimax:tool_call",
	"<tool_call",
	"</tool_call",
	"<invoke",
	"</invoke",
	"<parameter",
	"</parameter",
] as const;

interface ParsedTag {
	readonly raw: string;
	readonly localName: string;
	readonly prefix: string;
	readonly closing: boolean;
	readonly selfClosing: boolean;
	readonly attrs: ReadonlyMap<string, string>;
}

class AnthropicScanner extends BufferedScanner {
	#state: "outside" | "section" | "invoke" | "parameter" | "thinking" = "outside";
	#returnState: "outside" | "section" = "outside";
	#afterThinking: "outside" | "section" = "outside";
	#id = "";
	#name = "";
	#args: Record<string, unknown> = {};
	#started = false;
	#paramName = "";
	#paramValue = "";
	#paramString: boolean | undefined;
	#paramTruncated = false;
	#paramClosePrefixes: readonly string[] = [];
	#rawBlock = "";
	#thinkingTag = "";
	#thinkingClosePrefixes: readonly string[] = [];
	readonly #thinking = new ThinkingBlock();
	readonly #wrapperTags: ReadonlySet<string>;
	readonly #basePrefixes: readonly string[];
	readonly #allPrefixes: readonly string[];
	readonly #stringArgs: (toolName: string) => ReadonlySet<string>;
	readonly #parseThinking: boolean;

	constructor(options: InbandScannerOptions, minimax: boolean) {
		super();
		this.#wrapperTags = minimax ? MINIMAX_WRAPPER_TAGS : WRAPPER_TAGS;
		this.#basePrefixes = minimax ? MINIMAX_BASE_PREFIXES : ANTHROPIC_BASE_PREFIXES;
		this.#allPrefixes = [...this.#basePrefixes, ...ANTHROPIC_THINK_PREFIXES];
		this.#stringArgs = options.stringArgs ?? buildStringArgsResolver(options.tools);
		this.#parseThinking = options.parseThinking === true;
	}

	override consume(final: boolean): InbandScanEvent[] {
		const events: InbandScanEvent[] = [];
		const mainPrefixes = this.#parseThinking ? this.#allPrefixes : this.#basePrefixes;
		while (this.buffer.length > 0) {
			const state = this.#state;
			const prefixes =
				state === "parameter"
					? this.#paramClosePrefixes
					: state === "thinking"
						? this.#thinkingClosePrefixes
						: mainPrefixes;
			const lt = this.buffer.indexOf("<");
			if (lt !== 0) {
				const text = lt === -1 ? this.buffer : this.buffer.slice(0, lt);
				this.buffer = lt === -1 ? "" : this.buffer.slice(lt);
				if (!this.#onText(text, lt === -1, final, events)) break;
				continue;
			}
			const gt = this.buffer.indexOf(">");
			if (gt === -1) {
				if (
					!final &&
					this.buffer.length <= MAX_PARTIAL_TAG_LENGTH &&
					prefixes.some(p => p.startsWith(this.buffer) || this.buffer.startsWith(p))
				) {
					break;
				}
				if (!this.#onTag(undefined, final, events)) break;
				continue;
			}
			if (!this.#onTag(parseTag(this.buffer.slice(0, gt + 1)), final, events)) break;
		}
		if (final && this.#state !== "outside") {
			if (this.#state === "thinking") this.#finishThinking(events);
			else this.#resetCall(this.#returnState);
			this.#state = "outside";
			this.buffer = "";
		}
		return events;
	}

	#onText(text: string, eof: boolean, final: boolean, events: InbandScanEvent[]): boolean {
		const state = this.#state;
		if (state === "outside") {
			if (text.length > 0) events.push({ type: "text", text });
			return !eof;
		}
		if (state === "section") return !eof;
		if (state === "invoke") {
			// Only drop on flush when no `<` remains; mid-buffer segments keep
			// swallowing so trailing markup cannot re-enter `outside` as text.
			if (eof && final) {
				this.#resetCall(this.#returnState);
				return false;
			}
			this.#rawBlock += text;
			return !eof;
		}
		if (state === "parameter") {
			if (eof && final) {
				this.#resetCall(this.#returnState);
				this.buffer = "";
				return false;
			}
			this.#appendParam(text, events);
			this.#rawBlock += text;
			return !eof;
		}
		this.#thinking.append(text, events);
		if (eof && final) {
			this.#finishThinking(events);
			return false;
		}
		return !eof;
	}

	#onTag(tag: ParsedTag | undefined, final: boolean, events: InbandScanEvent[]): boolean {
		const state = this.#state;
		if (state === "parameter") {
			if (tag?.closing && tag.localName === "parameter") {
				this.#rawBlock += tag.raw;
				this.buffer = this.buffer.slice(tag.raw.length);
				this.#finishParameter();
				return true;
			}
			if (final && !tag) {
				this.#resetCall(this.#returnState);
				this.buffer = "";
				return false;
			}
			const ch = this.buffer[0]!;
			this.#appendParam(ch, events);
			this.#rawBlock += ch;
			this.buffer = this.buffer.slice(1);
			return true;
		}
		if (state === "thinking") {
			if (tag?.closing && tag.localName === this.#thinkingTag) {
				this.buffer = this.buffer.slice(tag.raw.length);
				this.#finishThinking(events);
				return true;
			}
			if (final && !tag) {
				this.#thinking.append(this.buffer, events);
				this.buffer = "";
				this.#finishThinking(events);
				return false;
			}
			this.#thinking.append(this.buffer[0]!, events);
			this.buffer = this.buffer.slice(1);
			return true;
		}
		if (!tag) {
			const ch = this.buffer[0]!;
			this.buffer = this.buffer.slice(1);
			if (state === "outside") events.push({ type: "text", text: ch });
			else if (state === "invoke") this.#rawBlock += ch;
			return true;
		}
		if (state === "outside") {
			if (!tag.closing && this.#wrapperTags.has(tag.localName)) {
				this.buffer = this.buffer.slice(tag.raw.length);
				this.#state = "section";
			} else if (!tag.closing && tag.localName === "invoke") {
				this.buffer = this.buffer.slice(tag.raw.length);
				this.#startInvoke(tag, "outside", events);
			} else if (this.#parseThinking && !tag.closing && THINKING_TAGS.has(tag.localName)) {
				this.buffer = this.buffer.slice(tag.raw.length);
				this.#startThinking(tag, "outside", events);
			} else if (tag.closing && this.#wrapperTags.has(tag.localName)) {
				this.buffer = this.buffer.slice(tag.raw.length);
			} else {
				events.push({ type: "text", text: this.buffer[0]! });
				this.buffer = this.buffer.slice(1);
			}
			return true;
		}
		this.buffer = this.buffer.slice(tag.raw.length);
		if (state === "section") {
			if (tag.closing && this.#wrapperTags.has(tag.localName)) this.#state = "outside";
			else if (!tag.closing && tag.localName === "invoke") this.#startInvoke(tag, "section", events);
			else if (this.#parseThinking && !tag.closing && THINKING_TAGS.has(tag.localName))
				this.#startThinking(tag, "section", events);
			return true;
		}
		this.#rawBlock += tag.raw;
		if (tag.closing && tag.localName === "invoke") {
			if (this.#started)
				events.push({
					type: "toolEnd",
					id: this.#id,
					name: this.#name,
					arguments: this.#args,
					rawBlock: this.#rawBlock,
				});
			this.#resetCall(this.#returnState);
		} else if (!tag.closing && tag.localName === "parameter") {
			this.#paramName = tag.attrs.get("name")?.trim() ?? "";
			this.#paramValue = "";
			this.#paramTruncated = false;
			const s = tag.attrs.get("string")?.trim().toLowerCase();
			this.#paramString = s === undefined ? undefined : !(s === "false" || s === "0" || s === "no");
			this.#paramClosePrefixes = closePrefixes("parameter", tag.prefix);
			this.#state = "parameter";
			if (tag.selfClosing) this.#finishParameter();
		}
		return true;
	}

	#startInvoke(tag: ParsedTag, returnState: "outside" | "section", events: InbandScanEvent[]): void {
		this.#returnState = returnState;
		this.#id = mintToolCallId();
		this.#name = tag.attrs.get("name")?.trim() ?? "";
		this.#args = {};
		this.#rawBlock = tag.raw;
		this.#started = this.#name.length > 0;
		this.#state = "invoke";
		if (this.#started) events.push({ type: "toolStart", id: this.#id, name: this.#name });
	}

	#appendParam(delta: string, events: InbandScanEvent[]): void {
		const remaining = MAX_PARAMETER_VALUE_LENGTH - this.#paramValue.length;
		const accepted = remaining > 0 ? delta.slice(0, remaining) : "";
		if (accepted.length > 0) {
			this.#paramValue += accepted;
			if (this.#started && this.#paramName.length > 0) {
				events.push({
					type: "toolArgDelta",
					id: this.#id,
					name: this.#name,
					key: this.#paramName,
					delta: accepted,
				});
			}
		}
		if (delta.length > remaining) this.#paramTruncated = true;
	}

	#finishParameter(): void {
		if (this.#paramName.length > 0) {
			const value = this.#paramTruncated
				? `${this.#paramValue}\n…[parameter truncated: exceeded ${MAX_PARAMETER_VALUE_LENGTH} bytes]`
				: this.#paramValue;
			this.#args[this.#paramName] = decodeValueWithRepair(
				value,
				this.#paramString ?? this.#stringArgs(this.#name).has(this.#paramName),
			);
		}
		this.#paramName = "";
		this.#paramValue = "";
		this.#paramString = undefined;
		this.#paramTruncated = false;
		this.#paramClosePrefixes = [];
		this.#state = "invoke";
	}

	#startThinking(tag: ParsedTag, after: "outside" | "section", events: InbandScanEvent[]): void {
		this.#afterThinking = after;
		this.#thinkingTag = tag.localName;
		this.#thinkingClosePrefixes = closePrefixes(tag.localName, tag.prefix);
		this.#state = "thinking";
		this.#thinking.start(events);
		if (tag.selfClosing) this.#finishThinking(events);
	}

	#finishThinking(events: InbandScanEvent[]): void {
		this.#thinking.end(events);
		this.#thinkingTag = "";
		this.#thinkingClosePrefixes = [];
		this.#state = this.#afterThinking;
		this.#afterThinking = "outside";
	}

	#resetCall(nextState: "outside" | "section"): void {
		this.#id = "";
		this.#name = "";
		this.#args = {};
		this.#started = false;
		this.#paramName = "";
		this.#paramValue = "";
		this.#paramString = undefined;
		this.#paramTruncated = false;
		this.#paramClosePrefixes = [];
		this.#rawBlock = "";
		this.#state = nextState;
	}
}

function parseTag(raw: string): ParsedTag | undefined {
	const match = /^<\s*(\/?)\s*(?:([A-Za-z_][\w.-]*):)?([A-Za-z_][\w.-]*)([^>]*)>$/s.exec(raw);
	if (!match) return undefined;
	const attrsText = match[4] ?? "";
	const attrs = new Map<string, string>();
	for (const m of attrsText.matchAll(/([A-Za-z_:][\w:.-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'<>/=]+))/g)) {
		const rawName = m[1]!;
		const colon = rawName.lastIndexOf(":");
		attrs.set((colon === -1 ? rawName : rawName.slice(colon + 1)).toLowerCase(), m[2] ?? m[3] ?? m[4] ?? "");
	}
	return {
		raw,
		localName: match[3]!.toLowerCase(),
		prefix: match[2] ?? "",
		closing: match[1] === "/",
		selfClosing: match[1] !== "/" && /\/\s*$/.test(attrsText),
		attrs,
	};
}

const closePrefixes = (localName: string, prefix: string): readonly string[] =>
	prefix.length === 0 || prefix === "antml"
		? [`</${localName}`, `</antml:${localName}`]
		: [`</${prefix}:${localName}`, `</${localName}`, `</antml:${localName}`];

function renderFunctionResults(results: readonly DialectToolResult[]): string {
	const body = results
		.map(r => {
			const tag = r.isError ? "error" : "result";
			const stream = r.isError ? "stderr" : "stdout";
			return `<${tag}>\n<tool_name>${escapeXmlText(r.name)}</tool_name>\n<${stream}>${r.text}</${stream}>\n</${tag}>`;
		})
		.join("\n");
	return `<function_results>\n${body}\n</function_results>`;
}

function buildInvokeDefinition(
	dialect: "anthropic" | "minimax" | "xml",
	prompt: string,
	wrapperTag: string | undefined,
	renderToolResults: ToolResultRenderer,
): DialectDefinition {
	const renderAssistantToolCalls = (calls: readonly ToolCall[], options: DialectRenderOptions = {}): string => {
		if (wrapperTag === undefined) return renderInvokes(calls, options.tools ?? []);
		return calls.length === 0
			? ""
			: `<${wrapperTag}>\n${renderInvokes(calls, options.tools ?? [])}\n</${wrapperTag}>`;
	};
	const renderThinking = (text: string): string => renderDelimitedThinking("<thinking>", "</thinking>", text);
	return {
		dialect,
		prompt,
		createScanner: (opts: InbandScannerOptions = {}) =>
			dialect === "xml" && opts.xmlTagset === "dsml"
				? new DeepSeekInbandScanner(opts)
				: new AnthropicScanner(opts, dialect === "minimax"),
		renderToolCall: (call, options = {}) => renderInvoke(call, buildArgShapes(options.tools).get(call.name)),
		renderAssistantToolCalls,
		renderToolResults,
		renderThinking,
		renderTranscript: (messages, options = {}) =>
			renderLegacyTextTranscript(messages, options, {
				renderThinking,
				renderCalls: renderAssistantToolCalls,
				renderResults: renderToolResults,
			}),
	};
}

export const buildAnthropicDefinition = (): DialectDefinition =>
	buildInvokeDefinition("anthropic", anthropicPrompt, "function_calls", renderFunctionResults);
export const buildMinimaxDefinition = (): DialectDefinition =>
	buildInvokeDefinition("minimax", minimaxPrompt, "minimax:tool_call", renderFunctionResults);
export const buildXmlDefinition = (): DialectDefinition =>
	buildInvokeDefinition("xml", xmlPrompt, undefined, renderToolResponseResults);

const G_TOOL_OPEN = "<tool_call>";
const G_TOOL_CLOSE = "</tool_call>";
const G_KEY_OPEN = "<arg_key>";
const G_KEY_CLOSE = "</arg_key>";
const G_VAL_OPEN = "<arg_value>";
const G_VAL_CLOSE = "</arg_value>";
const G_RESP_OPEN = "<tool_response>";
const G_THINK_OPEN = "<think>";
const G_THINK_CLOSE = "</think>";
const G_OUTSIDE_NO_THINK = [
	G_TOOL_OPEN,
	G_KEY_OPEN,
	G_KEY_CLOSE,
	G_VAL_OPEN,
	G_VAL_CLOSE,
	G_RESP_OPEN,
	"</tool_response>",
] as const;
const G_OUTSIDE = [...G_OUTSIDE_NO_THINK, G_THINK_OPEN, G_THINK_CLOSE] as const;
const G_BODY_TAGS = [G_KEY_OPEN, G_TOOL_CLOSE] as const;
const HEAL_WS_MAX = 32;
const HEAL_KEY_MAX = 128;

interface GlmCall {
	id: string;
	name: string;
	stringArgs: ReadonlySet<string>;
	arguments: Record<string, unknown>;
	key: string | null;
	valueRaw: string;
	rawBlock: string;
}

function createGlmScanner(options: InbandScannerOptions): InbandScanner {
	const parseThinking = options.parseThinking !== false;
	const stringArgs = options.stringArgs ?? buildStringArgsResolver(options.tools);
	let sub: "name" | "body" | "key" | "afterkey" | "value" = "name";
	let call: GlmCall | null = null;
	const appendRaw = (text: string): void => {
		if (call && text.length > 0) call.rawBlock += text;
	};
	const skipWs = (scanner: FramedScanner): void => {
		let i = 0;
		while (i < scanner.buffer.length && " \n\t\r".includes(scanner.buffer[i]!)) i++;
		if (i > 0) {
			appendRaw(scanner.buffer.slice(0, i));
			scanner.buffer = scanner.buffer.slice(i);
		}
	};
	const beginCall = (rawName: string, events: InbandScanEvent[]): void => {
		const name = rawName.trim();
		if (name.length === 0) {
			call = null;
			return;
		}
		const id = mintToolCallId();
		call = {
			id,
			name,
			stringArgs: stringArgs(name),
			arguments: {},
			key: null,
			valueRaw: "",
			rawBlock: `${G_TOOL_OPEN}${rawName}`,
		};
		events.push({ type: "toolStart", id, name });
	};
	const streamValue = (chunk: string, events: InbandScanEvent[]): void => {
		if (!call || call.key === null || chunk.length === 0) return;
		call.valueRaw += chunk;
		call.rawBlock += chunk;
		events.push({ type: "toolArgDelta", id: call.id, name: call.name, key: call.key, delta: chunk });
	};
	const endValue = (): void => {
		if (!call || call.key === null) return;
		call.arguments[call.key] = call.stringArgs.has(call.key) ? call.valueRaw : decodeValue(call.valueRaw);
		call.key = null;
		call.valueRaw = "";
	};
	const endCall = (events: InbandScanEvent[]): "outside" => {
		if (call)
			events.push({
				type: "toolEnd",
				id: call.id,
				name: call.name,
				arguments: call.arguments,
				rawBlock: call.rawBlock,
			});
		call = null;
		return "outside";
	};
	return new FramedScanner({
		openers: parseThinking ? G_OUTSIDE : G_OUTSIDE_NO_THINK,
		thinkOpen: G_THINK_OPEN,
		thinkClose: G_THINK_CLOSE,
		closeThinkingOnFlush: true,
		onOpener: (scanner, opener) => {
			if (opener === G_TOOL_OPEN) {
				sub = "name";
				return "body";
			}
			if (opener === G_THINK_OPEN && parseThinking) return "thinking";
			if (opener === G_RESP_OPEN) {
				scanner.buffer = "";
				return "stop";
			}
			return "outside";
		},
		onBody: (scanner, final, events) => {
			if (sub === "name") {
				const nl = scanner.buffer.indexOf("\n");
				const key = scanner.buffer.indexOf(G_KEY_OPEN);
				const close = scanner.buffer.indexOf(G_TOOL_CLOSE);
				const at = [nl, key, close].filter(v => v !== -1).sort((a, b) => a - b)[0] ?? -1;
				if (at === -1) {
					if (!final) return "pause";
					beginCall(scanner.buffer, events);
					scanner.buffer = "";
					return endCall(events);
				}
				beginCall(scanner.buffer.slice(0, at), events);
				if (at === nl) {
					appendRaw("\n");
					scanner.buffer = scanner.buffer.slice(at + 1);
					sub = "body";
				} else if (at === key) {
					appendRaw(G_KEY_OPEN);
					scanner.buffer = scanner.buffer.slice(at + G_KEY_OPEN.length);
					sub = "key";
				} else {
					appendRaw(G_TOOL_CLOSE);
					scanner.buffer = scanner.buffer.slice(at + G_TOOL_CLOSE.length);
					return endCall(events);
				}
				return "body";
			}
			if (sub === "body") {
				skipWs(scanner);
				if (scanner.buffer.length === 0) return "pause";
				if (scanner.buffer.startsWith(G_KEY_OPEN)) {
					appendRaw(G_KEY_OPEN);
					scanner.buffer = scanner.buffer.slice(G_KEY_OPEN.length);
					sub = "key";
				} else if (scanner.buffer.startsWith(G_TOOL_CLOSE)) {
					appendRaw(G_TOOL_CLOSE);
					scanner.buffer = scanner.buffer.slice(G_TOOL_CLOSE.length);
					return endCall(events);
				} else if (!final && partialSuffixOverlapAny(scanner.buffer, G_BODY_TAGS) === scanner.buffer.length) {
					return "pause";
				} else {
					appendRaw(scanner.buffer[0]!);
					scanner.buffer = scanner.buffer.slice(1);
				}
				return "body";
			}
			if (sub === "key") {
				const close = scanner.buffer.indexOf(G_KEY_CLOSE);
				if (close === -1) {
					if (!final) return "pause";
					// Swallow the rest of the malformed call instead of re-entering outside.
					call = null;
					scanner.buffer = "";
					return "outside";
				}
				if (call) {
					call.key = scanner.buffer.slice(0, close).trim();
					appendRaw(scanner.buffer.slice(0, close + G_KEY_CLOSE.length));
				}
				scanner.buffer = scanner.buffer.slice(close + G_KEY_CLOSE.length);
				sub = "afterkey";
				return "body";
			}
			if (sub === "afterkey") {
				skipWs(scanner);
				if (scanner.buffer.length === 0) return "pause";
				if (scanner.buffer.startsWith(G_VAL_OPEN)) {
					appendRaw(G_VAL_OPEN);
					scanner.buffer = scanner.buffer.slice(G_VAL_OPEN.length);
					if (call) call.valueRaw = "";
					sub = "value";
				} else if (!final && G_VAL_OPEN.startsWith(scanner.buffer)) {
					return "pause";
				} else {
					appendRaw(scanner.buffer[0]!);
					scanner.buffer = scanner.buffer.slice(1);
				}
				return "body";
			}
			const close = scanner.buffer.indexOf(G_VAL_CLOSE);
			const heal = scanValueHeal(scanner.buffer, close === -1 ? scanner.buffer.length : close);
			if (heal.kind === "heal") {
				streamValue(scanner.buffer.slice(0, heal.valueEnd), events);
				if (heal.trimValue && call) call.valueRaw = call.valueRaw.trimEnd();
				appendRaw(scanner.buffer.slice(heal.valueEnd, heal.resumeAt));
				scanner.buffer = scanner.buffer.slice(heal.resumeAt);
				endValue();
				sub = "body";
				return "body";
			}
			if (close === -1) {
				const hold = final
					? 0
					: Math.max(
							partialSuffixOverlap(scanner.buffer, G_VAL_CLOSE),
							heal.kind === "partial" ? scanner.buffer.length - heal.start : 0,
						);
				streamValue(scanner.buffer.slice(0, scanner.buffer.length - hold), events);
				scanner.buffer = scanner.buffer.slice(scanner.buffer.length - hold);
				if (!final) return "pause";
				// Swallow the rest of the unclosed value instead of re-entering outside.
				call = null;
				scanner.buffer = "";
				return "outside";
			}
			streamValue(scanner.buffer.slice(0, close), events);
			appendRaw(G_VAL_CLOSE);
			scanner.buffer = scanner.buffer.slice(close + G_VAL_CLOSE.length);
			endValue();
			sub = "body";
			return "body";
		},
	});
}

type HealResult =
	| { kind: "none" }
	| { kind: "partial"; start: number }
	| { kind: "heal"; valueEnd: number; resumeAt: number; trimValue: boolean };

function scanValueHeal(text: string, limit: number): HealResult {
	for (let at = text.indexOf("<"); at !== -1 && at < limit; at = text.indexOf("<", at + 1)) {
		const wrong = matchPrefix(text, at, G_KEY_CLOSE);
		if (wrong === "partial") return { kind: "partial", start: at };
		if (wrong === "match") {
			const ws = skipHealWs(text, at + G_KEY_CLOSE.length);
			if (ws === text.length) return { kind: "partial", start: at };
			if (ws !== -1) {
				for (const tag of [G_KEY_OPEN, G_TOOL_CLOSE, G_VAL_CLOSE]) {
					const m = matchPrefix(text, ws, tag);
					if (m === "partial") return { kind: "partial", start: at };
					if (m === "match")
						return {
							kind: "heal",
							valueEnd: at,
							resumeAt: tag === G_VAL_CLOSE ? ws + tag.length : ws,
							trimValue: false,
						};
				}
			}
			continue;
		}
		const nextKey = matchPrefix(text, at, G_KEY_OPEN);
		if (nextKey === "partial") return { kind: "partial", start: at };
		if (nextKey === "none") continue;
		let cur = at + G_KEY_OPEN.length;
		const keyEnd = Math.min(text.length, cur + HEAL_KEY_MAX);
		while (cur < keyEnd && text[cur] !== "<" && text[cur] !== "\n") cur++;
		if (cur === text.length) return { kind: "partial", start: at };
		if (text[cur] !== "<") continue;
		const keyClose = matchPrefix(text, cur, G_KEY_CLOSE);
		if (keyClose === "partial") return { kind: "partial", start: at };
		if (keyClose === "none") continue;
		cur = skipHealWs(text, cur + G_KEY_CLOSE.length);
		if (cur === -1) continue;
		if (cur === text.length) return { kind: "partial", start: at };
		const val = matchPrefix(text, cur, G_VAL_OPEN);
		if (val === "partial") return { kind: "partial", start: at };
		if (val === "match") return { kind: "heal", valueEnd: at, resumeAt: at, trimValue: true };
	}
	return { kind: "none" };
}

function skipHealWs(text: string, from: number): number {
	let at = from;
	while (at < text.length && " \n\t\r".includes(text[at]!)) if (++at - from > HEAL_WS_MAX) return -1;
	return at;
}

function matchPrefix(text: string, at: number, tag: string): "match" | "partial" | "none" {
	const available = Math.min(text.length - at, tag.length);
	for (let k = 0; k < available; k++) if (text.charCodeAt(at + k) !== tag.charCodeAt(k)) return "none";
	return available === tag.length ? "match" : "partial";
}

export function buildGlmDefinition(): DialectDefinition {
	const renderCall = (call: ToolCall, shape: { stringArgs: Set<string> } | undefined): string => {
		let body = `${G_TOOL_OPEN}${call.name}`;
		for (const key in call.arguments) {
			const v = call.arguments[key];
			const rendered = shape?.stringArgs.has(key) && typeof v === "string" ? v : stringifyJson(v);
			body += `\n${G_KEY_OPEN}${key}${G_KEY_CLOSE}\n${G_VAL_OPEN}${rendered}${G_VAL_CLOSE}`;
		}
		return `${body}\n${G_TOOL_CLOSE}`;
	};
	const renderAssistantToolCalls = (calls: readonly ToolCall[], options: DialectRenderOptions = {}): string => {
		const shapes = buildArgShapes(options.tools);
		return calls.map(c => renderCall(c, shapes.get(c.name))).join("\n");
	};
	const renderThinking = (text: string): string => (text ? `${G_THINK_OPEN}\n${text}\n${G_THINK_CLOSE}` : "");
	return {
		dialect: "glm",
		prompt: glmPrompt,
		createScanner: (opts: InbandScannerOptions = {}) => createGlmScanner(opts),
		renderToolCall: (call, options = {}) => renderCall(call, buildArgShapes(options.tools).get(call.name)),
		renderAssistantToolCalls,
		renderToolResults: results => `<observation>\n${renderToolResponseResults(results)}\n</observation>`,
		renderThinking,
		renderTranscript: (messages, options = {}) => {
			if (messages.length === 0) return "";
			let out = "[gMASK]<sop>";
			walkTranscript(messages, {
				onAssistant: p => {
					out += `<|assistant|>\n${p.thinking ? `\n${renderThinking(p.thinking)}` : ""}${p.text}${renderAssistantToolCalls(p.toolCalls, options)}`;
				},
				onToolResults: results => {
					out += `<|observation|>\n${renderToolResponseResults(results)}`;
				},
				onText: (role, text) => {
					out += `<|${role === "developer" ? "system" : role}|>\n${text}`;
				},
			});
			return out;
		},
	};
}
