import * as path from "node:path";
import type * as Zlib from "node:zlib";
import {
	readUInt16LE,
	readUInt32LE,
	readUInt64LE,
	UTF8_DECODER,
	writeUInt16LE,
	writeUInt32LE,
	writeUInt64LE,
} from "./bytes";
import { crc32 } from "./checksums";
import { bzip2Decompress } from "./codecs/bzip2";
import { lzmaDecompress } from "./codecs/lzma";
import { xzDecompress } from "./codecs/xz";
import { zstdDecompress } from "./codecs/zstd";
import { ArchiveError } from "./error";
import {
	type ArchiveLimits,
	assertArchiveMemberSize,
	assertArchiveMemberSizeField,
	assertEntryCount,
	assertIndexSize,
} from "./limits";
import {
	assertArchivePathBytes,
	assertArchivePathString,
	isArchiveDirectoryName,
	normalizeArchiveEntryPath,
	normalizeArchiveLookupPath,
} from "./paths";
import type { ByteSource } from "./source";
import type { ArchiveIndexEntry, FormatReader, FormatReadOptions, MemberSource } from "./types";

let zlibCache: typeof Zlib | undefined;
const getZlib = (): typeof Zlib => (zlibCache ??= require("node:zlib") as typeof Zlib);

const LOCAL_HEADER_SIG = 0x04034b50;
const CENTRAL_HEADER_SIG = 0x02014b50;
const ZIP64_EOCD_SIG = 0x06064b50;
const ZIP64_LOCATOR_SIG = 0x07064b50;
const EOCD_SIG = 0x06054b50;
const DATA_DESCRIPTOR_SIG = 0x08074b50;
const EOCD_LENGTH = 22;
const ZIP64_EOCD_LENGTH = 56;
const ZIP64_LOCATOR_LENGTH = 20;
const U16_MAX = 0xffff;
const U32_MAX = 0xffffffff;
const UTF8_FLAG = 0x0800;
const ENCRYPTED_FLAGS = 0x0001 | 0x0040;
const UNIX_HOST = 3;
const OSX_HOST = 19;
const FILE_TYPE_MASK = 0o170000;
const WINDOWS_EPOCH_FILETIME_MS = 11_644_473_600_000n;
const SUPPORTED_METHODS = new Set([0, 8, 12, 14, 20, 93, 95]);

const UTF8_FATAL_DECODER = new TextDecoder("utf-8", { fatal: true });
const LEGACY_NAME_DECODER = new TextDecoder("windows-1252");
const TEXT_ENCODER = new TextEncoder();

interface CentralDirectoryInfo {
	entries: number;
	offset: number;
	size: number;
	physicalEnd: number;
	archiveOffset: number;
}

interface ParsedExtra {
	zip64?: Uint8Array;
	unicodePath?: string;
	mtimeMs?: number;
}

const zipError = (msg: string): ArchiveError => new ArchiveError(`Invalid ZIP archive: ${msg}`);
const archiveError = (error: unknown, context: string): ArchiveError =>
	error instanceof ArchiveError
		? error
		: new ArchiveError(`${context}: ${error instanceof Error ? error.message : String(error)}`);

function checkedEnd(start: number, size: number, archiveSize: number, what: string): number {
	if (!Number.isSafeInteger(start) || !Number.isSafeInteger(size) || start < 0 || size < 0) {
		throw zipError(`${what} has an invalid range`);
	}
	const end = start + size;
	if (!Number.isSafeInteger(end) || end > archiveSize) throw zipError(`${what} exceeds archive size`);
	return end;
}

function findEocd(tail: Uint8Array): number {
	for (let offset = tail.byteLength - EOCD_LENGTH; offset >= 0; offset--) {
		if (
			readUInt32LE(tail, offset) === EOCD_SIG &&
			offset + EOCD_LENGTH + readUInt16LE(tail, offset + 20) === tail.byteLength
		) {
			return offset;
		}
	}
	throw zipError("missing end of central directory");
}

async function readZip64Info(
	source: ByteSource,
	tail: Uint8Array,
	tailStart: number,
	eocdOffset: number,
): Promise<CentralDirectoryInfo | undefined> {
	const locatorOffset = eocdOffset - ZIP64_LOCATOR_LENGTH;
	if (locatorOffset < 0) return undefined;
	const locator =
		locatorOffset >= tailStart
			? tail.subarray(locatorOffset - tailStart, locatorOffset - tailStart + ZIP64_LOCATOR_LENGTH)
			: await source.read(locatorOffset, eocdOffset);
	if (locator.byteLength !== ZIP64_LOCATOR_LENGTH || readUInt32LE(locator, 0) !== ZIP64_LOCATOR_SIG) {
		return undefined;
	}
	if (readUInt32LE(locator, 4) !== 0 || readUInt32LE(locator, 16) !== 1) {
		throw new ArchiveError("Multi-volume ZIP archives are not supported");
	}
	const declared = readUInt64LE(locator, 8);
	const adjacent = locatorOffset - ZIP64_EOCD_LENGTH;
	for (const candidate of adjacent >= 0 && adjacent !== declared ? [declared, adjacent] : [declared]) {
		if (candidate < 0 || candidate + ZIP64_EOCD_LENGTH > source.size) continue;
		const record = await source.read(candidate, candidate + ZIP64_EOCD_LENGTH);
		if (record.byteLength !== ZIP64_EOCD_LENGTH || readUInt32LE(record, 0) !== ZIP64_EOCD_SIG) continue;
		const extensibleSize = readUInt64LE(record, 4);
		if (extensibleSize < 44 || candidate + 12 + extensibleSize !== locatorOffset) continue;
		if (readUInt32LE(record, 16) !== 0 || readUInt32LE(record, 20) !== 0) {
			throw new ArchiveError("Multi-volume ZIP archives are not supported");
		}
		const entries = readUInt64LE(record, 32);
		if (readUInt64LE(record, 24) !== entries) throw new ArchiveError("Multi-volume ZIP archives are not supported");
		return {
			entries,
			size: readUInt64LE(record, 40),
			offset: readUInt64LE(record, 48),
			physicalEnd: candidate,
			archiveOffset: 0,
		};
	}
	throw zipError("missing ZIP64 end of central directory");
}

async function readCentralDirectoryInfo(source: ByteSource, limits: ArchiveLimits): Promise<CentralDirectoryInfo> {
	if (source.size < EOCD_LENGTH) throw zipError("missing end of central directory");
	const tailLength = Math.min(source.size, EOCD_LENGTH + U16_MAX);
	const tailStart = source.size - tailLength;
	const tail = await source.read(tailStart, source.size);
	if (tail.byteLength !== tailLength) throw zipError("truncated end of central directory");
	const eocdIndex = findEocd(tail);
	const eocdOffset = tailStart + eocdIndex;
	const u16 = (at: number): number => readUInt16LE(tail, eocdIndex + at);
	const u32 = (at: number): number => readUInt32LE(tail, eocdIndex + at);
	const entriesOnDisk = u16(8);
	let entries = u16(10);
	let size = u32(12);
	let offset = u32(16);
	if (
		u16(4) !== 0 ||
		u16(6) !== 0 ||
		(entriesOnDisk !== U16_MAX && entries !== U16_MAX && entriesOnDisk !== entries)
	) {
		throw new ArchiveError("Multi-volume ZIP archives are not supported");
	}
	const needsZip64 = entriesOnDisk === U16_MAX || entries === U16_MAX || size === U32_MAX || offset === U32_MAX;
	const zip64 = await readZip64Info(source, tail, tailStart, eocdOffset);
	let physicalEnd = eocdOffset;
	if (zip64) ({ entries, size, offset, physicalEnd } = zip64);
	else if (needsZip64) throw zipError("missing ZIP64 central-directory metadata");
	assertEntryCount(entries, limits);
	assertIndexSize(size, limits, "ZIP central directory");
	if (entries > Math.floor(size / 46)) throw zipError("truncated central directory");
	let resolved = offset;
	if (entries > 0) {
		const adjacent = physicalEnd - size;
		let found: number | undefined;
		for (const candidate of adjacent !== offset ? [offset, adjacent] : [offset]) {
			if (candidate < 0 || candidate + 4 > source.size || candidate + size > source.size) continue;
			const sig = await source.read(candidate, candidate + 4);
			if (sig.byteLength === 4 && readUInt32LE(sig, 0) === CENTRAL_HEADER_SIG) {
				found = candidate;
				break;
			}
		}
		if (found === undefined) throw zipError("central directory is out of bounds or malformed");
		resolved = found;
	}
	checkedEnd(resolved, size, source.size, "central directory");
	return { entries, size, offset: resolved, physicalEnd, archiveOffset: resolved - offset };
}

function parseNtfsMtime(data: Uint8Array): number | undefined {
	for (let offset = 4; offset + 4 <= data.byteLength;) {
		const tag = readUInt16LE(data, offset);
		const size = readUInt16LE(data, offset + 2);
		const end = offset + 4 + size;
		if (end > data.byteLength) throw zipError("malformed NTFS extra field");
		if (tag === 1 && size >= 8) {
			let filetime = 0n;
			for (let i = 7; i >= 0; i--) filetime = (filetime << 8n) | BigInt(data[offset + 4 + i]!);
			const ms = Number(filetime / 10_000n - WINDOWS_EPOCH_FILETIME_MS);
			return Number.isSafeInteger(ms) ? ms : undefined;
		}
		offset = end;
	}
	return undefined;
}

function parseDosMtime(time: number, date: number): number | undefined {
	if (date === 0) return undefined;
	const year = 1980 + ((date >>> 9) & 0x7f);
	const month = ((date >>> 5) & 0x0f) - 1;
	const day = date & 0x1f;
	const hour = (time >>> 11) & 0x1f;
	const minute = (time >>> 5) & 0x3f;
	const second = (time & 0x1f) * 2;
	if (month < 0 || month > 11 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) return undefined;
	const value = new Date(year, month, day, hour, minute, second).getTime();
	return Number.isFinite(value) ? value : undefined;
}

function parseExtra(extra: Uint8Array, rawName: Uint8Array): ParsedExtra {
	const result: ParsedExtra = {};
	for (let offset = 0; offset < extra.byteLength;) {
		if (offset + 4 > extra.byteLength) throw zipError("truncated extra-field header");
		const id = readUInt16LE(extra, offset);
		const end = offset + 4 + readUInt16LE(extra, offset + 2);
		if (end > extra.byteLength) throw zipError("malformed extra field");
		const data = extra.subarray(offset + 4, end);
		if (id === 0x0001) {
			result.zip64 = data;
		} else if (id === 0x7075) {
			if (data.byteLength < 5) throw zipError("Unicode path extra field is too small");
			if (data[0] === 1 && readUInt32LE(data, 1) === crc32(rawName)) {
				try {
					result.unicodePath = UTF8_FATAL_DECODER.decode(data.subarray(5));
				} catch {
					// A bad optional Unicode path falls back to the header name.
				}
			}
		} else if (id === 0x5455) {
			if (data.byteLength < 1 || ((data[0]! & 1) !== 0 && data.byteLength < 5)) {
				throw zipError("extended timestamp extra field is too small");
			}
			if ((data[0]! & 1) !== 0) result.mtimeMs = (readUInt32LE(data, 1) | 0) * 1000;
		} else if (id === 0x000a && result.mtimeMs === undefined) {
			result.mtimeMs = parseNtfsMtime(data);
		}
		offset = end;
	}
	return result;
}

async function decodeMember(
	compressed: Uint8Array,
	method: number,
	size: number,
	memberPath: string,
): Promise<Uint8Array> {
	try {
		switch (method) {
			case 0:
				return compressed;
			case 8:
				return getZlib().inflateRawSync(compressed, { maxOutputLength: Math.max(size, 1) });
			case 12:
				return await bzip2Decompress(compressed, size);
			case 14:
				if (compressed.byteLength < 9 || compressed[2] !== 5 || compressed[3] !== 0) {
					throw zipError(`malformed LZMA properties for '${memberPath}'`);
				}
				return await lzmaDecompress(compressed.subarray(4, 9), compressed.subarray(9), size);
			case 20:
			case 93:
				return await zstdDecompress(compressed, size);
			case 95:
				return await xzDecompress(compressed, size);
			default:
				throw new ArchiveError(`Unsupported ZIP compression method ${method} for '${memberPath}'`);
		}
	} catch (error) {
		throw archiveError(error, `Failed to decompress ZIP member '${memberPath}'`);
	}
}

class ZipMemberSource implements MemberSource {
	readonly #source: ByteSource;
	readonly #compressedSize: number;
	readonly #method: number;
	readonly #flags: number;
	readonly #crc: number;
	readonly #localHeaderOffset: number;
	readonly #limits: ArchiveLimits;

	constructor(
		source: ByteSource,
		compressedSize: number,
		method: number,
		flags: number,
		crc: number,
		localHeaderOffset: number,
		limits: ArchiveLimits,
	) {
		this.#source = source;
		this.#compressedSize = compressedSize;
		this.#method = method;
		this.#flags = flags;
		this.#crc = crc;
		this.#localHeaderOffset = localHeaderOffset;
		this.#limits = limits;
	}

	async read(size: number, memberPath: string): Promise<Uint8Array> {
		try {
			assertArchiveMemberSize(Math.max(size, this.#compressedSize), memberPath, this.#limits);
			if ((this.#flags & ENCRYPTED_FLAGS) !== 0 || this.#method === 99) {
				throw new ArchiveError(`Encrypted ZIP member '${memberPath}' is not supported`);
			}
			if (!SUPPORTED_METHODS.has(this.#method)) {
				throw new ArchiveError(`Unsupported ZIP compression method ${this.#method} for '${memberPath}'`);
			}
			const headerEnd = checkedEnd(
				this.#localHeaderOffset,
				30,
				this.#source.size,
				`local header for '${memberPath}'`,
			);
			const header = await this.#source.read(this.#localHeaderOffset, headerEnd);
			if (header.byteLength !== 30 || readUInt32LE(header, 0) !== LOCAL_HEADER_SIG) {
				throw zipError(`malformed local header for '${memberPath}'`);
			}
			if ((readUInt16LE(header, 6) & ENCRYPTED_FLAGS) !== 0) {
				throw new ArchiveError(`Encrypted ZIP member '${memberPath}' is not supported`);
			}
			if (readUInt16LE(header, 8) !== this.#method) {
				throw zipError(`local and central compression methods disagree for '${memberPath}'`);
			}
			const dataStart = this.#localHeaderOffset + 30 + readUInt16LE(header, 26) + readUInt16LE(header, 28);
			const dataEnd = checkedEnd(dataStart, this.#compressedSize, this.#source.size, `data for '${memberPath}'`);
			if (this.#method === 0 && this.#compressedSize !== size) {
				throw zipError(`size mismatch for '${memberPath}' (expected ${size}, got ${this.#compressedSize})`);
			}
			const compressed = await this.#source.read(dataStart, dataEnd);
			if (compressed.byteLength !== this.#compressedSize) throw zipError(`truncated data for '${memberPath}'`);
			const decoded = await decodeMember(compressed, this.#method, size, memberPath);
			if (decoded.byteLength !== size) {
				throw zipError(`size mismatch for '${memberPath}' (expected ${size}, got ${decoded.byteLength})`);
			}
			if (crc32(decoded) !== this.#crc) throw zipError(`CRC mismatch for '${memberPath}'`);
			return decoded;
		} catch (error) {
			throw archiveError(error, `Failed to read ZIP member '${memberPath}'`);
		}
	}
}

function parseCentralDirectory(
	source: ByteSource,
	directory: Uint8Array,
	info: CentralDirectoryInfo,
	options: FormatReadOptions,
): { entry: ArchiveIndexEntry; isSymlink: boolean }[] {
	const parsed: { entry: ArchiveIndexEntry; isSymlink: boolean }[] = [];
	let offset = 0;
	for (let index = 0; index < info.entries; index++) {
		const u16 = (at: number): number => readUInt16LE(directory, offset + at);
		const u32 = (at: number): number => readUInt32LE(directory, offset + at);
		if (offset + 46 > directory.byteLength) throw zipError("truncated central directory");
		if (u32(0) !== CENTRAL_HEADER_SIG) throw zipError("malformed central directory");
		const versionMadeBy = u16(4);
		const flags = u16(8);
		const method = u16(10);
		const dosTime = u16(12);
		const dosDate = u16(14);
		const crc = u32(16);
		let compressedSize = u32(20);
		let uncompressedSize = u32(24);
		const nameLength = u16(28);
		const extraLength = u16(30);
		const commentLength = u16(32);
		let diskStart = u16(34);
		const externalAttributes = u32(38);
		let localOffsetRaw = u32(42);
		const nameStart = offset + 46;
		const extraStart = nameStart + nameLength;
		const commentStart = extraStart + extraLength;
		const end = commentStart + commentLength;
		if (!Number.isSafeInteger(end) || end > directory.byteLength) throw zipError("truncated central-directory entry");
		assertArchivePathBytes(nameLength, "member path", options.limits.maxPathBytes);
		const rawName = directory.subarray(nameStart, extraStart);
		const extra = parseExtra(directory.subarray(extraStart, commentStart), rawName);
		const needUncomp = uncompressedSize === U32_MAX;
		const needComp = compressedSize === U32_MAX;
		const needLocal = localOffsetRaw === U32_MAX;
		const needDisk = diskStart === U16_MAX;
		if (needUncomp || needComp || needLocal || needDisk) {
			const zip64 = extra.zip64;
			if (!zip64) throw zipError("missing ZIP64 extra field");
			let pos = 0;
			const take = (width: 4 | 8): number => {
				if (pos + width > zip64.byteLength) throw zipError("malformed ZIP64 extra field");
				const value = width === 8 ? readUInt64LE(zip64, pos) : readUInt32LE(zip64, pos);
				pos += width;
				return value;
			};
			if (needUncomp) uncompressedSize = take(8);
			if (needComp) compressedSize = take(8);
			if (needLocal) localOffsetRaw = take(8);
			if (needDisk) diskStart = take(4);
		}
		if (diskStart !== 0) throw new ArchiveError("Multi-volume ZIP archives are not supported");
		const rawPath =
			extra.unicodePath ?? ((flags & UTF8_FLAG) !== 0 ? UTF8_DECODER : LEGACY_NAME_DECODER).decode(rawName);
		assertArchivePathString(rawPath, "member path", options.limits.maxPathBytes);
		if ((flags & ENCRYPTED_FLAGS) !== 0 || method === 99) {
			throw new ArchiveError(`Encrypted ZIP member '${rawPath}' is not supported`);
		}
		const normalizedPath = normalizeArchiveEntryPath(rawPath);
		if (normalizedPath) {
			assertArchiveMemberSizeField(Math.max(uncompressedSize, compressedSize), normalizedPath);
			const host = versionMadeBy >>> 8;
			const mode = host === UNIX_HOST || host === OSX_HOST ? externalAttributes >>> 16 : undefined;
			const fileType = mode === undefined ? 0 : mode & FILE_TYPE_MASK;
			const isDirectory =
				isArchiveDirectoryName(rawPath) || fileType === 0o040000 || (externalAttributes & 0x10) !== 0;
			const localHeaderOffset = localOffsetRaw + info.archiveOffset;
			checkedEnd(localHeaderOffset, 30, source.size, `local header for '${normalizedPath}'`);
			parsed.push({
				isSymlink: fileType === 0o120000 && !isDirectory,
				entry: {
					path: normalizedPath,
					isDirectory,
					size: isDirectory ? 0 : uncompressedSize,
					mtimeMs: extra.mtimeMs ?? parseDosMtime(dosTime, dosDate),
					mode: mode || undefined,
					storage: isDirectory
						? undefined
						: {
								type: "member",
								source: new ZipMemberSource(
									source,
									compressedSize,
									method,
									flags,
									crc,
									localHeaderOffset,
									options.limits,
								),
							},
				},
			});
			assertEntryCount(parsed.length, options.limits);
		}
		offset = end;
	}
	return parsed;
}

/** Index a ZIP/ZIP64 archive lazily from its central directory. */
export const readZip: FormatReader = async (source, options) => {
	try {
		const info = await readCentralDirectoryInfo(source, options.limits);
		if (info.size === 0) return [];
		const directory = await source.read(info.offset, info.offset + info.size);
		if (directory.byteLength !== info.size) throw zipError("truncated central directory");
		const parsed = parseCentralDirectory(source, directory, info, options);
		for (const { entry, isSymlink } of parsed) {
			if (!isSymlink) continue;
			assertArchivePathBytes(entry.size, "symlink target", options.limits.maxPathBytes);
			if (entry.storage?.type !== "member") throw zipError("symlink has no payload");
			const target = UTF8_DECODER.decode(await entry.storage.source.read(entry.size, entry.path));
			assertArchivePathString(target, "symlink target", options.limits.maxPathBytes);
			const portable = target.replace(/\\/g, "/");
			const absolute = path.posix.isAbsolute(portable) || /^[A-Za-z]:/.test(portable) || portable.includes("\0");
			const targetPath = absolute
				? undefined
				: normalizeArchiveLookupPath(path.posix.join(path.posix.dirname(entry.path), portable));
			entry.size = 0;
			entry.storage = {
				type: "link",
				targetPath: targetPath === undefined ? portable : targetPath,
				resolveTarget: targetPath !== undefined,
			};
		}
		return parsed.map(item => item.entry);
	} catch (error) {
		throw archiveError(error, "Failed to read ZIP archive");
	}
};

/** Detect a ZIP local header, empty-archive end record, or leading data descriptor. */
export function sniffZip(bytes: Uint8Array): boolean {
	if (bytes.byteLength < 4) return false;
	const signature = readUInt32LE(bytes, 0);
	return signature === LOCAL_HEADER_SIG || signature === EOCD_SIG || signature === DATA_DESCRIPTOR_SIG;
}

/** Encode deterministic stored/deflated ZIP bytes, emitting ZIP64 end records when the entry count requires them. */
export async function encodeZip(members: Iterable<readonly [string, Uint8Array]>): Promise<Uint8Array> {
	try {
		const localParts: Uint8Array[] = [];
		const centralParts: Uint8Array[] = [];
		let localSize = 0;
		let centralSize = 0;
		let count = 0;
		for (const [inputName, data] of members) {
			const portable = inputName.replace(/\\/g, "/");
			const name = normalizeArchiveEntryPath(portable);
			if (
				!name ||
				name !== portable.replace(/^\.\//, "") ||
				portable.startsWith("/") ||
				/^[A-Za-z]:/.test(portable) ||
				portable.includes("\0")
			) {
				throw new ArchiveError(`Cannot write unsafe ZIP member path '${inputName}'`);
			}
			const nameBytes = TEXT_ENCODER.encode(name);
			if (nameBytes.byteLength > U16_MAX) throw new ArchiveError(`ZIP member path '${name}' is too long to write`);
			if (data.byteLength >= U32_MAX) throw new ArchiveError(`ZIP member '${name}' is too large to write`);
			const deflated = data.byteLength === 0 ? undefined : getZlib().deflateRawSync(data);
			const payload = deflated && deflated.byteLength < data.byteLength ? deflated : data;
			if (payload.byteLength >= U32_MAX || localSize >= U32_MAX) {
				throw new ArchiveError("ZIP archive is too large to write member offsets safely");
			}
			const checksum = crc32(data);
			const method = payload === data ? 0 : 8;
			const writeCommon = (buf: Uint8Array, offset: number): void => {
				writeUInt16LE(buf, offset, 20);
				writeUInt16LE(buf, offset + 2, UTF8_FLAG);
				writeUInt16LE(buf, offset + 4, method);
				writeUInt16LE(buf, offset + 6, 0);
				writeUInt16LE(buf, offset + 8, 0x21);
				writeUInt32LE(buf, offset + 10, checksum);
				writeUInt32LE(buf, offset + 14, payload.byteLength);
				writeUInt32LE(buf, offset + 18, data.byteLength);
				writeUInt16LE(buf, offset + 22, nameBytes.byteLength);
			};
			const local = new Uint8Array(30 + nameBytes.byteLength);
			writeUInt32LE(local, 0, LOCAL_HEADER_SIG);
			writeCommon(local, 4);
			local.set(nameBytes, 30);
			localParts.push(local, payload);
			const central = new Uint8Array(46 + nameBytes.byteLength);
			writeUInt32LE(central, 0, CENTRAL_HEADER_SIG);
			writeUInt16LE(central, 4, (UNIX_HOST << 8) | 20);
			writeCommon(central, 6);
			writeUInt32LE(central, 38, (0o100644 << 16) >>> 0);
			writeUInt32LE(central, 42, localSize);
			central.set(nameBytes, 46);
			centralParts.push(central);
			localSize += local.byteLength + payload.byteLength;
			centralSize += central.byteLength;
			if (!Number.isSafeInteger(localSize + centralSize) || ++count > U32_MAX) {
				throw new ArchiveError("ZIP archive is too large to write");
			}
		}
		if (localSize >= U32_MAX || centralSize >= U32_MAX) {
			throw new ArchiveError("ZIP archive is too large to write member offsets safely");
		}
		const zip64 = count >= U16_MAX;
		const totalSize = localSize + centralSize + EOCD_LENGTH + (zip64 ? ZIP64_EOCD_LENGTH + ZIP64_LOCATOR_LENGTH : 0);
		if (!Number.isSafeInteger(totalSize)) throw new ArchiveError("ZIP archive is too large to write");
		const output = new Uint8Array(totalSize);
		let out = 0;
		for (const part of localParts) {
			output.set(part, out);
			out += part.byteLength;
		}
		for (const part of centralParts) {
			output.set(part, out);
			out += part.byteLength;
		}
		if (zip64) {
			const zip64EocdOffset = out;
			writeUInt32LE(output, out, ZIP64_EOCD_SIG);
			writeUInt64LE(output, out + 4, 44);
			writeUInt16LE(output, out + 12, 45);
			writeUInt16LE(output, out + 14, 45);
			writeUInt64LE(output, out + 24, count);
			writeUInt64LE(output, out + 32, count);
			writeUInt64LE(output, out + 40, centralSize);
			writeUInt64LE(output, out + 48, localSize);
			out += ZIP64_EOCD_LENGTH;
			writeUInt32LE(output, out, ZIP64_LOCATOR_SIG);
			writeUInt64LE(output, out + 8, zip64EocdOffset);
			writeUInt32LE(output, out + 16, 1);
			out += ZIP64_LOCATOR_LENGTH;
		}
		writeUInt32LE(output, out, EOCD_SIG);
		writeUInt16LE(output, out + 8, zip64 ? U16_MAX : count);
		writeUInt16LE(output, out + 10, zip64 ? U16_MAX : count);
		writeUInt32LE(output, out + 12, centralSize);
		writeUInt32LE(output, out + 16, localSize);
		return output;
	} catch (error) {
		throw archiveError(error, "Failed to encode ZIP archive");
	}
}
