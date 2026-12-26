import type { AgentMessage } from "@lina-agent-runtime/agent-core";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { setImmediate } from "node:timers/promises";
import {
	ConcatSink,
	getBlobsDir,
	isEisdir,
	isEnoent,
	isEnotdir,
	isRecord,
	parseJsonlLenient,
} from "@lina-agent-runtime/utils";
import { Semaphore } from "../task/parallel";
import {
	BlobStore,
	isBlobRef,
	lazyImageDataSync,
	resolveImageData,
	resolveImageDataSync,
	resolveImageDataUrl,
	resolveImageDataUrlSync,
} from "./blob-store";
import { buildSessionContext } from "./session-context";
import type { FileEntry, RawFileEntry, SessionEntry, SessionHeader } from "./session-entries";
import { readSessionHeaderPrefix } from "./session-header-id";
import { migrateToCurrentVersion } from "./session-migrations";
import { isExternalizableImagePosition, isPersistenceTruncatedString } from "./session-persistence";
import { FileSessionStorage, type SessionStorage } from "./session-storage";
import { enotdir } from "./session-storage-errors";
import {
	parseTitleSlotFromContent,
	parseTitleSlotLine,
	type SessionTitleUpdate,
	titleUpdateFromSlot,
} from "./session-title-slot";

export { isPersistenceTruncatedString, lazyImageDataSync };

const LF = new Uint8Array([0x0a]);
const STREAM_LOAD_THRESHOLD_BYTES = 8 * 1024 * 1024;
const STREAM_YIELD_BYTES = 1 * 1024 * 1024;
const STREAM_YIELD_ENTRIES = 8_192;
const STREAM_FIRST_READ_BYTES = 64 * 1024;
const STREAM_READ_BYTES = 1 * 1024 * 1024;
const RECOVERY_PARSE_WINDOW = 64 * 1024;
const BLOB_READ_CONCURRENCY = 8;

/** Complete optional accounting fields from persisted/imported assistant turns. */
export function normalizeAssistantUsage(message: Extract<AgentMessage, { role: "assistant" }>): boolean {
	const usage = message.usage;
	if (
		usage &&
		usage.input !== undefined &&
		usage.output !== undefined &&
		usage.cacheRead !== undefined &&
		usage.cacheWrite !== undefined &&
		usage.totalTokens !== undefined &&
		usage.cost?.input !== undefined &&
		usage.cost.output !== undefined &&
		usage.cost.cacheRead !== undefined &&
		usage.cost.cacheWrite !== undefined &&
		usage.cost.total !== undefined
	) {
		return false;
	}
	const input = usage?.input ?? 0;
	const output = usage?.output ?? 0;
	const cacheRead = usage?.cacheRead ?? 0;
	const cacheWrite = usage?.cacheWrite ?? 0;
	const cost = usage?.cost;
	message.usage = {
		...usage,
		input,
		output,
		cacheRead,
		cacheWrite,
		totalTokens:
			usage?.totalTokens ??
			input +
				output +
				cacheRead +
				cacheWrite +
				(usage?.orchestration?.input ?? 0) +
				(usage?.orchestration?.cacheRead ?? 0) +
				(usage?.orchestration?.output ?? 0),
		cost: {
			...cost,
			input: cost?.input ?? 0,
			output: cost?.output ?? 0,
			cacheRead: cost?.cacheRead ?? 0,
			cacheWrite: cost?.cacheWrite ?? 0,
			total:
				cost?.total ?? (cost?.input ?? 0) + (cost?.output ?? 0) + (cost?.cacheRead ?? 0) + (cost?.cacheWrite ?? 0),
		},
	};
	return true;
}

export interface VisitEntriesFromFileStreamOptions {
	shouldContinue?: () => boolean;
	maxRecords?: number;
	maxBytes?: number;
	yieldEveryBytes?: number;
	yieldEveryEntries?: number;
	onMalformedRecord?: () => void;
	throwIfMissing?: boolean;
	onBytesConsumed?: (bytes: number) => void;
}

interface LoadSessionOptions {
	throwIfMissing?: boolean;
}

/** Parsed session entries plus corruption metadata needed by writable loaders. */
export interface SessionLoadResult {
	entries: FileEntry[];
	titleSlot: SessionTitleUpdate | undefined;
	malformedRecords: number;
	sourceSize?: number | null;
	invalidHeader: boolean;
}

function isValidSessionHeader(entry: FileEntry | undefined): entry is SessionHeader {
	return entry?.type === "session" && typeof entry.id === "string";
}

function applyTitleSlot(entry: FileEntry | undefined, slot: SessionTitleUpdate | undefined): void {
	if (!slot || !isValidSessionHeader(entry)) return;
	if (slot.title && slot.title.length > 0) entry.title = slot.title;
	else delete entry.title;
	if (slot.source) entry.titleSource = slot.source;
	else delete entry.titleSource;
}

/**
 * Parse session JSONL while stripping and folding the optional fixed title slot.
 */
export function parseSessionContent(content: string): SessionLoadResult {
	const slot = titleUpdateFromSlot(parseTitleSlotFromContent(content));
	const body = slot ? content.slice(content.indexOf("\n") + 1) : content;
	let malformedRecords = 0;
	const entries = parseJsonlLenient<RawFileEntry>(body, {
		onMalformedRecord: () => {
			malformedRecords++;
		},
	}) as FileEntry[];
	applyTitleSlot(entries[0], slot);
	return {
		entries,
		titleSlot: slot,
		malformedRecords,
		sourceSize: Buffer.byteLength(content, "utf8"),
		invalidHeader: entries.length > 0 ? !isValidSessionHeader(entries[0]) : malformedRecords > 0,
	};
}

/** Read the session id from the header without parsing the rest of the transcript. */
export async function readSessionHeaderId(filePath: string): Promise<string | undefined> {
	try {
		return (await readSessionHeaderPrefix(filePath))?.header.id;
	} catch (err) {
		if (isEnoent(err) || isEnotdir(err) || isEisdir(err)) return undefined;
		throw err;
	}
}

function hasPayload(bytes: Uint8Array, start: number, end: number): boolean {
	for (let i = start; i < end; i++) {
		const b = bytes[i];
		if (b !== 0x09 && b !== 0x0a && b !== 0x0d && b !== 0x20) return true;
	}
	return false;
}

/** Parse session JSONL and visit each entry without retaining prior entries. */
export async function visitEntriesFromFileStream(
	filePath: string,
	visit: (entry: FileEntry) => void | boolean,
	options: VisitEntriesFromFileStreamOptions = {},
): Promise<SessionTitleUpdate | undefined> {
	let titleSlot: SessionTitleUpdate | undefined;
	let sawFirstLine = false;
	let sawFirstEntry = false;
	let bytesSinceYield = 0;
	let entriesSinceYield = 0;
	let recordsSeen = 0;
	const maxRecords = Math.max(0, options.maxRecords ?? Number.POSITIVE_INFINITY);
	const yieldEveryBytes = Math.max(0, options.yieldEveryBytes ?? STREAM_YIELD_BYTES);
	const yieldEveryEntries = Math.max(0, options.yieldEveryEntries ?? STREAM_YIELD_ENTRIES);
	const maxBytes = Math.max(0, options.maxBytes ?? Number.POSITIVE_INFINITY);
	let stopped = false;
	let visitorThrew = false;
	// Stream raw bytes so multibyte UTF-8 straddling chunk boundaries stays intact.
	const sink = new ConcatSink();
	const decoder = new TextDecoder();

	const yieldToMacrotask = async (): Promise<void> => {
		if (yieldEveryBytes === 0 && yieldEveryEntries === 0) return;
		if (
			(yieldEveryBytes === 0 || bytesSinceYield < yieldEveryBytes) &&
			(yieldEveryEntries === 0 || entriesSinceYield < yieldEveryEntries)
		) {
			return;
		}
		bytesSinceYield = 0;
		entriesSinceYield = 0;
		await setImmediate();
	};

	const drain = async (endOfInput = false): Promise<void> => {
		const view = sink.flush();
		if (!view) return;
		const lastNewline = view.lastIndexOf(0x0a);
		if (lastNewline === -1) return;
		let buffer: Uint8Array = view.subarray(0, lastNewline + 1);
		let consumed = 0;
		const advance = (count: number): void => {
			consumed += count;
			buffer = buffer.subarray(count);
		};
		// After a malformed record, parse a growing newline-cut window so recovery
		// stays linear instead of re-scanning the full buffer per bad line.
		let window = Number.POSITIVE_INFINITY;
		while (buffer.length > 0 && !stopped) {
			if (recordsSeen >= maxRecords) {
				stopped = true;
				break;
			}
			let input = buffer;
			if (window < buffer.length) {
				const cut = buffer.indexOf(0x0a, window - 1);
				if (cut !== -1) input = buffer.subarray(0, cut + 1);
			}
			const partial = input.length < buffer.length;
			const { values, error, read, done } = Bun.JSONL.parseChunk(input);
			for (const value of values) {
				if (recordsSeen >= maxRecords || (options.shouldContinue && !options.shouldContinue())) {
					stopped = true;
					break;
				}
				const entry = value as FileEntry;
				if (!sawFirstEntry) {
					sawFirstEntry = true;
					applyTitleSlot(entry, titleSlot);
				}
				try {
					if (visit(entry) === false) {
						stopped = true;
						break;
					}
					recordsSeen++;
					entriesSinceYield++;
					if (recordsSeen >= maxRecords) {
						stopped = true;
						break;
					}
				} catch (err) {
					visitorThrew = true;
					throw err;
				}
				await yieldToMacrotask();
			}
			if (stopped) break;
			if (error) {
				const nextNewline = buffer.indexOf(0x0a, read);
				if (nextNewline === -1) break;
				if (hasPayload(buffer, read, nextNewline)) options.onMalformedRecord?.();
				recordsSeen++;
				advance(nextNewline + 1);
				window = RECOVERY_PARSE_WINDOW;
				if (recordsSeen >= maxRecords) stopped = true;
				continue;
			}
			if (read === 0) {
				if (partial) {
					window *= 2;
					continue;
				}
				if (endOfInput) {
					if (hasPayload(buffer, 0, buffer.length)) options.onMalformedRecord?.();
					recordsSeen++;
					advance(buffer.length);
				}
				break;
			}
			advance(read);
			if (done) {
				advance(input.length - read);
				if (!partial) break;
			}
			if (partial) window *= 2;
		}
		sink.consume(consumed);
	};

	let handle: fs.FileHandle | undefined;
	try {
		handle = await fs.open(filePath, "r");
		let unread = Math.min(maxBytes, (await handle.stat()).size);
		const readBuffer = Buffer.allocUnsafe(Math.min(STREAM_READ_BYTES, unread));
		let readSize = STREAM_FIRST_READ_BYTES;
		while (unread > 0 && !stopped) {
			const { bytesRead } = await handle.read(readBuffer, 0, Math.min(readSize, unread), null);
			if (bytesRead === 0) break;
			readSize = Math.min(readSize * 2, STREAM_READ_BYTES);
			const chunk = readBuffer.subarray(0, bytesRead);
			unread -= bytesRead;
			bytesSinceYield += bytesRead;
			options.onBytesConsumed?.(bytesRead);
			if (chunk.lastIndexOf(0x0a) === -1) {
				if (recordsSeen >= maxRecords) {
					stopped = true;
					break;
				}
				sink.append(chunk);
				await yieldToMacrotask();
				continue;
			}
			sink.append(chunk);
			if (!sawFirstLine) {
				const buffered = sink.flush()!;
				const newline = buffered.indexOf(0x0a);
				if (newline !== -1) {
					sawFirstLine = true;
					const firstLine = decoder.decode(buffered.subarray(0, newline)).trim();
					if (firstLine) {
						const slot = parseTitleSlotLine(firstLine);
						if (slot) {
							titleSlot = titleUpdateFromSlot(slot);
							sink.consume(newline + 1);
						}
					}
				}
			}
			await drain();
			await yieldToMacrotask();
		}
		if (!stopped && !sink.isEmpty) {
			sink.append(LF);
			await drain(true);
		}
	} catch (err) {
		if (visitorThrew) throw err;
		if (options.throwIfMissing && (isEnoent(err) || isEnotdir(err))) throw err;
		if (isEnoent(err)) return undefined;
		throw err;
	} finally {
		await handle?.close();
	}
	return titleSlot;
}

/** Exported for testing — the >=8 MiB streaming path (works on any file size). */
export async function loadEntriesFromFileStream(
	filePath: string,
	options?: Pick<VisitEntriesFromFileStreamOptions, "throwIfMissing">,
): Promise<SessionLoadResult> {
	const entries: FileEntry[] = [];
	let malformedRecords = 0;
	let bytesConsumed = 0;
	const titleSlot = await visitEntriesFromFileStream(
		filePath,
		entry => {
			entries.push(entry);
		},
		{
			onMalformedRecord: () => malformedRecords++,
			throwIfMissing: options?.throwIfMissing,
			onBytesConsumed: bytes => {
				bytesConsumed += bytes;
			},
		},
	);
	return {
		entries,
		titleSlot,
		malformedRecords,
		sourceSize: bytesConsumed,
		invalidHeader: entries.length > 0 ? !isValidSessionHeader(entries[0]) : malformedRecords > 0,
	};
}

/** Exported for compaction.test.ts */
export function parseSessionEntries(content: string): FileEntry[] {
	return parseSessionContent(content).entries;
}

function shouldStreamEntries(storage: SessionStorage, size: number): boolean {
	return storage instanceof FileSessionStorage && size >= STREAM_LOAD_THRESHOLD_BYTES;
}

async function loadWithKnownSize(
	filePath: string,
	storage: SessionStorage,
	size: number,
	options?: { throwIfMissing?: boolean },
): Promise<SessionLoadResult> {
	const loaded = shouldStreamEntries(storage, size)
		? await loadEntriesFromFileStream(filePath, { throwIfMissing: options?.throwIfMissing })
		: parseSessionContent(await storage.readText(filePath));
	if (!loaded.invalidHeader) return loaded;
	return { ...loaded, entries: [] };
}

/** Windows reports ENOENT where POSIX reports ENOTDIR for a regular file path component. */
export async function hasFileAsPathComponent(filePath: string): Promise<boolean> {
	let current = path.resolve(filePath);
	for (;;) {
		try {
			return !(await fs.stat(current)).isDirectory();
		} catch {}
		const parent = path.dirname(current);
		if (parent === current) return false;
		current = parent;
	}
}

/** Load and validate a session while retaining malformed-record diagnostics. */
export async function loadSessionFile(
	filePath: string,
	storage: SessionStorage = new FileSessionStorage(),
	options: LoadSessionOptions = {},
): Promise<SessionLoadResult> {
	try {
		const statSize = storage.statSync(filePath).size;
		return await loadWithKnownSize(filePath, storage, statSize, options);
	} catch (caught) {
		const err =
			isEnoent(caught) &&
			process.platform === "win32" &&
			storage instanceof FileSessionStorage &&
			(await hasFileAsPathComponent(filePath))
				? enotdir(filePath)
				: caught;
		if (options.throwIfMissing && (isEnoent(err) || isEnotdir(err))) throw err;
		if (isEnoent(err)) {
			return { entries: [], titleSlot: undefined, malformedRecords: 0, sourceSize: null, invalidHeader: false };
		}
		throw err;
	}
}

export async function loadEntriesFromFile(
	filePath: string,
	storage: SessionStorage = new FileSessionStorage(),
	options?: { throwIfMissing?: boolean },
): Promise<FileEntry[]> {
	return (await loadSessionFile(filePath, storage, options)).entries;
}

export async function visitEntriesFromFile(
	filePath: string,
	visit: (entry: FileEntry) => void | boolean,
	storage: SessionStorage = new FileSessionStorage(),
): Promise<void> {
	const size = storage.statSync(filePath).size;
	if (shouldStreamEntries(storage, size)) {
		let sawFirstEntry = false;
		await visitEntriesFromFileStream(filePath, entry => {
			if (!sawFirstEntry) {
				sawFirstEntry = true;
				if (!isValidSessionHeader(entry)) return false;
			}
			return visit(entry);
		});
		return;
	}
	for (const entry of (await loadWithKnownSize(filePath, storage, size)).entries) {
		if (visit(entry) === false) return;
	}
}

interface BlobRefSite {
	ref: string;
	asDataUrl: boolean;
	settle(data: string): void;
}

function fieldSite(holder: Record<string, unknown>, key: string, ref: string, asDataUrl: boolean): BlobRefSite {
	return {
		ref,
		asDataUrl,
		settle: data => {
			holder[key] = data;
		},
	};
}

function collectBlobRefSites(value: unknown, sites: BlobRefSite[], key?: string): void {
	if (key !== "frames" && isExternalizableImagePosition(value, key) && isBlobRef(value.data)) {
		sites.push(fieldSite(value, "data", value.data, false));
		return;
	}
	if (Array.isArray(value)) {
		for (const item of value) collectBlobRefSites(item, sites, key);
		return;
	}
	if (typeof value !== "object" || value === null) return;
	const holder = value as Record<string, unknown>;
	if (holder.type === "image_generation_call" && typeof holder.result === "string" && isBlobRef(holder.result)) {
		sites.push(fieldSite(holder, "result", holder.result, false));
	}
	if (typeof holder.image_url === "string" && isBlobRef(holder.image_url)) {
		sites.push(fieldSite(holder, "image_url", holder.image_url, true));
	}
	if (holder.role === "assistant") {
		const payload = holder.providerPayload;
		if (isRecord(payload) && payload.type === "cursorHistory" && Array.isArray(payload.records)) {
			const records = payload.records as unknown[];
			for (let i = 0; i < records.length; i++) {
				const ref = records[i];
				if (typeof ref !== "string" || !isBlobRef(ref)) continue;
				sites.push({
					ref,
					asDataUrl: true,
					settle: data => {
						if (isBlobRef(data)) delete holder.providerPayload;
						else records[i] = data;
					},
				});
			}
		}
	}
	for (const childKey in holder) collectBlobRefSites(holder[childKey], sites, childKey);
}

function containsBlobRef(value: unknown): boolean {
	if (typeof value === "string") return isBlobRef(value);
	if (Array.isArray(value)) {
		for (const item of value) {
			if (containsBlobRef(item)) return true;
		}
		return false;
	}
	if (typeof value !== "object" || value === null) return false;
	for (const key in value) {
		if (containsBlobRef((value as Record<string, unknown>)[key])) return true;
	}
	return false;
}

function collectEntryBlobSites(values: readonly unknown[]): BlobRefSite[] {
	const sites: BlobRefSite[] = [];
	for (const value of values) {
		if (containsBlobRef(value)) collectBlobRefSites(value, sites);
	}
	return sites;
}

async function resolveBlobRefs(values: readonly unknown[], blobStore: BlobStore): Promise<void> {
	const sites = collectEntryBlobSites(values);
	if (sites.length === 0) return;
	const semaphore = new Semaphore(BLOB_READ_CONCURRENCY);
	const resolved = new Map<string, Promise<string>>();
	await Promise.all(
		sites.map(async site => {
			const key = `${site.asDataUrl ? "u" : "b"}:${site.ref}`;
			let pending = resolved.get(key);
			if (!pending) {
				pending = (async () => {
					await semaphore.acquire();
					try {
						return await (site.asDataUrl
							? resolveImageDataUrl(blobStore, site.ref)
							: resolveImageData(blobStore, site.ref));
					} finally {
						semaphore.release();
					}
				})();
				resolved.set(key, pending);
			}
			site.settle(await pending);
		}),
	);
}

/** Restore externalized image/record blobs in place. */
export async function resolveBlobRefsInEntries(entries: FileEntry[], blobStore: BlobStore): Promise<void> {
	await resolveBlobRefs(
		entries.filter(e => e.type !== "session"),
		blobStore,
	);
}

export function resolveBlobRefsInEntriesSync(entries: FileEntry[], blobStore: BlobStore): void {
	const sites = collectEntryBlobSites(entries.filter(e => e.type !== "session"));
	if (sites.length === 0) return;
	const resolved = new Map<string, string>();
	for (const site of sites) {
		const key = `${site.asDataUrl ? "u" : "b"}:${site.ref}`;
		let data = resolved.get(key);
		if (data === undefined) {
			data = site.asDataUrl
				? resolveImageDataUrlSync(blobStore, site.ref)
				: resolveImageDataSync(blobStore, site.ref);
			resolved.set(key, data);
		}
		site.settle(data);
	}
}

/** Read-only display transcript without acquiring a writer or session lock. */
export async function loadSessionMessagesReadOnly(filePath: string): Promise<AgentMessage[]> {
	const entries = await loadEntriesFromFile(filePath);
	if (entries.length === 0) return [];
	migrateToCurrentVersion(entries);
	const sessionEntries = entries.filter((e): e is SessionEntry => e.type !== "session");
	const { messages } = buildSessionContext(sessionEntries, undefined, undefined, {
		transcript: true,
		collapseCompactedHistory: true,
	});
	// Drop replay-only remote-compaction payloads so hydration avoids buried blobs.
	const displayMessages = messages.map(message =>
		message.role === "compactionSummary" && message.providerPayload !== undefined
			? { ...message, providerPayload: undefined }
			: message,
	);
	await resolveBlobRefs(displayMessages, new BlobStore(getBlobsDir()));
	return displayMessages;
}
