import type {
	AssistantMessage,
	AssistantMessageEventStream as AssistantMessageEventStreamType,
	TextContent,
	ThinkingContent,
	ToolCall,
} from "../types";
import { type StreamingPartialJsonCarrier, syncToolCallSymbols } from "../utils/block-symbols";
import { AssistantMessageEventStream } from "../utils/event-stream";
import { INVALID_ARGUMENTS_RAW_LIMIT, invalidToolCallArguments } from "../utils/tool-call-arguments";
import { buildStringArgsResolver } from "./coercion";
import { createInbandScanner } from "./factory";
import { findEarliestToken } from "./scan-utils";
import type { Dialect, InbandScanEvent, InbandScanner, InbandTool } from "./types";

const RESPONSE_OPEN_TOKENS: Record<Dialect, readonly string[]> = {
	glm: ["<tool_response>"],
	hermes: ["<tool_response>"],
	kimi: ["<|im_system|>"],
	xml: ["<tool_response>"],
	anthropic: ["<function_results>", "<tool_response>"],
	minimax: ["<function_results>", "<tool_response>"],
	deepseek: ["<｜tool▁outputs▁begin｜>", "<｜tool▁output▁begin｜>"],
	harmony: ["<|start|>functions."],
	qwen3: ["<tool_response>"],
	gemini: ["```tool_outputs"],
	gemma: ["<|tool_response>"],
};

type StreamingToolCall = ToolCall & StreamingPartialJsonCarrier;

function cloneToolCall(source: StreamingToolCall): StreamingToolCall {
	const block: StreamingToolCall = {
		type: "toolCall",
		id: source.id,
		name: source.name,
		arguments: source.arguments,
		...(source.rawBlock !== undefined ? { rawBlock: source.rawBlock } : {}),
	};
	syncToolCallSymbols(block, source);
	return block;
}

function syncToolCall(target: StreamingToolCall, source: StreamingToolCall): void {
	target.id = source.id;
	target.name = source.name;
	target.arguments = source.arguments;
	target.rawBlock = source.rawBlock;
	syncToolCallSymbols(target, source);
}

const isNamedCall = (source: StreamingToolCall | undefined): source is StreamingToolCall =>
	source !== undefined && source.name.trim().length > 0;

export function parseInbandToolMessage(
	message: AssistantMessage,
	dialect: Dialect,
	tools: readonly InbandTool[],
): AssistantMessage {
	const projector = new InbandStreamProjector(new AssistantMessageEventStream(), tools, dialect, message, false);
	for (const block of message.content) {
		if (block.type === "text") projector.text(block.text);
		else projector.keep(block);
	}
	return projector.finish(message, false);
}

export function wrapInbandToolStream(
	inner: AssistantMessageEventStreamType,
	tools: readonly InbandTool[],
	dialect: Dialect,
	onAbort?: () => void,
	abortOnFabrication = true,
): AssistantMessageEventStreamType {
	const out = new AssistantMessageEventStream();
	void (async () => {
		try {
			let projector: InbandStreamProjector | undefined;
			for await (const event of inner) {
				switch (event.type) {
					case "start":
						projector = new InbandStreamProjector(out, tools, dialect, event.partial, true);
						break;
					case "thinking_start":
						projector?.thinkingStart();
						break;
					case "thinking_delta":
						projector?.thinkingDelta(event.delta);
						break;
					case "thinking_end":
						projector?.thinkingEnd();
						break;
					case "image_end":
						projector?.keep(event.content);
						break;
					case "text_delta":
						if (projector?.text(event.delta) && abortOnFabrication) {
							projector.finish(event.partial, true);
							onAbort?.();
							return;
						}
						break;
					case "toolcall_start":
					case "toolcall_delta": {
						const src = event.partial.content[event.contentIndex];
						const call = src?.type === "toolCall" ? src : undefined;
						if (event.type === "toolcall_start") projector?.nativeToolStart(event.contentIndex, call);
						else projector?.nativeToolDelta(event.contentIndex, event.delta, call);
						break;
					}
					case "toolcall_end":
						projector?.nativeToolEnd(event.contentIndex, event.toolCall);
						break;
					case "done":
						(projector ?? new InbandStreamProjector(out, tools, dialect, event.message, true)).finish(
							event.message,
							true,
						);
						return;
					case "error":
						out.push(event);
						return;
				}
			}
		} catch (err) {
			out.fail(err);
		}
	})();
	return out;
}

class InbandStreamProjector {
	readonly #out: AssistantMessageEventStream;
	readonly #scanner: InbandScanner;
	readonly #emit: boolean;
	readonly #responseTokens: readonly string[];
	readonly #responseOverlap: number;
	#partial: AssistantMessage;
	#text: number | undefined;
	#thinking: number | undefined;
	#toolBlocks = new Map<string, { index: number; block: ToolCall; currentKey?: string; rawValue: string }>();
	#nativeBlocks = new Map<number, { index: number; block: StreamingToolCall }>();
	/** First real call locks the channel so native and in-band never double-dispatch. */
	#toolChannel: "native" | "inband" | undefined;
	#fedLen = 0;
	#stopped = false;
	#responsePending = "";
	#scannerTail = "";

	constructor(
		out: AssistantMessageEventStream,
		tools: readonly InbandTool[],
		dialect: Dialect,
		seed: AssistantMessage,
		emit: boolean,
	) {
		this.#out = out;
		this.#emit = emit;
		this.#scanner = createInbandScanner(dialect, {
			tools,
			stringArgs: buildStringArgsResolver(tools),
			parseThinking: true,
		});
		this.#responseTokens = RESPONSE_OPEN_TOKENS[dialect];
		this.#responseOverlap = Math.max(0, ...this.#responseTokens.map(t => t.length - 1));
		this.#partial = { ...seed, content: [] };
		if (emit) this.#out.push({ type: "start", partial: this.#partial });
	}

	keep(block: AssistantMessage["content"][number]): void {
		this.#closeText();
		this.#closeThinking();
		this.#partial.content.push(block);
		if (this.#emit && block.type === "image") {
			this.#out.push({
				type: "image_end",
				contentIndex: this.#partial.content.length - 1,
				content: block,
				partial: this.#partial,
			});
		}
	}

	nativeToolStart(srcIndex: number, source: StreamingToolCall | undefined): void {
		if (this.#stopped || !isNamedCall(source) || this.#toolChannel === "inband") return;
		this.#toolChannel = "native";
		this.#closeText();
		this.#closeThinking();
		const block = cloneToolCall(source);
		this.#partial.content.push(block);
		const index = this.#partial.content.length - 1;
		this.#nativeBlocks.set(srcIndex, { index, block });
		if (this.#emit) this.#out.push({ type: "toolcall_start", contentIndex: index, partial: this.#partial });
	}

	nativeToolDelta(srcIndex: number, delta: string, source: StreamingToolCall | undefined): void {
		if (this.#stopped) return;
		let entry = this.#nativeBlocks.get(srcIndex);
		if (!entry && isNamedCall(source) && this.#toolChannel !== "inband") {
			this.nativeToolStart(srcIndex, source);
			entry = this.#nativeBlocks.get(srcIndex);
		}
		if (!entry) return;
		if (source) syncToolCall(entry.block, source);
		if (this.#emit)
			this.#out.push({ type: "toolcall_delta", contentIndex: entry.index, delta, partial: this.#partial });
	}

	nativeToolEnd(srcIndex: number, toolCall: ToolCall): void {
		if (this.#stopped) return;
		const entry = this.#nativeBlocks.get(srcIndex);
		if (entry) {
			syncToolCall(entry.block, toolCall);
			if (this.#emit)
				this.#out.push({
					type: "toolcall_end",
					contentIndex: entry.index,
					toolCall: entry.block,
					partial: this.#partial,
				});
			this.#nativeBlocks.delete(srcIndex);
			return;
		}
		if (!isNamedCall(toolCall) || this.#toolChannel === "inband") return;
		this.#toolChannel = "native";
		this.#closeText();
		this.#closeThinking();
		const block = cloneToolCall(toolCall);
		this.#partial.content.push(block);
		const index = this.#partial.content.length - 1;
		if (this.#emit) {
			this.#out.push({ type: "toolcall_start", contentIndex: index, partial: this.#partial });
			this.#out.push({ type: "toolcall_end", contentIndex: index, toolCall: block, partial: this.#partial });
		}
	}

	text(delta: string): boolean {
		if (this.#stopped) return true;
		this.#fedLen += delta.length;
		const combined = this.#responsePending + delta;
		const found = findEarliestToken(combined, this.#responseTokens);
		if (found) {
			this.#responsePending = "";
			this.#apply(this.#feedScanner(combined.slice(0, found.index)));
			this.#stopped = true;
			return true;
		}
		if (combined.length <= this.#responseOverlap) {
			this.#responsePending = combined;
			return false;
		}
		const emitLength = combined.length - this.#responseOverlap;
		this.#responsePending = combined.slice(emitLength);
		this.#apply(this.#feedScanner(combined.slice(0, emitLength)));
		return false;
	}

	thinkingStart(): void {
		if (this.#stopped) return;
		this.#closeText();
		if (this.#thinking !== undefined) return;
		this.#partial.content.push({ type: "thinking", thinking: "" });
		this.#thinking = this.#partial.content.length - 1;
		if (this.#emit) this.#out.push({ type: "thinking_start", contentIndex: this.#thinking, partial: this.#partial });
	}

	thinkingDelta(delta: string): void {
		if (this.#stopped) return;
		if (this.#thinking === undefined) this.thinkingStart();
		if (this.#thinking === undefined) return;
		(this.#partial.content[this.#thinking] as ThinkingContent).thinking += delta;
		if (this.#emit)
			this.#out.push({ type: "thinking_delta", contentIndex: this.#thinking, delta, partial: this.#partial });
	}

	thinkingEnd(): void {
		this.#closeThinking();
	}

	finish(message: AssistantMessage, emitDone: boolean): AssistantMessage {
		let fullText = "";
		for (const block of message.content) if (block.type === "text") fullText += block.text;
		if (!this.#stopped && fullText.length > this.#fedLen) this.text(fullText.slice(this.#fedLen));
		if (!this.#stopped && this.#responsePending.length > 0) {
			this.#apply(this.#feedScanner(this.#responsePending));
			this.#responsePending = "";
		}
		this.#apply(this.#scanner.flush());
		for (const entry of this.#toolBlocks.values()) {
			entry.block.arguments = invalidToolCallArguments(this.#scannerTail, "Incomplete in-band tool call");
			if (this.#emit)
				this.#out.push({
					type: "toolcall_end",
					contentIndex: entry.index,
					toolCall: entry.block,
					partial: this.#partial,
				});
		}
		this.#toolBlocks.clear();
		this.#closeText();
		this.#closeThinking();
		const hasTools = this.#partial.content.some(b => b.type === "toolCall");
		const reason =
			hasTools && message.stopReason !== "length" ? "toolUse" : message.stopReason === "length" ? "length" : "stop";
		const finalMessage: AssistantMessage = { ...message, content: this.#partial.content, stopReason: reason };
		if (emitDone) this.#out.push({ type: "done", reason, message: finalMessage });
		return finalMessage;
	}

	#feedScanner(text: string): InbandScanEvent[] {
		this.#scannerTail = (this.#scannerTail + text).slice(-INVALID_ARGUMENTS_RAW_LIMIT);
		return this.#scanner.feed(text);
	}

	#apply(events: InbandScanEvent[]): void {
		for (const ev of events) {
			if (ev.type === "text") this.#emitText(ev.text);
			else if (ev.type === "thinkingStart") this.thinkingStart();
			else if (ev.type === "thinkingDelta") this.thinkingDelta(ev.delta);
			else if (ev.type === "thinkingEnd") this.thinkingEnd();
			else if (ev.type === "toolStart") this.#beginTool(ev.id, ev.name);
			else if (ev.type === "toolArgDelta") {
				const entry = this.#ensureTool(ev.id, ev.name);
				if (!entry) continue;
				if (entry.currentKey !== ev.key) {
					entry.currentKey = ev.key;
					const cur = entry.block.arguments[ev.key];
					entry.rawValue = typeof cur === "string" ? cur : "";
				}
				entry.rawValue += ev.delta;
				entry.block.arguments[ev.key] = entry.rawValue;
				if (this.#emit)
					this.#out.push({
						type: "toolcall_delta",
						contentIndex: entry.index,
						delta: ev.delta,
						partial: this.#partial,
					});
			} else if (ev.type === "toolEnd") {
				const entry = this.#ensureTool(ev.id, ev.name);
				if (!entry) continue;
				entry.block.name = ev.name;
				entry.block.arguments = ev.arguments;
				if (ev.rawBlock !== undefined) entry.block.rawBlock = ev.rawBlock;
				if (this.#emit)
					this.#out.push({
						type: "toolcall_end",
						contentIndex: entry.index,
						toolCall: entry.block,
						partial: this.#partial,
					});
				this.#toolBlocks.delete(ev.id);
			}
		}
	}

	#emitText(text: string): void {
		if (text.length === 0) return;
		this.#closeThinking();
		if (this.#text === undefined) {
			this.#partial.content.push({ type: "text", text: "" });
			this.#text = this.#partial.content.length - 1;
			if (this.#emit) this.#out.push({ type: "text_start", contentIndex: this.#text, partial: this.#partial });
		}
		(this.#partial.content[this.#text] as TextContent).text += text;
		if (this.#emit)
			this.#out.push({ type: "text_delta", contentIndex: this.#text, delta: text, partial: this.#partial });
	}

	#closeBlock(kind: "text" | "thinking"): void {
		const idx = kind === "text" ? this.#text : this.#thinking;
		if (idx === undefined) return;
		if (kind === "text") {
			if (this.#emit)
				this.#out.push({
					type: "text_end",
					contentIndex: idx,
					content: (this.#partial.content[idx] as TextContent).text,
					partial: this.#partial,
				});
			this.#text = undefined;
		} else {
			if (this.#emit)
				this.#out.push({
					type: "thinking_end",
					contentIndex: idx,
					content: (this.#partial.content[idx] as ThinkingContent).thinking,
					partial: this.#partial,
				});
			this.#thinking = undefined;
		}
	}

	#closeText(): void {
		this.#closeBlock("text");
	}

	#closeThinking(): void {
		this.#closeBlock("thinking");
	}

	#beginTool(id: string, name: string): void {
		if (this.#toolChannel === "native") return;
		this.#toolChannel = "inband";
		this.#closeText();
		this.#closeThinking();
		if (this.#toolBlocks.has(id)) return;
		const block: ToolCall = { type: "toolCall", id, name, arguments: {} };
		this.#partial.content.push(block);
		const entry = { index: this.#partial.content.length - 1, block, rawValue: "" };
		this.#toolBlocks.set(id, entry);
		if (this.#emit) this.#out.push({ type: "toolcall_start", contentIndex: entry.index, partial: this.#partial });
	}

	#ensureTool(id: string, name: string) {
		let entry = this.#toolBlocks.get(id);
		if (!entry) {
			this.#beginTool(id, name);
			entry = this.#toolBlocks.get(id);
		}
		return entry;
	}
}
