import * as path from "node:path";
import { bytesMatchAscii, indexOfAscii, UTF8_DECODER } from "./bytes";
import { resolveArchiveLinkPath, upsertArchiveEntry } from "./entries";
import { ArchiveError, toArchiveError } from "./error";
import {
	type ArchiveLimits,
	assertArchiveMemberSizeField,
	assertEntryCount,
	assertIndexSize,
	assertInMemorySize,
} from "./limits";
import {
	assertArchivePathBytes,
	assertArchivePathString,
	formatArchivePathForError,
	normalizeArchiveEntryPath,
	normalizeArchiveLookupPath,
} from "./paths";
import type { ByteSource } from "./source";
import type { ArchiveIndexEntry, FormatReader, FormatReadOptions, MemberSource } from "./types";

const BLOCK_SIZE = 512;
const NAME_LENGTH = 100;
const MODE_OFFSET = 100;
const MODE_LENGTH = 8;
const SIZE_OFFSET = 124;
const SIZE_LENGTH = 12;
const MTIME_OFFSET = 136;
const MTIME_LENGTH = 12;
const CHECKSUM_OFFSET = 148;
const CHECKSUM_LENGTH = 8;
const TYPEFLAG_OFFSET = 156;
const LINKNAME_OFFSET = 157;
const MAGIC_OFFSET = 257;
const MAGIC = "ustar\0";
const VERSION_OFFSET = 263;
const VERSION = "00";
const PREFIX_OFFSET = 345;
const PREFIX_LENGTH = 155;
const MAX_PAX_NUMERIC_BYTES = 32;
const PAX_SPARSE_MARKER = "GNU.sparse.";
const TEXT_ENCODER = new TextEncoder();
const MAX_OCTAL_SIZE = 0o77777777777;
const ZERO_BYTE = new Uint8Array(0);

interface PendingTarLink {
	kind: "hard link" | "symlink";
	targetPath: string;
}

interface TarCursor {
	readonly position: number;
	read(length: number): Promise<Uint8Array>;
	skip(length: number): Promise<boolean>;
}

const errPath = formatArchivePathForError;
const hasPathPrefix = (value: string, prefix: string): boolean => value === prefix || value.startsWith(`${prefix}/`);
const truncatedError = (memberPath: string): ArchiveError =>
	new ArchiveError(`Archive member '${errPath(memberPath)}' is truncated`);

class TarSourceCursor implements TarCursor {
	position = 0;
	constructor(private readonly source: ByteSource) {}

	async read(length: number): Promise<Uint8Array> {
		const size = Math.min(length, this.source.size - this.position);
		if (size === 0) return ZERO_BYTE;
		const bytes = await this.source.read(this.position, this.position + size);
		if (bytes.byteLength !== size) throw new ArchiveError("Invalid archive: truncated data");
		this.position += size;
		return bytes;
	}

	async skip(length: number): Promise<boolean> {
		if (length > this.source.size - this.position) return false;
		this.position += length;
		return true;
	}
}

class TarByteStream implements TarCursor {
	readonly #chunks: AsyncIterator<Uint8Array> | Iterator<Uint8Array>;
	#chunk: Uint8Array = ZERO_BYTE;
	position = 0;

	constructor(chunks: AsyncIterable<Uint8Array> | Iterable<Uint8Array>) {
		this.#chunks = Symbol.asyncIterator in chunks ? chunks[Symbol.asyncIterator]() : chunks[Symbol.iterator]();
	}

	async read(length: number): Promise<Uint8Array> {
		if (this.#chunk.byteLength >= length) {
			const bytes = this.#chunk.subarray(0, length);
			this.#chunk = this.#chunk.subarray(length);
			this.position += length;
			return bytes;
		}
		const bytes = new Uint8Array(length);
		let filled = 0;
		while (filled < length && (this.#chunk.byteLength > 0 || (await this.#next()))) {
			const take = Math.min(length - filled, this.#chunk.byteLength);
			bytes.set(this.#chunk.subarray(0, take), filled);
			this.#chunk = this.#chunk.subarray(take);
			filled += take;
		}
		this.position += filled;
		return filled === length ? bytes : bytes.subarray(0, filled);
	}

	async skip(length: number): Promise<boolean> {
		let remaining = length;
		while (remaining > 0) {
			if (this.#chunk.byteLength === 0 && !(await this.#next())) return false;
			const take = Math.min(remaining, this.#chunk.byteLength);
			this.#chunk = this.#chunk.subarray(take);
			this.position += take;
			remaining -= take;
		}
		return true;
	}

	async close(): Promise<void> {
		await this.#chunks.return?.();
	}

	async #next(): Promise<boolean> {
		const result = await this.#chunks.next();
		if (result.done) return false;
		this.#chunk = result.value;
		return true;
	}
}

type TarPayload = (offset: number, size: number, memberPath: string) => Promise<Uint8Array>;

function sourcePayload(source: ByteSource): TarPayload {
	return async (offset, size, memberPath) => {
		try {
			const bytes = await source.read(offset, offset + size);
			if (bytes.byteLength !== size) throw truncatedError(memberPath);
			return bytes;
		} catch (error) {
			if (error instanceof ArchiveError) throw error;
			throw new ArchiveError(error instanceof Error ? error.message : "Failed to read tar member");
		}
	};
}

function bufferPayload(buffer: Uint8Array): TarPayload {
	return async (offset, size, memberPath) => {
		if (size > buffer.byteLength - offset) throw truncatedError(memberPath);
		const bytes = buffer.subarray(offset, offset + size);
		if (bytes.byteLength !== size) {
			throw new ArchiveError(`Archive member '${errPath(memberPath)}' has an invalid size`);
		}
		return bytes;
	};
}

/**
 * Serialize reads over a tar stream too large to hold decompressed; a forward
 * read continues the current pass so archive-order extraction decompresses once.
 */
function streamPayload(open: () => AsyncIterable<Uint8Array>): TarPayload {
	let stream: TarByteStream | undefined;
	let pending: Promise<unknown> = Promise.resolve();
	const readAt = async (offset: number, size: number, memberPath: string): Promise<Uint8Array> => {
		let active = stream;
		stream = undefined;
		if (!active || active.position > offset) {
			await active?.close();
			active = new TarByteStream(open());
		}
		try {
			const bytes = (await active.skip(offset - active.position)) ? await active.read(size) : undefined;
			if (bytes?.byteLength !== size) throw truncatedError(memberPath);
			stream = active;
			// Copy out of a shared decoder chunk so the chunk is not retained with the member.
			return bytes.byteLength === bytes.buffer.byteLength ? bytes : new Uint8Array(bytes);
		} catch (error) {
			await active.close();
			throw error;
		}
	};
	return (offset, size, memberPath) => {
		const bytes = pending.then(() => readAt(offset, size, memberPath));
		pending = bytes.catch(() => undefined);
		return bytes;
	};
}

class TarMemberSource implements MemberSource {
	readonly #payload: TarPayload;
	readonly #dataOffset: number;
	readonly #sparse: boolean;

	constructor(payload: TarPayload, dataOffset: number, sparse: boolean) {
		this.#payload = payload;
		this.#dataOffset = dataOffset;
		this.#sparse = sparse;
	}

	async read(size: number, memberPath: string): Promise<Uint8Array> {
		if (this.#sparse) {
			throw new ArchiveError(`Archive member '${errPath(memberPath)}' is a sparse file and cannot be read`);
		}
		return this.#payload(this.#dataOffset, size, memberPath);
	}
}

function readTarString(buffer: Uint8Array, offset: number, length: number): string {
	const limit = Math.min(offset + length, buffer.byteLength);
	let end = offset;
	while (end < limit && buffer[end] !== 0) end++;
	return UTF8_DECODER.decode(buffer.subarray(offset, end));
}

function readMetadataPath(data: Uint8Array, field: string, limits: ArchiveLimits, nulTerminated = true): string {
	const nul = nulTerminated ? data.indexOf(0) : -1;
	const value = nul === -1 ? data : data.subarray(0, nul);
	assertArchivePathBytes(value.byteLength, field, limits.maxPathBytes);
	return UTF8_DECODER.decode(value);
}

function readTarNumeric(buffer: Uint8Array, offset: number, length: number): number {
	if (offset < 0 || length <= 0 || offset + length > buffer.byteLength) {
		throw new ArchiveError("Invalid tar numeric field");
	}
	const first = buffer[offset]!;
	let value = 0n;
	if ((first & 0x80) !== 0) {
		value = BigInt(first & 0x7f);
		for (let i = 1; i < length; i++) value = (value << 8n) | BigInt(buffer[offset + i]!);
		if ((first & 0x40) !== 0) value -= 1n << BigInt(length * 8 - 1);
	} else {
		for (let i = 0; i < length; i++) {
			const byte = buffer[offset + i]!;
			if (byte >= 0x30 && byte <= 0x37) value = value * 8n + BigInt(byte - 0x30);
		}
	}
	return Number(value);
}

function readTarSize(buffer: Uint8Array, offset: number): number {
	const size = readTarNumeric(buffer, offset, SIZE_LENGTH);
	if (!Number.isSafeInteger(size) || size < 0) throw new ArchiveError("Invalid tar member size");
	return size;
}

function paddedSize(size: number): number {
	const remainder = size % BLOCK_SIZE;
	const padded = size + (remainder === 0 ? 0 : BLOCK_SIZE - remainder);
	if (!Number.isSafeInteger(padded)) throw new ArchiveError("Invalid tar member size");
	return padded;
}

function parsePaxSize(value: string, field: string): number {
	if (!/^\d+$/.test(value)) throw new ArchiveError(`Invalid tar ${field}`);
	const size = Number(value);
	if (!Number.isSafeInteger(size) || size < 0) throw new ArchiveError(`Invalid tar ${field}`);
	return size;
}

function isZeroBlock(buffer: Uint8Array): boolean {
	for (let i = 0; i < BLOCK_SIZE; i++) if (buffer[i] !== 0) return false;
	return true;
}

function checksumMatches(buffer: Uint8Array): boolean {
	const stored = readTarNumeric(buffer, CHECKSUM_OFFSET, CHECKSUM_LENGTH);
	let unsigned = 0;
	let signed = 0;
	for (let i = 0; i < BLOCK_SIZE; i++) {
		const byte = i >= CHECKSUM_OFFSET && i < CHECKSUM_OFFSET + CHECKSUM_LENGTH ? 0x20 : (buffer[i] ?? 0);
		unsigned += byte;
		signed += (byte << 24) >> 24;
	}
	return stored === unsigned || stored === signed;
}

function parsePaxRecords(data: Uint8Array, limits: ArchiveLimits): Map<string, string> {
	const attrs = new Map<string, string>();
	let pos = 0;
	while (pos < data.byteLength) {
		let space = pos;
		while (space < data.byteLength && data[space] !== 0x20) space++;
		if (space === pos || space >= data.byteLength || space - pos > 16) {
			throw new ArchiveError("Invalid tar PAX record");
		}
		let length = 0;
		for (let i = pos; i < space; i++) {
			const byte = data[i]!;
			if (byte < 0x30 || byte > 0x39) throw new ArchiveError("Invalid tar PAX record");
			length = length * 10 + (byte - 0x30);
			if (length > data.byteLength - pos) throw new ArchiveError("Invalid tar PAX record");
		}
		if (length <= 0 || pos + length > data.byteLength || data[pos + length - 1] !== 0x0a) {
			throw new ArchiveError("Invalid tar PAX record");
		}
		const record = data.subarray(space + 1, pos + length - 1);
		const equals = record.indexOf(0x3d);
		if (equals >= 0) {
			const key = UTF8_DECODER.decode(record.subarray(0, equals));
			const value = record.subarray(equals + 1);
			if (key.startsWith(PAX_SPARSE_MARKER)) {
				attrs.set(PAX_SPARSE_MARKER, value.byteLength === 0 ? "" : "1");
				if (key === "GNU.sparse.name") {
					attrs.set(key, readMetadataPath(value, "PAX sparse path", limits, false));
				} else if (key === "GNU.sparse.realsize" || key === "GNU.sparse.size") {
					if (value.byteLength > MAX_PAX_NUMERIC_BYTES) throw new ArchiveError("Invalid tar sparse real size");
					attrs.set("GNU.sparse.realsize", UTF8_DECODER.decode(value));
				}
			} else if (key === "path" || key === "linkpath") {
				attrs.set(key, readMetadataPath(value, key === "path" ? "PAX path" : "PAX link target", limits, false));
			} else if (key === "size") {
				if (value.byteLength > MAX_PAX_NUMERIC_BYTES) throw new ArchiveError("Invalid tar member size");
				attrs.set(key, UTF8_DECODER.decode(value));
			}
		}
		pos += length;
	}
	return attrs;
}

const paxAttribute = (
	globalPax: ReadonlyMap<string, string>,
	localPax: ReadonlyMap<string, string> | undefined,
	key: string,
): string | undefined => (localPax?.has(key) ? localPax.get(key) : globalPax.get(key));

function normalizeOldGnuName(value: string, field: string, limits: ArchiveLimits): string {
	const portable = value.replace(/\\/g, "/");
	const normalized = path.posix.isAbsolute(portable) ? undefined : normalizeArchiveEntryPath(portable);
	if (!normalized) throw new ArchiveError(`Invalid old-GNU ${field}`);
	assertArchivePathString(normalized, field, limits.maxPathBytes);
	return normalized;
}

function renameOldGnuEntries(
	entries: Map<string, ArchiveIndexEntry>,
	pendingLinks: Map<ArchiveIndexEntry, PendingTarLink>,
	fromPath: string,
	toPath: string,
	limits: ArchiveLimits,
): void {
	const moved = [...entries.entries()].filter(([entryPath]) => hasPathPrefix(entryPath, fromPath));
	if (moved.length === 0) return;
	for (const [entryPath] of moved) entries.delete(entryPath);
	for (const [entryPath, entry] of moved) {
		const nextPath = `${toPath}${entryPath.slice(fromPath.length)}`;
		assertArchivePathString(nextPath, "member path", limits.maxPathBytes);
		entry.path = nextPath;
		const replaced = entries.get(nextPath);
		if (replaced) pendingLinks.delete(replaced);
		entries.set(nextPath, entry);
	}
	for (const pending of pendingLinks.values()) {
		if (pending.kind === "hard link" && hasPathPrefix(pending.targetPath, fromPath)) {
			pending.targetPath = `${toPath}${pending.targetPath.slice(fromPath.length)}`;
		}
	}
}

function applyOldGnuNameRecords(
	data: Uint8Array,
	entries: Map<string, ArchiveIndexEntry>,
	pendingLinks: Map<ArchiveIndexEntry, PendingTarLink>,
	limits: ArchiveLimits,
): void {
	const terminator = data.indexOf(0);
	const end = terminator === -1 ? data.byteLength : terminator;
	for (let start = 0; start < end;) {
		const newline = data.indexOf(0x0a, start);
		const lineEnd = newline === -1 || newline > end ? end : newline;
		const line = data.subarray(start, lineEnd);
		if (bytesMatchAscii(line, 0, "Rename ")) {
			const separator = indexOfAscii(line, " to ", 7);
			if (separator === -1) throw new ArchiveError("Invalid old-GNU name record");
			const source = readMetadataPath(line.subarray(7, separator), "old-GNU source path", limits);
			const targetEnd = line[line.byteLength - 1] === 0x2f ? line.byteLength - 1 : line.byteLength;
			const target = readMetadataPath(line.subarray(separator + 4, targetEnd), "old-GNU target path", limits);
			renameOldGnuEntries(
				entries,
				pendingLinks,
				normalizeOldGnuName(source, "source path", limits),
				normalizeOldGnuName(target, "target path", limits),
				limits,
			);
		}
		start = lineEnd + 1;
	}
}

function resolvePendingLinks(
	entries: Map<string, ArchiveIndexEntry>,
	pendingLinks: Map<ArchiveIndexEntry, PendingTarLink>,
	limits: ArchiveLimits,
): void {
	if (pendingLinks.size === 0) return;
	const directoryPrefixes = new Set<string>();
	for (const entry of entries.values()) {
		for (let cut = entry.path.lastIndexOf("/"); cut > 0; cut = entry.path.lastIndexOf("/", cut - 1)) {
			const prefix = entry.path.slice(0, cut);
			if (directoryPrefixes.has(prefix)) break;
			directoryPrefixes.add(prefix);
		}
	}
	const unresolved = new Set(pendingLinks.keys());
	const dependents = new Map<ArchiveIndexEntry, ArchiveIndexEntry[]>();
	const findBlocker = (targetPath: string): ArchiveIndexEntry | null => {
		for (let end = targetPath.length; end > 0; end = targetPath.lastIndexOf("/", end - 1)) {
			const prefixEntry = entries.get(targetPath.slice(0, end));
			if (prefixEntry && unresolved.has(prefixEntry)) return prefixEntry;
		}
		return null;
	};
	const queue = [...unresolved];
	while (queue.length > 0) {
		const entry = queue.pop()!;
		if (!unresolved.has(entry)) continue;
		const pending = pendingLinks.get(entry)!;
		let blocker = findBlocker(pending.targetPath);
		let targetPath = pending.targetPath;
		if (blocker === null) {
			try {
				targetPath = resolveArchiveLinkPath(entries, targetPath, limits.maxLinkDepth);
			} catch (error) {
				if (!(error instanceof ArchiveError)) throw new ArchiveError("Invalid archive link");
			}
			if (targetPath !== pending.targetPath) blocker = findBlocker(targetPath);
		}
		if (blocker !== null && blocker !== entry) {
			const waiting = dependents.get(blocker);
			if (waiting) waiting.push(entry);
			else dependents.set(blocker, [entry]);
			continue;
		}
		unresolved.delete(entry);
		const settled = dependents.get(entry);
		if (settled) {
			dependents.delete(entry);
			queue.push(...settled);
		}
		const hardLinkError = (reason: string): ArchiveError =>
			new ArchiveError(`Archive hard link '${errPath(entry.path)}' ${reason} '${errPath(pending.targetPath)}'`);
		if (blocker === entry) {
			if (pending.kind === "hard link") throw hardLinkError("has a cyclic target");
			entry.storage = { type: "link", targetPath: pending.targetPath, resolveTarget: false };
			continue;
		}
		const target = entries.get(targetPath);
		if (target?.storage && !target.isDirectory && !unresolved.has(target)) {
			entry.size = target.size;
			entry.storage = target.storage;
			continue;
		}
		const isDir = targetPath === "" || target?.isDirectory === true || directoryPrefixes.has(targetPath);
		if (pending.kind === "hard link") {
			throw hardLinkError(
				isDir ? "targets directory" : target ? "targets unreadable member" : "targets missing member",
			);
		}
		if (isDir) entry.isDirectory = true;
		entry.storage = { type: "link", targetPath: pending.targetPath, resolveTarget: false };
	}
	if (unresolved.size > 0) throw new ArchiveError("Archive contains cyclic or unsupported links");
}

async function readTarMetadata(
	stream: TarCursor,
	size: number,
	limits: ArchiveLimits,
	what: string,
): Promise<Uint8Array> {
	assertIndexSize(size, limits, what);
	const data = await stream.read(size);
	if (data.byteLength !== size || !(await stream.skip(paddedSize(size) - size))) {
		throw new ArchiveError("Archive member data is truncated");
	}
	return data;
}

/**
 * Walk tar headers with bounded GNU, ustar, and PAX handling. Member data is
 * stepped over, never held: entries point into `payload` by stream offset.
 */
async function readTarEntries(
	stream: TarCursor,
	payload: TarPayload,
	options: FormatReadOptions,
): Promise<ArchiveIndexEntry[]> {
	const { limits } = options;
	const entries = new Map<string, ArchiveIndexEntry>();
	const pendingLinks = new Map<ArchiveIndexEntry, PendingTarLink>();
	const addEntry = (entry: ArchiveIndexEntry, pendingLink?: PendingTarLink): void => {
		const existing = entries.get(entry.path);
		const indexed = upsertArchiveEntry(entries, entry);
		if (!indexed) return;
		if (existing) pendingLinks.delete(existing);
		if (pendingLink) pendingLinks.set(indexed, pendingLink);
		assertEntryCount(entries.size, limits);
	};
	let longName: string | undefined;
	let longLink: string | undefined;
	let localPax: Map<string, string> | undefined;
	const globalPax = new Map<string, string>();
	let sawTerminator = false;

	for (
		let header = await stream.read(BLOCK_SIZE);
		header.byteLength === BLOCK_SIZE;
		header = await stream.read(BLOCK_SIZE)
	) {
		if (isZeroBlock(header)) {
			sawTerminator = true;
			break;
		}
		if (!checksumMatches(header)) throw new ArchiveError("Invalid or corrupt tar archive header");
		const typeFlag = String.fromCharCode(header[TYPEFLAG_OFFSET] || 0x30);
		let size = readTarSize(header, SIZE_OFFSET);
		let name = readTarString(header, 0, NAME_LENGTH);
		if (bytesMatchAscii(header, MAGIC_OFFSET, MAGIC) && bytesMatchAscii(header, VERSION_OFFSET, VERSION)) {
			const prefix = readTarString(header, PREFIX_OFFSET, PREFIX_LENGTH);
			if (prefix) name = `${prefix}/${name}`;
		}
		let linkName = readTarString(header, LINKNAME_OFFSET, NAME_LENGTH);
		const mtime = readTarNumeric(header, MTIME_OFFSET, MTIME_LENGTH);
		const rawMode = readTarNumeric(header, MODE_OFFSET, MODE_LENGTH);
		const mode = Number.isSafeInteger(rawMode) && rawMode >= 0 ? rawMode : undefined;

		if (typeFlag === "L" || typeFlag === "K") {
			const data = await readTarMetadata(
				stream,
				size,
				limits,
				typeFlag === "L" ? "GNU long-name metadata" : "GNU long-link metadata",
			);
			const value = readMetadataPath(data, typeFlag === "L" ? "GNU long path" : "GNU long link target", limits);
			if (typeFlag === "L") longName = value;
			else longLink = value;
			continue;
		}
		if (typeFlag === "N") {
			applyOldGnuNameRecords(
				await readTarMetadata(stream, size, limits, "old-GNU name metadata"),
				entries,
				pendingLinks,
				limits,
			);
			continue;
		}
		if (typeFlag === "x" || typeFlag === "X" || typeFlag === "g") {
			const parsed = parsePaxRecords(await readTarMetadata(stream, size, limits, "tar PAX metadata"), limits);
			if (typeFlag === "g") {
				for (const [k, v] of parsed) {
					if (v === "") globalPax.delete(k);
					else globalPax.set(k, v);
				}
			} else {
				localPax = parsed;
			}
			continue;
		}
		if (typeFlag === "M") throw new ArchiveError("GNU multi-volume tar members are not supported");

		const pax = (key: string): string | undefined => paxAttribute(globalPax, localPax, key);
		name = pax("GNU.sparse.name") ?? pax("path") ?? longName ?? name;
		linkName = pax("linkpath") ?? longLink ?? linkName;
		const paxSize = pax("size");
		if (paxSize !== undefined) size = parsePaxSize(paxSize, "member size");
		const paxSparseRealSize = pax("GNU.sparse.realsize");
		const displaySize = paxSparseRealSize !== undefined ? parsePaxSize(paxSparseRealSize, "sparse real size") : size;
		const sparse = typeFlag === "S" || pax(PAX_SPARSE_MARKER) === "1";
		if (typeFlag === "S" && header[482] === 1) {
			let extended = true;
			while (extended) {
				const block = await stream.read(BLOCK_SIZE);
				if (block.byteLength < BLOCK_SIZE) throw new ArchiveError("Archive sparse metadata is truncated");
				extended = block[504] === 1;
			}
		}
		const dataOffset = stream.position;
		if (!(await stream.skip(paddedSize(size)))) throw truncatedError(name);
		longName = longLink = localPax = undefined;

		const normalizedPath = normalizeArchiveEntryPath(name);
		if (!normalizedPath) continue;
		assertArchivePathString(normalizedPath, "member path", limits.maxPathBytes);
		const scaledMtime = mtime * 1000;
		const mtimeMs = mtime !== 0 && Number.isSafeInteger(scaledMtime) ? scaledMtime : undefined;
		if (typeFlag === "5" || name.endsWith("/")) {
			addEntry({ path: normalizedPath, isDirectory: true, size: 0, mtimeMs, mode });
			continue;
		}
		if (typeFlag === "1" || typeFlag === "2") {
			const kind = typeFlag === "1" ? "hard link" : "symlink";
			const portable = linkName.replace(/\\/g, "/");
			assertArchivePathString(portable, "link target", limits.maxPathBytes);
			const targetPath =
				typeFlag === "1"
					? normalizeArchiveEntryPath(portable)
					: path.posix.isAbsolute(portable)
						? undefined
						: normalizeArchiveLookupPath(path.posix.join(path.posix.dirname(normalizedPath), portable));
			const entry: ArchiveIndexEntry = { path: normalizedPath, isDirectory: false, size: 0, mtimeMs, mode };
			if (targetPath === undefined || Buffer.byteLength(targetPath, "utf-8") > limits.maxPathBytes) {
				if (kind === "hard link") {
					throw new ArchiveError(`Archive hard link '${errPath(normalizedPath)}' has an invalid target`);
				}
				entry.storage = { type: "link", targetPath: portable, resolveTarget: false };
				addEntry(entry);
			} else {
				addEntry(entry, { kind, targetPath });
			}
			continue;
		}
		if (typeFlag !== "0" && typeFlag !== "\0" && typeFlag !== "7" && typeFlag !== "S") continue;
		assertArchiveMemberSizeField(displaySize, normalizedPath);
		addEntry({
			path: normalizedPath,
			isDirectory: false,
			size: displaySize,
			mtimeMs,
			mode,
			storage: { type: "member", source: new TarMemberSource(payload, dataOffset, sparse) },
		});
	}
	if (!sawTerminator) throw new ArchiveError("Not a valid tar archive: missing terminating zero block");
	resolvePendingLinks(entries, pendingLinks, limits);
	return [...entries.values()];
}

/** Index an already-decompressed tar buffer; members are views into it. */
export async function readTarEntriesFromBuffer(
	buffer: Uint8Array,
	options: FormatReadOptions,
): Promise<ArchiveIndexEntry[]> {
	assertInMemorySize(buffer.byteLength, options.limits);
	return readTarEntries(new TarByteStream([buffer]), bufferPayload(buffer), options);
}

/**
 * Index a decompressed tar stream that is too large to hold in memory: one
 * pass over `open()` walks the headers, and member reads open it again.
 */
export async function readTarEntriesFromStream(
	open: () => AsyncIterable<Uint8Array>,
	options: FormatReadOptions,
): Promise<ArchiveIndexEntry[]> {
	const stream = new TarByteStream(open());
	try {
		const entries = await readTarEntries(stream, streamPayload(open), options);
		// Decompress past the terminator to the end so the codec still verifies trailer CRC/length.
		await stream.skip(Number.POSITIVE_INFINITY);
		return entries;
	} finally {
		await stream.close();
	}
}

/** Index a plain tar by ranging over headers and retaining lazy member offsets. */
export const readTar: FormatReader = async (source, options) => {
	if (!Number.isSafeInteger(source.size) || source.size < 0) {
		throw new ArchiveError("Archive is too large to read safely");
	}
	try {
		return await readTarEntries(new TarSourceCursor(source), sourcePayload(source), options);
	} catch (error) {
		throw toArchiveError(error);
	}
};

/** Detect a tar header, including legacy pre-ustar archives, by its checksum. */
export function sniffTar(bytes: Uint8Array): boolean {
	if (bytes.byteLength < BLOCK_SIZE) return false;
	if (isZeroBlock(bytes)) return true;
	try {
		if (readTarString(bytes, 0, NAME_LENGTH).length === 0) return false;
		return Number.isSafeInteger(paddedSize(readTarSize(bytes, SIZE_OFFSET))) && checksumMatches(bytes);
	} catch {
		return false;
	}
}

function writeOctal(target: Uint8Array, offset: number, length: number, value: number): void {
	if (!Number.isSafeInteger(value) || value < 0) throw new ArchiveError("Invalid tar numeric value");
	const digits = value.toString(8);
	if (digits.length > length - 1) throw new ArchiveError("Tar numeric value does not fit its header field");
	const padEnd = offset + length - 1 - digits.length;
	target.fill(0x30, offset, padEnd);
	for (let i = 0; i < digits.length; i++) target[padEnd + i] = digits.charCodeAt(i);
	target[offset + length - 1] = 0;
}

function splitUstarPath(pathBytes: Uint8Array): readonly [Uint8Array, Uint8Array] | undefined {
	if (pathBytes.byteLength <= NAME_LENGTH) return [pathBytes, ZERO_BYTE];
	for (let i = pathBytes.byteLength - 1; i > 0; i--) {
		if (pathBytes[i] !== 0x2f) continue;
		const prefix = pathBytes.subarray(0, i);
		const name = pathBytes.subarray(i + 1);
		if (prefix.byteLength <= PREFIX_LENGTH && name.byteLength > 0 && name.byteLength <= NAME_LENGTH) {
			return [name, prefix];
		}
	}
	return undefined;
}

function makePaxRecord(key: string, value: string): Uint8Array {
	const body = TEXT_ENCODER.encode(`${key}=${value}\n`);
	let length = body.byteLength + 2;
	for (;;) {
		const next = String(length).length + 1 + body.byteLength;
		if (next === length) break;
		length = next;
	}
	const prefix = TEXT_ENCODER.encode(`${length} `);
	const record = new Uint8Array(length);
	record.set(prefix);
	record.set(body, prefix.byteLength);
	return record;
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
	let length = 0;
	for (const part of parts) {
		length += part.byteLength;
		if (!Number.isSafeInteger(length)) throw new ArchiveError("Tar archive is too large to encode safely");
	}
	const output = new Uint8Array(length);
	let offset = 0;
	for (const part of parts) {
		output.set(part, offset);
		offset += part.byteLength;
	}
	return output;
}

function makeHeader(name: Uint8Array, prefix: Uint8Array, size: number, mode: number, typeFlag: number): Uint8Array {
	if (name.byteLength > NAME_LENGTH || prefix.byteLength > PREFIX_LENGTH) {
		throw new ArchiveError("Tar header field is too long");
	}
	const header = new Uint8Array(BLOCK_SIZE);
	header.set(name, 0);
	writeOctal(header, MODE_OFFSET, MODE_LENGTH, mode);
	writeOctal(header, 108, 8, 0);
	writeOctal(header, 116, 8, 0);
	writeOctal(header, SIZE_OFFSET, SIZE_LENGTH, size);
	writeOctal(header, MTIME_OFFSET, MTIME_LENGTH, 0);
	header.fill(0x20, CHECKSUM_OFFSET, CHECKSUM_OFFSET + CHECKSUM_LENGTH);
	header[TYPEFLAG_OFFSET] = typeFlag;
	header.set(TEXT_ENCODER.encode(MAGIC), MAGIC_OFFSET);
	header.set(TEXT_ENCODER.encode(VERSION), VERSION_OFFSET);
	header.set(prefix, PREFIX_OFFSET);
	let checksum = 0;
	for (const byte of header) checksum += byte;
	const digits = checksum.toString(8).padStart(6, "0");
	for (let i = 0; i < 6; i++) header[CHECKSUM_OFFSET + i] = digits.charCodeAt(i);
	header[CHECKSUM_OFFSET + 6] = 0;
	header[CHECKSUM_OFFSET + 7] = 0x20;
	return header;
}

function appendPayload(parts: Uint8Array[], payload: Uint8Array): void {
	parts.push(payload);
	const padding = paddedSize(payload.byteLength) - payload.byteLength;
	if (padding > 0) parts.push(new Uint8Array(padding));
}

function appendTarEntry(
	parts: Uint8Array[],
	archivePath: string,
	payload: Uint8Array,
	directory: boolean,
	sequence: number,
): void {
	const fullPath = directory ? `${archivePath}/` : archivePath;
	const split = splitUstarPath(TEXT_ENCODER.encode(fullPath));
	const size = directory ? 0 : payload.byteLength;
	const paxRecords: Uint8Array[] = [];
	if (!split) paxRecords.push(makePaxRecord("path", fullPath));
	if (size > MAX_OCTAL_SIZE) paxRecords.push(makePaxRecord("size", String(size)));
	if (paxRecords.length > 0) {
		const paxPayload = concatBytes(paxRecords);
		const paxName = TEXT_ENCODER.encode(`PaxHeaders/${String(sequence).padStart(8, "0")}`);
		parts.push(makeHeader(paxName, ZERO_BYTE, paxPayload.byteLength, 0o644, 0x78));
		appendPayload(parts, paxPayload);
	}
	const [name, prefix] = split ?? [TEXT_ENCODER.encode(`PaxFile/${String(sequence).padStart(8, "0")}`), ZERO_BYTE];
	parts.push(
		makeHeader(name, prefix, size <= MAX_OCTAL_SIZE ? size : 0, directory ? 0o755 : 0o644, directory ? 0x35 : 0x30),
	);
	if (!directory) appendPayload(parts, payload);
}

/** Encode files as a deterministic ustar archive, using PAX records for overflow paths. */
export async function encodeTar(members: Iterable<readonly [string, Uint8Array]>): Promise<Uint8Array> {
	const parts: Uint8Array[] = [];
	const kinds = new Map<string, "directory" | "file">();
	let sequence = 0;
	for (const [rawPath, bytes] of members) {
		const directory = rawPath.endsWith("/") || rawPath.endsWith("\\");
		const normalized = normalizeArchiveEntryPath(rawPath);
		if (!normalized) throw new ArchiveError(`Invalid tar member path '${errPath(rawPath)}'`);
		if (directory && bytes.byteLength !== 0) {
			throw new ArchiveError(`Tar directory '${errPath(normalized)}' cannot contain file data`);
		}
		const segments = normalized.split("/");
		for (let i = 1; i < segments.length; i++) {
			const parent = segments.slice(0, i).join("/");
			const kind = kinds.get(parent);
			if (kind === "file") throw new ArchiveError(`Tar member '${errPath(parent)}' is not a directory`);
			if (kind === "directory") continue;
			kinds.set(parent, "directory");
			appendTarEntry(parts, parent, ZERO_BYTE, true, sequence++);
		}
		const existing = kinds.get(normalized);
		if (existing) {
			if (directory && existing === "directory") continue;
			throw new ArchiveError(`Duplicate tar member path '${errPath(normalized)}'`);
		}
		kinds.set(normalized, directory ? "directory" : "file");
		appendTarEntry(parts, normalized, bytes, directory, sequence++);
	}
	parts.push(new Uint8Array(BLOCK_SIZE * 2));
	return concatBytes(parts);
}
