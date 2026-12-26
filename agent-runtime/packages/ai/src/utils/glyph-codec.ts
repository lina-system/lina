import type {
	AssistantMessage,
	AssistantMessageEvent,
	Context,
	CursorExecHandlers,
	ImageContent,
	Message,
	TextContent,
	ToolCall,
} from "../types";
import { getStreamingPartialJson, setStreamingPartialJson } from "./block-symbols";
import { AssistantMessageEventStream } from "./event-stream";
import glyphNotice from "./glyph-notice.md" with { type: "text" };

const GLYPH_OPEN = "⟦";
const GLYPH_ESCAPE = "⟦E⟧";
const GLYPH_ENCODE_PRECHECK = /[\uE000-\uF8FF\u{F0000}-\u{10FFFD}]|⟦(?=(?:U[0-9a-fA-F]{4,6}|E)⟧)/u;
const GLYPH_ENCODE_PATTERN =
	/([\uE000-\uF8FF\u{F0000}-\u{FFFFD}\u{100000}-\u{10FFFD}])|⟦(?=(?:U[0-9a-fA-F]{4,6}|E)⟧)/gu;
const GLYPH_DECODE_PATTERN = /⟦E⟧|⟦U([0-9a-fA-F]{4,6})⟧/gu;
const GLYPH_PENDING_TAIL = /⟦(?:U[0-9a-fA-F]{0,6}|E)?$/uy;
const kGlyphEncoded = Symbol("provider.context.glyphEncoded");

interface GlyphEncodedContext extends Context {
	[kGlyphEncoded]: true;
}

export interface GlyphCodec {
	context: Context;
	wrap(inner: AssistantMessageEventStream): AssistantMessageEventStream;
	wrapCursorExecHandlers(handlers: CursorExecHandlers): CursorExecHandlers;
	active: boolean;
}

export function encodeGlyphText(text: string): string {
	if (!GLYPH_ENCODE_PRECHECK.test(text)) return text;
	return text.replace(GLYPH_ENCODE_PATTERN, (match, glyph: string | undefined) => {
		if (glyph === undefined) return GLYPH_ESCAPE;
		const cp = glyph.codePointAt(0);
		return cp === undefined ? match : `⟦U${cp.toString(16)}⟧`;
	});
}

export function decodeGlyphText(text: string): string {
	return text.replace(GLYPH_DECODE_PATTERN, (token, hex: string | undefined) => {
		if (token === GLYPH_ESCAPE) return GLYPH_OPEN;
		const cp = Number.parseInt(hex ?? "", 16);
		return cp > 0x10ffff ? token : String.fromCodePoint(cp);
	});
}

const appendGlyphNotice = (text: string): string => `${text}\n\n${glyphNotice}`;

/** Encode a context for the provider wire without mutating stored history. */
export function applyGlyphCodec(context: Context): GlyphCodec {
	if (kGlyphEncoded in context) {
		return { context, wrap: inner => inner, wrapCursorExecHandlers: handlers => handlers, active: false };
	}
	let active = false;
	let noticeAdded = false;
	let systemPrompt = context.systemPrompt;
	let tools = context.tools;
	let messages = context.messages;

	const rawSystem = context.systemPrompt;
	const sourceSystem = typeof rawSystem === "string" ? [rawSystem] : rawSystem;
	if (sourceSystem !== undefined) {
		let out = sourceSystem;
		for (let i = 0; i < sourceSystem.length; i++) {
			const encoded = encodeGlyphText(sourceSystem[i]);
			if (encoded === sourceSystem[i]) continue;
			active = true;
			if (out === sourceSystem) out = [...sourceSystem];
			out[i] = noticeAdded ? encoded : appendGlyphNotice(encoded);
			noticeAdded = true;
		}
		systemPrompt = out;
	}
	if (context.tools !== undefined) {
		let out = context.tools;
		for (let i = 0; i < context.tools.length; i++) {
			const tool = context.tools[i];
			const encoded = encodeGlyphText(tool.description);
			if (encoded === tool.description) continue;
			active = true;
			if (out === context.tools) out = [...context.tools];
			out[i] = { ...tool, description: noticeAdded ? encoded : appendGlyphNotice(encoded) };
			noticeAdded = true;
		}
		tools = out;
	}
	for (let i = 0; i < context.messages.length; i++) {
		const msg = context.messages[i];
		const encoded = transformMessage(msg, text => {
			const next = encodeGlyphText(text);
			if (noticeAdded || next === text) return next;
			noticeAdded = true;
			return appendGlyphNotice(next);
		});
		if (encoded === msg) continue;
		active = true;
		if (messages === context.messages) messages = [...context.messages];
		messages[i] = encoded;
	}

	const encodedContext: GlyphEncodedContext = {
		...context,
		...(systemPrompt === undefined ? {} : { systemPrompt }),
		...(tools === undefined ? {} : { tools }),
		messages,
		[kGlyphEncoded]: true,
	};
	let cursorHandlersWrapped = false;
	return {
		context: encodedContext,
		wrap: inner => (active || cursorHandlersWrapped ? wrapGlyphStream(inner) : inner),
		wrapCursorExecHandlers(handlers) {
			cursorHandlersWrapped = true;
			return createCursorExecHandlersCodec(handlers, () => {
				active = true;
			});
		},
		get active() {
			return active;
		},
	};
}

type TextTransform = (text: string) => string;

function isPlainRecord(value: unknown): value is Record<string, unknown> {
	if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
	const proto = Object.getPrototypeOf(value);
	return proto === Object.prototype || proto === null;
}

function mapChanged<T>(items: T[], fn: (item: T) => T): T[] {
	let out: T[] | undefined;
	for (let i = 0; i < items.length; i++) {
		const next = fn(items[i]);
		if (out !== undefined) out.push(next);
		else if (next !== items[i]) {
			out = items.slice(0, i);
			out.push(next);
		}
	}
	return out ?? items;
}

function transformValue(value: unknown, transform: TextTransform): unknown {
	if (typeof value === "string") return transform(value);
	if (Array.isArray(value)) return mapChanged(value, item => transformValue(item, transform));
	return isPlainRecord(value) ? transformRecord(value, transform) : value;
}

function transformRecord(input: Record<string, unknown>, transform: TextTransform): Record<string, unknown> {
	let out: Record<string, unknown> | undefined;
	for (const key in input) {
		const value = input[key];
		const tk = transform(key);
		const tv = transformValue(value, transform);
		if (out === undefined && (tk !== key || tv !== value)) {
			out = {};
			for (const prior in input) {
				if (prior === key) break;
				out[prior] = input[prior];
			}
		}
		if (out !== undefined) out[tk] = tv;
	}
	return out ?? input;
}

const transformTextBlock = (block: TextContent, transform: TextTransform): TextContent => {
	const text = transform(block.text);
	return text === block.text ? block : { ...block, text };
};

const transformTextBlocks = (content: Array<TextContent | ImageContent>, transform: TextTransform) =>
	mapChanged(content, block => (block.type === "text" ? transformTextBlock(block, transform) : block));

function transformMessage(message: Message, transform: TextTransform): Message {
	switch (message.role) {
		case "user":
		case "developer": {
			const content =
				typeof message.content === "string"
					? transform(message.content)
					: transformTextBlocks(message.content, transform);
			return content === message.content ? message : { ...message, content };
		}
		case "toolResult": {
			const content = transformTextBlocks(message.content, transform);
			return content === message.content ? message : { ...message, content };
		}
		case "assistant": {
			const content = mapChanged(message.content, block => {
				if (block.type === "text") return transformTextBlock(block, transform);
				if (block.type === "toolCall") {
					const args = transformRecord(block.arguments, transform);
					if (args !== block.arguments) return { ...block, arguments: args };
				}
				return block;
			});
			return content === message.content ? message : { ...message, content };
		}
	}
}

function decodeToolCall(block: ToolCall): ToolCall {
	const args = transformRecord(block.arguments, decodeGlyphText);
	const partialJson = getStreamingPartialJson(block);
	const json = partialJson === undefined ? undefined : decodeGlyphText(partialJson);
	if (args === block.arguments && json === partialJson) return block;
	const decoded: ToolCall = { ...block, arguments: args };
	if (json !== undefined) setStreamingPartialJson(decoded, json);
	return decoded;
}

function decodeAssistantMessageInPlace(message: AssistantMessage): void {
	for (const block of message.content) {
		if (block.type === "text") block.text = decodeGlyphText(block.text);
		else if (block.type === "toolCall") {
			block.arguments = transformRecord(block.arguments, decodeGlyphText);
			const partialJson = getStreamingPartialJson(block);
			if (partialJson !== undefined) setStreamingPartialJson(block, decodeGlyphText(partialJson));
		}
	}
}

class GlyphDeltaDecoder {
	#pending = "";

	push(delta: string): string {
		const text = this.#pending + delta;
		const open = text.lastIndexOf(GLYPH_OPEN);
		let cut = text.length;
		if (open >= 0) {
			GLYPH_PENDING_TAIL.lastIndex = open;
			if (GLYPH_PENDING_TAIL.test(text)) cut = open;
		}
		this.#pending = text.slice(cut);
		return decodeGlyphText(cut === text.length ? text : text.slice(0, cut));
	}

	flush(): string {
		const tail = this.#pending;
		this.#pending = "";
		return tail;
	}
}

interface GlyphChannel {
	kind: "text" | "toolCall";
	decoder: GlyphDeltaDecoder;
	text: string;
	tokens: boolean;
	view?: AssistantMessage["content"][number];
}

class GlyphStreamProjector {
	readonly #out: AssistantMessageEventStream;
	readonly #channels = new Map<number, GlyphChannel>();
	#projected = false;

	constructor(out: AssistantMessageEventStream) {
		this.#out = out;
	}

	push(event: AssistantMessageEvent): void {
		switch (event.type) {
			case "start":
				this.#channels.clear();
				this.#projected = false;
				this.#out.push(event);
				return;
			case "text_delta": {
				const ch = this.#channel(event.contentIndex, "text");
				const delta = ch.decoder.push(event.delta);
				ch.text += delta;
				const block = event.partial.content[event.contentIndex];
				if (block?.type === "text" && (ch.view !== undefined || delta !== event.delta)) {
					this.#setView(ch, { ...block, text: ch.text });
				}
				if (delta)
					this.#out.push(
						delta === event.delta && !this.#projected
							? event
							: { ...event, delta, partial: this.#partial(event.partial) },
					);
				return;
			}
			case "text_end": {
				const ch = this.#channel(event.contentIndex, "text");
				this.#flush(event.contentIndex, ch, event.partial);
				const content = decodeGlyphText(event.content);
				const block = event.partial.content[event.contentIndex];
				if (block?.type === "text" && (ch.view !== undefined || content !== event.content)) {
					this.#setView(ch, { ...block, text: content });
				}
				this.#out.push(
					content === event.content && !this.#projected
						? event
						: { ...event, content, partial: this.#partial(event.partial) },
				);
				return;
			}
			case "toolcall_delta": {
				const ch = this.#channel(event.contentIndex, "toolCall");
				const delta = ch.decoder.push(event.delta);
				ch.tokens ||= event.delta.includes(GLYPH_OPEN);
				const block = event.partial.content[event.contentIndex];
				if (ch.tokens && block?.type === "toolCall") {
					const view = decodeToolCall(block);
					if (view === block) ch.view = undefined;
					else this.#setView(ch, view);
				}
				if (delta)
					this.#out.push(
						delta === event.delta && !this.#projected
							? event
							: { ...event, delta, partial: this.#partial(event.partial) },
					);
				return;
			}
			case "toolcall_end": {
				const ch = this.#channel(event.contentIndex, "toolCall");
				this.#flush(event.contentIndex, ch, event.partial);
				const toolCall = decodeToolCall(event.toolCall);
				if (toolCall === event.toolCall) ch.view = undefined;
				else this.#setView(ch, toolCall);
				this.#out.push(
					toolCall === event.toolCall && !this.#projected
						? event
						: { ...event, toolCall, partial: this.#partial(event.partial) },
				);
				return;
			}
			case "done":
			case "error": {
				const message = event.type === "done" ? event.message : event.error;
				for (const [idx, ch] of this.#channels) this.#flush(idx, ch, message);
				decodeAssistantMessageInPlace(message);
				this.#out.push(event);
				return;
			}
			default:
				this.#out.push(this.#projected ? { ...event, partial: this.#partial(event.partial) } : event);
		}
	}

	#channel(index: number, kind: GlyphChannel["kind"]): GlyphChannel {
		let ch = this.#channels.get(index);
		if (!ch) this.#channels.set(index, (ch = { kind, decoder: new GlyphDeltaDecoder(), text: "", tokens: false }));
		return ch;
	}

	#setView(ch: GlyphChannel, view: AssistantMessage["content"][number]): void {
		ch.view = view;
		this.#projected = true;
	}

	#flush(index: number, ch: GlyphChannel, partial: AssistantMessage): void {
		const tail = ch.decoder.flush();
		if (!tail) return;
		if (ch.kind === "toolCall") {
			this.#out.push({ type: "toolcall_delta", contentIndex: index, delta: tail, partial: this.#partial(partial) });
			return;
		}
		ch.text += tail;
		const block = partial.content[index];
		if (block?.type === "text") this.#setView(ch, { ...block, text: ch.text });
		this.#out.push({ type: "text_delta", contentIndex: index, delta: tail, partial: this.#partial(partial) });
	}

	#partial(partial: AssistantMessage): AssistantMessage {
		return this.#projected
			? { ...partial, content: partial.content.map((block, i) => this.#channels.get(i)?.view ?? block) }
			: partial;
	}
}

function wrapGlyphStream(inner: AssistantMessageEventStream): AssistantMessageEventStream {
	const out = new AssistantMessageEventStream();
	const projector = new GlyphStreamProjector(out);
	inner.setSink({
		onEvent(event) {
			if (out.done) {
				inner.clearSink();
				return;
			}
			try {
				projector.push(event);
				if (out.done) inner.clearSink();
			} catch (err) {
				inner.clearSink();
				if (!out.done) out.fail(err);
			}
		},
		onEnd(result, hasResult) {
			if (out.done) return;
			if (hasResult && result !== undefined) {
				try {
					decodeAssistantMessageInPlace(result);
					out.end(result);
				} catch (err) {
					if (!out.done) out.fail(err);
				}
				return;
			}
			inner.result().then(
				resolved => {
					if (out.done) return;
					try {
						decodeAssistantMessageInPlace(resolved);
						out.end(resolved);
					} catch (err) {
						if (!out.done) out.fail(err);
					}
				},
				err => {
					if (!out.done) out.fail(err);
				},
			);
		},
		onFail(err) {
			if (!out.done) out.fail(err);
		},
	});
	return out;
}

function containsTransformableString(value: unknown, predicate: (text: string) => boolean): boolean {
	if (typeof value === "string") return predicate(value);
	if (Array.isArray(value)) return value.some(item => containsTransformableString(item, predicate));
	if (!isPlainRecord(value)) return false;
	for (const key in value) if (predicate(key) || containsTransformableString(value[key], predicate)) return true;
	return false;
}

function transformInPlace(value: object, transform: TextTransform): void {
	if (Array.isArray(value)) {
		for (let i = 0; i < value.length; i++) {
			const item = value[i];
			if (typeof item === "string") value[i] = transform(item);
			else if (typeof item === "object" && item !== null) transformInPlace(item, transform);
		}
		return;
	}
	if (!isPlainRecord(value)) return;
	const entries = Object.entries(value);
	let keyChanged = false;
	const next: Array<[string, unknown]> = [];
	for (const [key, child] of entries) {
		const tk = transform(key);
		keyChanged ||= tk !== key;
		if (typeof child === "string") next.push([tk, transform(child)]);
		else {
			if (typeof child === "object" && child !== null) transformInPlace(child, transform);
			next.push([tk, child]);
		}
	}
	if (keyChanged) for (const [key] of entries) delete value[key];
	for (const [key, child] of next) value[key] = child;
}

function transformObjectStrings<T extends object>(
	value: T,
	predicate: (text: string) => boolean,
	transform: TextTransform,
): T {
	if (!containsTransformableString(value, predicate)) return value;
	const cloned = structuredClone(value);
	transformInPlace(cloned, transform);
	return cloned;
}

const CURSOR_EXEC_METHODS = ["piRead", "piBash", "piEdit", "piWrite", "piGrep", "piFind", "piLs"] as const;

function createCursorExecHandlersCodec(handlers: CursorExecHandlers, onEncoded: () => void): CursorExecHandlers {
	const wrappedMethods = new Map<PropertyKey, unknown>();
	for (const method of CURSOR_EXEC_METHODS) {
		const source = handlers[method] as ((call: { args: object }) => Promise<object>) | undefined;
		if (!source) {
			wrappedMethods.set(method, undefined);
			continue;
		}
		wrappedMethods.set(method, async (call: { args: object }) => {
			const args = transformObjectStrings(call.args, t => decodeGlyphText(t) !== t, decodeGlyphText);
			const result = await source.call(handlers, args === call.args ? call : { ...call, args });
			return transformObjectStrings(
				result,
				t => encodeGlyphText(t) !== t,
				t => {
					const encoded = encodeGlyphText(t);
					if (encoded !== t) onEncoded();
					return encoded;
				},
			);
		});
	}
	// Preserve class-backed handlers; spread drops prototype methods.
	return new Proxy(handlers, {
		get(target, property, receiver) {
			return wrappedMethods.has(property) ? wrappedMethods.get(property) : Reflect.get(target, property, receiver);
		},
	});
}
