import type * as jsonParseMod from "./json-parse";

const LF = 0x0a;
const CR = 0x0d;
// Capacity above this is released once buffered bytes shrink so one large frame
// does not pin its peak allocation for the rest of the stream.
const CONCAT_SINK_RETAIN_BYTES = 1024 * 1024;
const SSE_DECODER = new TextDecoder("utf-8");
const EMPTY_RAW: readonly string[] = Object.freeze<string[]>([]);
const DIGITS_ONLY = /^\d+$/;
const SSE_DONE = Symbol("sse-done");

let lazyParseStreamingJson: ((input: string) => unknown) | undefined;

interface ByteStreamReader {
	read(): Promise<{ done: true; value?: Uint8Array } | { done: false; value: Uint8Array }>;
	cancel(reason?: unknown): Promise<void>;
	releaseLock(): void;
}

interface AbortableHandle {
	readonly reader: ByteStreamReader;
	readonly signal: AbortSignal | undefined;
	readonly onAbort: (() => void) | undefined;
	completed: boolean;
}

function openAbortableReader(stream: ReadableStream<Uint8Array>, signal?: AbortSignal): AbortableHandle | null {
	if (signal?.aborted) return null;
	// bun-types and @types/node merge getReader() with BYOB overloads; default byte readers accept zero-arg read().
	const reader = stream.getReader() as unknown as ByteStreamReader;
	const onAbort = signal ? () => void reader.cancel(signal.reason).catch(() => {}) : undefined;
	if (signal && onAbort) signal.addEventListener("abort", onAbort, { once: true });
	return { reader, signal, onAbort, completed: false };
}

async function closeAbortableReader(handle: AbortableHandle): Promise<void> {
	if (handle.signal && handle.onAbort) handle.signal.removeEventListener("abort", handle.onAbort);
	if (!handle.completed) {
		try {
			await handle.reader.cancel();
		} catch {}
	}
	try {
		handle.reader.releaseLock();
	} catch {}
}

function copyOwned(bytes: Uint8Array, start = 0, end = bytes.length): Uint8Array {
	// Plain Uint8Array uses single-alloc slice; Buffer/subclasses copy into a plain Uint8Array so Symbol.species never leaks a Buffer.
	if (bytes.constructor === Uint8Array) return bytes.slice(start, end);
	const out = new Uint8Array(end - start);
	out.set(start === 0 && end === bytes.length ? bytes : bytes.subarray(start, end));
	return out;
}

/** Split a byte stream on LF boundaries; every yielded line owns its bytes. */
export async function* readLines(
	stream: ReadableStream<Uint8Array>,
	signal?: AbortSignal,
): AsyncIterableIterator<Uint8Array> {
	const handle = openAbortableReader(stream, signal);
	if (!handle) return;
	const pending = new ConcatSink();
	try {
		for (;;) {
			const result = await handle.reader.read();
			if (signal?.aborted) return;
			if (result.done) {
				handle.completed = true;
				if (!pending.isEmpty) {
					yield copyOwned(pending.flush()!);
					pending.clear();
				}
				return;
			}
			const chunk = result.value;
			let pos = 0;
			const len = chunk.length;
			while (pos < len) {
				const nl = chunk.indexOf(LF, pos);
				if (nl === -1) {
					pending.append(pos === 0 ? chunk : chunk.subarray(pos));
					break;
				}
				if (pending.isEmpty) {
					yield copyOwned(chunk, pos, nl);
					pos = nl + 1;
				} else {
					pending.append(chunk.subarray(pos, nl));
					pos = nl + 1;
					yield copyOwned(pending.flush()!);
					pending.clear();
				}
			}
		}
	} catch (err) {
		if (!signal?.aborted) throw err;
	} finally {
		await closeAbortableReader(handle);
	}
}

export async function* readJsonl<T>(
	stream: ReadableStream<Uint8Array>,
	signal?: AbortSignal,
): AsyncIterableIterator<T> {
	const handle = openAbortableReader(stream, signal);
	if (!handle) return;
	const buffer = new ConcatSink();
	try {
		for (;;) {
			const result = await handle.reader.read();
			if (signal?.aborted) return;
			if (result.done) {
				handle.completed = true;
				if (!buffer.isEmpty) {
					const tail = buffer.flush()!;
					const parsed = Bun.JSONL.parseChunk(tail, 0, tail.length);
					buffer.clear();
					const vals = parsed.values;
					for (let i = 0; i < vals.length; i++) yield vals[i] as T;
					if (parsed.error) throw parsed.error;
					if (!parsed.done) throw new Error("JSONL stream ended unexpectedly");
				}
				return;
			}
			const chunk = result.value;
			const len = chunk.length;
			if (len === 0) continue;
			if (chunk[len - 1] !== LF && chunk.indexOf(LF, 0) === -1) {
				buffer.append(chunk);
				continue;
			}
			let parsed: { values: unknown[]; error: Error | null; read: number; done: boolean };
			if (buffer.isEmpty) {
				parsed = Bun.JSONL.parseChunk(chunk, 0, len);
				if (!parsed.error && !parsed.done) buffer.reset(chunk.subarray(parsed.read, len));
			} else {
				buffer.append(chunk);
				const combined = buffer.flush()!;
				parsed = Bun.JSONL.parseChunk(combined, 0, combined.length);
				if (parsed.error || parsed.done) buffer.clear();
				else buffer.consume(parsed.read);
			}
			const vals = parsed.values;
			for (let i = 0; i < vals.length; i++) yield vals[i] as T;
			if (parsed.error) throw parsed.error;
		}
	} catch (err) {
		if (!signal?.aborted) throw err;
	} finally {
		await closeAbortableReader(handle);
	}
}

/**
 * Amortized byte accumulator for chunked stream readers.
 * Keeps unconsumed bytes in one growing `Buffer` so N chunks cost O(total bytes).
 */
export class ConcatSink {
	#space?: Buffer;
	#length = 0;
	#skipLeadingLf = false;

	#ensureCapacity(size: number): Buffer {
		const space = this.#space;
		if (space && space.length >= size) return space;
		const next = Buffer.allocUnsafe(space ? Math.max(size, space.length * 2) : size);
		if (space && this.#length > 0) space.copy(next, 0, 0, this.#length);
		this.#space = next;
		return next;
	}

	#releaseCapacity(): void {
		const space = this.#space;
		if (!space || space.length <= CONCAT_SINK_RETAIN_BYTES) return;
		const length = this.#length;
		if (length === 0) {
			this.#space = undefined;
			return;
		}
		if (length * 4 > space.length) return;
		const next = Buffer.allocUnsafe(length);
		space.copy(next, 0, 0, length);
		this.#space = next;
	}

	append(chunk: Uint8Array) {
		const n = chunk.length;
		if (!n) return;
		const offset = this.#length;
		this.#ensureCapacity(offset + n).set(chunk, offset);
		this.#length += n;
	}

	reset(chunk: Uint8Array) {
		this.#length = 0;
		this.#releaseCapacity();
		const n = chunk.length;
		if (!n) return;
		this.#ensureCapacity(n).set(chunk, 0);
		this.#length = n;
	}

	get isEmpty(): boolean {
		return this.#length === 0;
	}

	flush(): Uint8Array | undefined {
		return this.#length ? this.#space!.subarray(0, this.#length) : undefined;
	}

	consume(count: number) {
		if (count <= 0) return;
		if (count >= this.#length) this.#length = 0;
		else {
			this.#space!.copyWithin(0, count, this.#length);
			this.#length -= count;
		}
		this.#releaseCapacity();
	}

	clear() {
		this.#length = 0;
		this.#releaseCapacity();
	}

	*appendAndFlushLines(chunk: Uint8Array): Generator<Uint8Array> {
		let pos = 0;
		while (pos < chunk.length) {
			const nl = chunk.indexOf(LF, pos);
			if (nl === -1) {
				this.append(chunk.subarray(pos));
				return;
			}
			if (this.isEmpty) {
				yield copyOwned(chunk, pos, nl);
				pos = nl + 1;
			} else {
				this.append(chunk.subarray(pos, nl));
				pos = nl + 1;
				const payload = this.flush();
				if (payload) {
					yield copyOwned(payload);
					this.clear();
				}
			}
		}
	}

	appendAndFlushText(chunk: Uint8Array, decoder: TextDecoder): string | undefined {
		if (!this.#skipLeadingLf && this.#length === 0 && chunk.length > 0 && chunk[chunk.length - 1] === LF) {
			return decoder.decode(chunk);
		}
		let start = 0;
		if (this.#skipLeadingLf) {
			if (chunk.length === 0) return undefined;
			this.#skipLeadingLf = false;
			if (chunk[0] === LF) start = 1;
		}
		const lastLf = chunk.lastIndexOf(LF);
		const tailHasCr = lastLf >= start ? chunk.indexOf(CR, lastLf + 1) !== -1 : true;
		const lastLineEnd = tailHasCr ? Math.max(lastLf, chunk.lastIndexOf(CR)) : lastLf;
		if (lastLineEnd < start) {
			if (start < chunk.length) this.append(chunk.subarray(start));
			return undefined;
		}
		const completeEnd = lastLineEnd + 1;
		this.#skipLeadingLf = chunk[lastLineEnd] === CR && completeEnd === chunk.length;
		let text: string;
		if (this.isEmpty) {
			text = decoder.decode(
				start === 0 && completeEnd === chunk.length ? chunk : chunk.subarray(start, completeEnd),
			);
		} else {
			this.append(chunk.subarray(start, completeEnd));
			text = decoder.decode(this.flush());
			this.clear();
		}
		if (completeEnd < chunk.length) this.append(chunk.subarray(completeEnd));
		return text;
	}

	*pullJSONL<T>(chunk: Uint8Array, beg: number, end: number) {
		const newline = chunk.indexOf(LF, beg);
		if (newline === -1 || newline >= end) {
			if (this.isEmpty) this.reset(chunk.subarray(beg, end));
			else this.append(chunk.subarray(beg, end));
			return;
		}
		if (this.isEmpty) {
			const { values, error, read, done } = Bun.JSONL.parseChunk(chunk, beg, end);
			if (values.length > 0) yield* values as T[];
			if (error) throw error;
			if (!done) this.reset(chunk.subarray(read, end));
			return;
		}
		const total = this.#length + (end - beg);
		const space = this.#ensureCapacity(total);
		space.set(chunk.subarray(beg, end), this.#length);
		this.#length = total;
		const { values, error, read, done } = Bun.JSONL.parseChunk(space, 0, total);
		if (values.length > 0) yield* values as T[];
		if (error) throw error;
		if (done) this.#length = 0;
		else {
			const rem = total - read;
			if (rem < total) space.copyWithin(0, read, total);
			this.#length = rem;
		}
		this.#releaseCapacity();
	}
}

export type SseEventObserver = (event: ServerSentEvent) => void;

export interface ServerSentEvent {
	event: string | null;
	data: string;
	/** Populated when `captureRaw` or an `onEvent` observer is enabled; otherwise shared frozen empty array. */
	raw: readonly string[];
	id?: string;
	retry?: number;
}

export interface ReadSseEventsOptions {
	captureRaw?: boolean;
}

interface SseEventState {
	event: string | null;
	data: string | null;
	raw: string[] | null;
	id?: string;
	retry?: number;
}

function notifySseEventObserver(observer: SseEventObserver | undefined, event: ServerSentEvent): void {
	if (!observer) return;
	try {
		observer(event);
	} catch {
		// Diagnostic observers must never perturb provider stream consumption.
	}
}

function isRecoverableTrailingJson(data: string): boolean {
	const first = data.trimStart()[0];
	if (first !== "{" && first !== "[") return false;
	lazyParseStreamingJson ??= (require("./json-parse") as typeof jsonParseMod).parseStreamingJson;
	const recovered = lazyParseStreamingJson(data);
	return typeof recovered === "object" && recovered !== null;
}

function flushSseEvent(state: SseEventState): ServerSentEvent | null {
	if (state.event === null && state.data === null && state.id === undefined && state.retry === undefined) {
		if (state.raw !== null) state.raw = [];
		return null;
	}
	const event: ServerSentEvent = { event: state.event, data: state.data ?? "", raw: state.raw ?? EMPTY_RAW };
	if (state.id !== undefined) event.id = state.id;
	if (state.retry !== undefined) event.retry = state.retry;
	state.event = null;
	state.data = null;
	if (state.raw !== null) state.raw = [];
	state.id = undefined;
	state.retry = undefined;
	return event;
}

function sliceFieldValue(text: string, start: number, lineEnd: number, nameLen: number): string | null {
	const lineLen = lineEnd - start;
	if (lineLen === nameLen) return "";
	if (lineLen < nameLen + 1 || text.charCodeAt(start + nameLen) !== 0x3a) return null;
	let valStart = start + nameLen + 1;
	if (valStart < lineEnd && text.charCodeAt(valStart) === 0x20) valStart++;
	return text.slice(valStart, lineEnd);
}

function pushSseSlice(
	text: string,
	start: number,
	lineEnd: number,
	state: SseEventState,
	recordRaw = true,
): ServerSentEvent | null {
	if (lineEnd === start) return flushSseEvent(state);
	if (recordRaw && state.raw !== null) state.raw.push(text.slice(start, lineEnd));
	const c0 = text.charCodeAt(start);
	if (c0 === 0x3a) return null;
	if (c0 === 0x64 && text.startsWith("data", start)) {
		const value = sliceFieldValue(text, start, lineEnd, 4);
		if (value !== null) state.data = state.data === null ? value : `${state.data}\n${value}`;
	} else if (c0 === 0x65 && text.startsWith("event", start)) {
		const value = sliceFieldValue(text, start, lineEnd, 5);
		if (value !== null) state.event = value;
	} else if (c0 === 0x69 && text.startsWith("id", start)) {
		const value = sliceFieldValue(text, start, lineEnd, 2);
		if (value !== null && !value.includes("\0")) state.id = value;
	} else if (c0 === 0x72 && text.startsWith("retry:", start)) {
		const value = sliceFieldValue(text, start, lineEnd, 5);
		if (value !== null && value.length > 0 && DIGITS_ONLY.test(value)) {
			const retry = Number(value);
			if (Number.isSafeInteger(retry)) state.retry = retry;
		}
	}
	return null;
}

function findCrOrLfEnd(text: string, pos: number, textLen: number): number {
	while (pos < textLen) {
		const code = text.charCodeAt(pos);
		if (code === LF || code === CR) return pos;
		pos++;
	}
	return textLen;
}

/** Stream raw Server-Sent Events from an HTTP response body. */
export async function* readSseEvents(
	stream: ReadableStream<Uint8Array>,
	signal?: AbortSignal,
	options?: ReadSseEventsOptions,
): AsyncIterableIterator<ServerSentEvent> {
	const handle = openAbortableReader(stream, signal);
	if (!handle) return;
	const lineBuffer = new ConcatSink();
	const captureRaw = options?.captureRaw === true;
	const state: SseEventState = { event: null, data: null, raw: captureRaw ? [] : null };
	try {
		for (;;) {
			const result = await handle.reader.read();
			if (signal?.aborted) return;
			if (result.done) {
				handle.completed = true;
				if (!lineBuffer.isEmpty) {
					const decoded = SSE_DECODER.decode(lineBuffer.flush()!);
					lineBuffer.clear();
					const event = pushSseSlice(decoded, 0, decoded.length, state);
					if (event) yield event;
				}
				const trailing = flushSseEvent(state);
				if (trailing) yield trailing;
				return;
			}
			const text = lineBuffer.appendAndFlushText(result.value, SSE_DECODER);
			if (text === undefined) continue;
			const textLen = text.length;
			let pos = 0;
			if (text.indexOf("\r") === -1) {
				while (pos < textLen) {
					if (
						!captureRaw &&
						state.data === null &&
						state.event === null &&
						state.id === undefined &&
						state.retry === undefined &&
						text.charCodeAt(pos) === 0x64 &&
						text.startsWith("data:", pos)
					) {
						const nl = text.indexOf("\n", pos + 5);
						if (nl !== -1 && nl + 1 < textLen && text.charCodeAt(nl + 1) === LF) {
							const vs = text.charCodeAt(pos + 5) === 0x20 ? pos + 6 : pos + 5;
							const data = text.slice(vs, nl);
							pos = nl + 2;
							yield { event: null, data, raw: EMPTY_RAW };
							continue;
						}
					}
					const nl = text.indexOf("\n", pos);
					const end = nl === -1 ? textLen : nl;
					const start = pos;
					pos = end + 1;
					const ev = pushSseSlice(text, start, end, state, captureRaw);
					if (ev) yield ev;
				}
			} else {
				while (pos < textLen) {
					const end = findCrOrLfEnd(text, pos, textLen);
					const start = pos;
					pos =
						end === textLen
							? textLen
							: text.charCodeAt(end) === CR && text.charCodeAt(end + 1) === LF
								? end + 2
								: end + 1;
					const ev = pushSseSlice(text, start, end, state);
					if (ev) yield ev;
				}
			}
		}
	} catch (err) {
		if (!signal?.aborted) throw err;
	} finally {
		await closeAbortableReader(handle);
	}
}

async function* readSseJsonImpl<T>(
	stream: ReadableStream<Uint8Array>,
	allowText: boolean,
	signal?: AbortSignal,
	onEvent?: SseEventObserver,
	onDone?: () => void,
): AsyncIterableIterator<T | string> {
	const handle = openAbortableReader(stream, signal);
	if (!handle) return;
	const lineBuffer = new ConcatSink();
	const state: SseEventState | null = onEvent ? { event: null, data: null, raw: [] } : null;
	let pendingData: string | null = null;

	const decodeData = (data: string, isTrailing: boolean): T | string | typeof SSE_DONE => {
		if (data === "[DONE]") {
			onDone?.();
			return SSE_DONE;
		}
		try {
			return JSON.parse(data) as T;
		} catch (err) {
			if (err instanceof SyntaxError && isTrailing && isRecoverableTrailingJson(data)) return SSE_DONE;
			if (err instanceof SyntaxError && allowText) return data;
			throw err;
		}
	};

	try {
		for (;;) {
			const result = await handle.reader.read();
			if (signal?.aborted) return;
			if (result.done) {
				handle.completed = true;
				const decoded = lineBuffer.isEmpty ? undefined : SSE_DECODER.decode(lineBuffer.flush()!);
				if (decoded !== undefined) lineBuffer.clear();
				let data: string | null = null;
				if (state !== null) {
					if (decoded !== undefined) {
						const ev = pushSseSlice(decoded, 0, decoded.length, state);
						if (ev) {
							notifySseEventObserver(onEvent, ev);
							if (ev.data !== "") data = ev.data;
						}
					}
					const trailing = flushSseEvent(state);
					if (trailing) {
						notifySseEventObserver(onEvent, trailing);
						if (trailing.data !== "") data = trailing.data;
					}
				} else {
					if (decoded !== undefined && decoded.length > 0 && decoded.startsWith("data")) {
						const value = sliceFieldValue(decoded, 0, decoded.length, 4);
						if (value !== null) pendingData = pendingData === null ? value : `${pendingData}\n${value}`;
					}
					if (pendingData !== null && pendingData !== "") data = pendingData;
				}
				if (data !== null) {
					const out = decodeData(data, true);
					if (out !== SSE_DONE) yield out;
				}
				return;
			}
			const text = lineBuffer.appendAndFlushText(result.value, SSE_DECODER);
			if (text === undefined) continue;
			const textLen = text.length;
			const hasCR = text.indexOf("\r") !== -1;
			let pos = 0;
			while (pos < textLen) {
				if (
					!hasCR &&
					state === null &&
					pendingData === null &&
					text.charCodeAt(pos) === 0x64 &&
					text.startsWith("data:", pos)
				) {
					const nl = text.indexOf("\n", pos + 5);
					if (nl !== -1 && nl + 1 < textLen && text.charCodeAt(nl + 1) === LF) {
						const vs = text.charCodeAt(pos + 5) === 0x20 ? pos + 6 : pos + 5;
						const data = text.slice(vs, nl);
						pos = nl + 2;
						if (data !== "") {
							const out = decodeData(data, false);
							if (out === SSE_DONE) return;
							yield out;
						}
						continue;
					}
				}
				const rawEnd = !hasCR ? text.indexOf("\n", pos) : findCrOrLfEnd(text, pos, textLen);
				const end = rawEnd === -1 ? textLen : rawEnd;
				const start = pos;
				pos =
					end === textLen
						? textLen
						: hasCR && text.charCodeAt(end) === CR && text.charCodeAt(end + 1) === LF
							? end + 2
							: end + 1;
				if (state !== null) {
					const ev = pushSseSlice(text, start, end, state);
					if (ev) {
						notifySseEventObserver(onEvent, ev);
						if (ev.data !== "") {
							const out = decodeData(ev.data, false);
							if (out === SSE_DONE) return;
							yield out;
						}
					}
				} else if (end === start) {
					if (pendingData !== null) {
						const data = pendingData;
						pendingData = null;
						if (data !== "") {
							const out = decodeData(data, false);
							if (out === SSE_DONE) return;
							yield out;
						}
					}
				} else if (text.charCodeAt(start) === 0x64 && text.startsWith("data", start)) {
					const value = sliceFieldValue(text, start, end, 4);
					if (value !== null) pendingData = pendingData === null ? value : `${pendingData}\n${value}`;
				}
			}
		}
	} catch (err) {
		if (!signal?.aborted) throw err;
	} finally {
		await closeAbortableReader(handle);
	}
}

/** Stream parsed JSON objects from SSE `data:` lines. */
export async function* readSseJson<T>(
	stream: ReadableStream<Uint8Array>,
	signal?: AbortSignal,
	onEvent?: SseEventObserver,
): AsyncGenerator<T> {
	// Keep baseline's multi-microtask yield cadence so EventStream consumers observe streaming deltas before later frames mutate shared partials.
	for await (const item of readSseJsonImpl<T>(stream, false, signal, onEvent)) yield item as T;
}

/** Like {@link readSseJson}, but yields non-JSON `data:` frames as raw text instead of throwing `SyntaxError`. */
export async function* readSseJsonOrText<T>(
	stream: ReadableStream<Uint8Array>,
	signal?: AbortSignal,
	onEvent?: SseEventObserver,
	onDone?: () => void,
): AsyncGenerator<T | string> {
	for await (const item of readSseJsonImpl<T>(stream, true, signal, onEvent, onDone)) yield item;
}

/** Parse a complete JSONL string, skipping malformed lines instead of throwing. */
export function parseJsonlLenient<T>(buffer: string, options: { onMalformedRecord?: () => void } = {}): T[] {
	let entries: T[] | undefined;
	let cursor = 0;
	const len = buffer.length;
	while (cursor < len) {
		const { values, error, read, done } = Bun.JSONL.parseChunk(buffer, cursor);
		if (values.length > 0) {
			const ext = values as T[];
			if (!entries) entries = ext;
			else entries.push(...ext);
		}
		if (error) {
			let malformedStart = read;
			while (malformedStart < len) {
				const cp = buffer.charCodeAt(malformedStart);
				if (cp !== 0x20 && cp !== 0x09 && cp !== 0x0a && cp !== 0x0d) break;
				malformedStart++;
			}
			const nextNewline = buffer.indexOf("\n", malformedStart);
			const malformedEnd = nextNewline === -1 ? len : nextNewline;
			if (buffer.substring(malformedStart, malformedEnd).trim().length > 0) options.onMalformedRecord?.();
			if (nextNewline === -1) break;
			cursor = nextNewline + 1;
			continue;
		}
		if (read === cursor) {
			if (buffer.substring(cursor).trim().length > 0) options.onMalformedRecord?.();
			break;
		}
		cursor = read;
		if (done) break;
	}
	return entries ?? [];
}
