import * as path from "node:path";
import { isRecord } from "../type-guards";
import { readUInt32LE, writeUInt32LE } from "./bytes";
import { ArchiveError } from "./error";
import { assertArchiveMemberSizeField, assertEntryCount, assertIndexSize } from "./limits";
import {
	assertArchivePathBytes,
	assertArchivePathString,
	formatArchivePathForError,
	normalizeArchiveEntryPath,
	normalizeArchiveLookupPath,
} from "./paths";
import type { ByteSource } from "./source";
import type { ArchiveIndexEntry, FormatReader, FormatReadOptions, MemberSource } from "./types";

const ASAR_HEADER_DECODER = new TextDecoder("utf-8", { fatal: true });
const ASAR_HEADER_ENCODER = new TextEncoder();
const ASAR_PICKLE_PREFIX = 8;
const ASAR_JSON_OFFSET = 16;
const SHA256_HEX = /^[0-9a-f]{64}$/i;

const invalidAsar = (message: string): ArchiveError => new ArchiveError(`Invalid ASAR archive: ${message}`);
const describeError = (error: unknown): string =>
	error instanceof Error && error.message ? error.message : String(error);
const alignAsarPayload = (size: number): number => size + ((4 - (size % 4)) % 4);
const isAbsoluteArchiveLink = (portable: string): boolean => portable.startsWith("/") || /^[A-Za-z]:\//.test(portable);

let unpackedMembersEnabled = true;

/**
 * Whether members an archive keeps beside itself (`<archive>.unpacked/`) are read. A host that judges the path a call
 * names before it runs turns this off, since it judged the archive only.
 */
export function setUnpackedAsarMembersEnabled(enabled: boolean): void {
	unpackedMembersEnabled = enabled;
}

function parseIntegrity(value: unknown, entryPath: string, size: number): string | undefined {
	if (value === undefined) return undefined;
	const label = formatArchivePathForError(entryPath);
	if (!isRecord(value)) throw invalidAsar(`file '${label}' has an invalid integrity record`);
	if (value.algorithm !== "SHA256") {
		throw invalidAsar(`file '${label}' uses unsupported integrity algorithm '${String(value.algorithm)}'`);
	}
	if (typeof value.hash !== "string" || !SHA256_HEX.test(value.hash)) {
		throw invalidAsar(`file '${label}' has an invalid integrity hash`);
	}
	if (typeof value.blockSize !== "number" || !Number.isSafeInteger(value.blockSize) || value.blockSize <= 0) {
		throw invalidAsar(`file '${label}' has an invalid integrity block size`);
	}
	if (!Array.isArray(value.blocks)) throw invalidAsar(`file '${label}' has invalid integrity blocks`);
	if (value.blocks.length !== Math.max(1, Math.ceil(size / value.blockSize))) {
		throw invalidAsar(`file '${label}' has an inconsistent integrity block count`);
	}
	for (const block of value.blocks) {
		if (typeof block !== "string" || !SHA256_HEX.test(block)) {
			throw invalidAsar(`file '${label}' has an invalid integrity block hash`);
		}
	}
	return value.hash.toLowerCase();
}

async function readAsarMember(
	expectedSize: number,
	expectedHash: string | undefined,
	size: number,
	memberPath: string,
	load: (label: string) => Promise<Uint8Array>,
): Promise<Uint8Array> {
	const label = formatArchivePathForError(memberPath);
	if (size !== expectedSize) throw new ArchiveError(`ASAR member '${label}' has an inconsistent size`);
	const bytes = await load(label);
	if (expectedHash && new Bun.CryptoHasher("sha256").update(bytes).digest("hex") !== expectedHash) {
		throw new ArchiveError(`ASAR member '${label}' failed SHA256 integrity verification`);
	}
	return bytes;
}

class PackedAsarMemberSource implements MemberSource {
	readonly #source: ByteSource;
	readonly #offset: number;
	readonly #size: number;
	readonly #hash: string | undefined;

	constructor(source: ByteSource, offset: number, size: number, hash: string | undefined) {
		this.#source = source;
		this.#offset = offset;
		this.#size = size;
		this.#hash = hash;
	}

	read(size: number, memberPath: string): Promise<Uint8Array> {
		return readAsarMember(this.#size, this.#hash, size, memberPath, async label => {
			let bytes: Uint8Array;
			try {
				bytes = await this.#source.read(this.#offset, this.#offset + this.#size);
			} catch (error) {
				if (error instanceof ArchiveError) throw error;
				throw new ArchiveError(`Failed to read ASAR member '${label}': ${describeError(error)}`);
			}
			if (bytes.byteLength !== this.#size) throw new ArchiveError(`ASAR member '${label}' is truncated`);
			return bytes;
		});
	}
}

class UnpackedAsarMemberSource implements MemberSource {
	readonly #filePath: string | undefined;
	readonly #size: number;
	readonly #hash: string | undefined;

	constructor(filePath: string | undefined, size: number, hash: string | undefined) {
		this.#filePath = filePath;
		this.#size = size;
		this.#hash = hash;
	}

	read(size: number, memberPath: string): Promise<Uint8Array> {
		return readAsarMember(this.#size, this.#hash, size, memberPath, async label => {
			if (!unpackedMembersEnabled) {
				throw new ArchiveError(
					`Archive file '${label}' is kept beside the archive, which this call does not cover: read it by its own path, and change such an archive with a command`,
				);
			}
			if (!this.#filePath) {
				throw new ArchiveError(`Archive file '${label}' is unpacked and requires a filesystem-backed ASAR archive`);
			}
			const file = Bun.file(this.#filePath);
			const stat = await file.stat().catch(() => {
				throw new ArchiveError(`Unpacked ASAR file '${label}' was not found`);
			});
			if (stat.isDirectory()) throw new ArchiveError(`Unpacked ASAR file '${label}' is a directory`);
			if (stat.size !== this.#size) {
				throw new ArchiveError(
					`Unpacked ASAR file '${label}' size differs from its archive header (${stat.size} != ${this.#size} bytes)`,
				);
			}
			let bytes: Uint8Array;
			try {
				bytes = await file.bytes();
			} catch (error) {
				throw new ArchiveError(`Failed to read unpacked ASAR file '${label}': ${describeError(error)}`);
			}
			if (bytes.byteLength !== this.#size) {
				throw new ArchiveError(`Unpacked ASAR file '${label}' changed while being read`);
			}
			return bytes;
		});
	}
}

async function readAsarIndex(source: ByteSource, options: FormatReadOptions): Promise<ArchiveIndexEntry[]> {
	if (!Number.isSafeInteger(source.size) || source.size < ASAR_JSON_OFFSET) throw invalidAsar("truncated header");
	const sizePickle = await source.read(0, ASAR_PICKLE_PREFIX);
	if (sizePickle.byteLength !== ASAR_PICKLE_PREFIX) throw invalidAsar("truncated size pickle");
	if (readUInt32LE(sizePickle, 0) !== 4) throw invalidAsar("invalid size pickle");
	const headerSize = readUInt32LE(sizePickle, 4);
	if (headerSize < ASAR_PICKLE_PREFIX) throw invalidAsar("header is too small");
	assertIndexSize(headerSize, options.limits, "ASAR header");
	const dataOffset = ASAR_PICKLE_PREFIX + headerSize;
	if (!Number.isSafeInteger(dataOffset) || dataOffset > source.size) {
		throw invalidAsar("header extends beyond archive boundary");
	}
	const headerPickle = await source.read(ASAR_PICKLE_PREFIX, dataOffset);
	if (headerPickle.byteLength !== headerSize) throw invalidAsar("truncated header pickle");
	const payloadSize = readUInt32LE(headerPickle, 0);
	const jsonSize = readUInt32LE(headerPickle, 4);
	if (payloadSize + 4 !== headerSize || payloadSize !== 4 + alignAsarPayload(jsonSize)) {
		throw invalidAsar("inconsistent pickle lengths");
	}
	const jsonEnd = ASAR_PICKLE_PREFIX + jsonSize;
	for (let i = jsonEnd; i < headerPickle.byteLength; i++) {
		if (headerPickle[i] !== 0) throw invalidAsar("non-zero pickle string padding");
	}
	let header: unknown;
	try {
		header = JSON.parse(ASAR_HEADER_DECODER.decode(headerPickle.subarray(ASAR_PICKLE_PREFIX, jsonEnd)));
	} catch (error) {
		throw invalidAsar(error instanceof SyntaxError ? "header is not valid JSON" : "header is not valid UTF-8");
	}
	if (!isRecord(header) || !isRecord(header.files)) throw invalidAsar("root must contain a files object");

	const entries: ArchiveIndexEntry[] = [];
	const work: { parentPath: string; parentPathBytes: number; name: string; node: unknown }[] = [];
	let scheduled = 0;
	const schedule = (files: Record<string, unknown>, parentPath: string, parentPathBytes: number): void => {
		for (const name in files) {
			assertEntryCount(++scheduled, options.limits);
			work.push({ parentPath, parentPathBytes, name, node: files[name] });
		}
	};
	schedule(header.files, "", 0);

	while (work.length > 0) {
		const { parentPath, parentPathBytes, name, node } = work.pop()!;
		const nameBytes = Buffer.byteLength(name, "utf-8");
		assertArchivePathBytes(nameBytes, "entry name", options.limits.maxPathBytes);
		if (!name || name === "." || name === ".." || /[\\/\0]/.test(name)) {
			throw invalidAsar(`invalid entry name '${formatArchivePathForError(name)}'`);
		}
		if (!isRecord(node)) throw invalidAsar(`entry '${formatArchivePathForError(name)}' must be an object`);
		const entryPathBytes = parentPathBytes + (parentPath ? 1 : 0) + nameBytes;
		assertArchivePathBytes(entryPathBytes, "member path", options.limits.maxPathBytes);
		const entryPath = parentPath ? `${parentPath}/${name}` : name;
		const label = formatArchivePathForError(entryPath);
		if (normalizeArchiveEntryPath(entryPath) !== entryPath) throw invalidAsar(`invalid entry path '${label}'`);
		if (node.unpacked !== undefined && typeof node.unpacked !== "boolean") {
			throw invalidAsar(`entry '${label}' has a non-boolean unpacked flag`);
		}
		if ("link" in node) {
			if (typeof node.link !== "string" || !node.link)
				throw invalidAsar(`entry '${label}' has an invalid link target`);
			assertArchivePathString(node.link, "link target", options.limits.maxPathBytes);
			const portable = node.link.replace(/\\/g, "/");
			const targetPath = isAbsoluteArchiveLink(portable) ? undefined : normalizeArchiveLookupPath(portable);
			if (targetPath === undefined) throw invalidAsar(`entry '${label}' links outside the archive`);
			entries.push({
				path: entryPath,
				isDirectory: false,
				size: 0,
				storage: { type: "link", targetPath, resolveTarget: true },
			});
			continue;
		}
		if ("files" in node) {
			if (!isRecord(node.files)) throw invalidAsar(`directory '${label}' must contain a files object`);
			entries.push({ path: entryPath, isDirectory: true, size: 0 });
			schedule(node.files, entryPath, entryPathBytes);
			continue;
		}
		const size = node.size;
		if (typeof size !== "number" || !Number.isSafeInteger(size) || size < 0) {
			throw invalidAsar(`file '${label}' has an invalid size`);
		}
		assertArchiveMemberSizeField(size, entryPath);
		if (node.executable !== undefined && typeof node.executable !== "boolean") {
			throw invalidAsar(`file '${label}' has a non-boolean executable flag`);
		}
		const mode = typeof node.executable === "boolean" ? 0o100000 | (node.executable ? 0o755 : 0o644) : undefined;
		const hash = parseIntegrity(node.integrity, entryPath, size);
		if (node.unpacked === true) {
			const filePath = options.archivePath
				? path.join(`${options.archivePath}.unpacked`, ...entryPath.split("/"))
				: undefined;
			entries.push({
				path: entryPath,
				isDirectory: false,
				size,
				mode,
				storage: { type: "member", source: new UnpackedAsarMemberSource(filePath, size, hash) },
			});
			continue;
		}
		if (typeof node.offset !== "string" || !/^\d+$/.test(node.offset)) {
			throw invalidAsar(`file '${label}' has an invalid offset`);
		}
		const relativeOffset = Number(node.offset);
		const memberOffset = dataOffset + relativeOffset;
		if (
			!Number.isSafeInteger(relativeOffset) ||
			!Number.isSafeInteger(memberOffset) ||
			!Number.isSafeInteger(memberOffset + size) ||
			memberOffset + size > source.size
		) {
			throw invalidAsar(`file '${label}' extends beyond archive boundary`);
		}
		entries.push({
			path: entryPath,
			isDirectory: false,
			size,
			mode,
			storage: { type: "member", source: new PackedAsarMemberSource(source, memberOffset, size, hash) },
		});
	}
	return entries;
}

/** Read an Electron ASAR index while keeping packed and unpacked member payloads lazy. */
export const readAsar: FormatReader = async (source, options) => {
	try {
		return await readAsarIndex(source, options);
	} catch (error) {
		if (error instanceof ArchiveError) throw error;
		throw new ArchiveError(`Failed to read ASAR archive: ${describeError(error)}`);
	}
};

/** Whether bytes begin with a structurally plausible Electron ASAR Pickle header. */
export function sniffAsar(bytes: Uint8Array): boolean {
	if (bytes.byteLength < ASAR_JSON_OFFSET + 1) return false;
	const headerSize = readUInt32LE(bytes, 4);
	const innerPayload = readUInt32LE(bytes, 8);
	const jsonSize = readUInt32LE(bytes, 12);
	return (
		readUInt32LE(bytes, 0) === 4 &&
		headerSize >= ASAR_PICKLE_PREFIX &&
		headerSize === innerPayload + 4 &&
		innerPayload === 4 + alignAsarPayload(jsonSize) &&
		jsonSize > 0 &&
		bytes[ASAR_JSON_OFFSET] === 0x7b
	);
}

/** Encode file members in Electron's Pickle-framed ASAR layout. */
export async function encodeAsar(members: Iterable<readonly [string, Uint8Array]>): Promise<Uint8Array> {
	try {
		const root: { files: Record<string, unknown> } = { files: Object.create(null) as Record<string, unknown> };
		const payloads: Uint8Array[] = [];
		let payloadSize = 0;
		for (const member of members) {
			if (
				!Array.isArray(member) ||
				member.length !== 2 ||
				typeof member[0] !== "string" ||
				!(member[1] instanceof Uint8Array)
			) {
				throw new ArchiveError("ASAR members must be [path, Uint8Array] pairs");
			}
			const portable = member[0].replace(/\\/g, "/");
			const memberPath = normalizeArchiveEntryPath(portable);
			if (
				memberPath === undefined ||
				isAbsoluteArchiveLink(portable) ||
				portable.includes("\0") ||
				portable.split("/").some(part => !part || part === "." || part === "..")
			) {
				throw new ArchiveError(`Invalid ASAR member path '${formatArchivePathForError(member[0])}'`);
			}
			const parts = memberPath.split("/");
			let directory = root;
			for (let i = 0; i < parts.length - 1; i++) {
				const part = parts[i]!;
				const existing = directory.files[part];
				if (existing && !isRecord((existing as { files?: unknown }).files)) {
					throw new ArchiveError(
						`ASAR member path '${memberPath}' crosses file '${parts.slice(0, i + 1).join("/")}'`,
					);
				}
				directory = (directory.files[part] ??= {
					files: Object.create(null) as Record<string, unknown>,
				}) as {
					files: Record<string, unknown>;
				};
			}
			const name = parts.at(-1)!;
			if (directory.files[name]) throw new ArchiveError(`Duplicate or conflicting ASAR member path '${memberPath}'`);
			if (!Number.isSafeInteger(member[1].byteLength) || !Number.isSafeInteger(payloadSize + member[1].byteLength)) {
				throw new ArchiveError("ASAR payload is too large to encode safely");
			}
			directory.files[name] = { size: member[1].byteLength, offset: String(payloadSize) };
			payloads.push(member[1]);
			payloadSize += member[1].byteLength;
		}
		const jsonBytes = ASAR_HEADER_ENCODER.encode(JSON.stringify(root));
		const innerPayloadSize = 4 + alignAsarPayload(jsonBytes.byteLength);
		const headerSize = 4 + innerPayloadSize;
		if (jsonBytes.byteLength > 0xffffffff || headerSize > 0xffffffff) {
			throw new ArchiveError("ASAR header is too large to encode");
		}
		const dataOffset = ASAR_PICKLE_PREFIX + headerSize;
		const archiveSize = dataOffset + payloadSize;
		if (!Number.isSafeInteger(archiveSize)) throw new ArchiveError("ASAR archive is too large to encode safely");
		let output: Uint8Array;
		try {
			output = new Uint8Array(archiveSize);
		} catch {
			throw new ArchiveError("ASAR archive is too large to encode in memory");
		}
		writeUInt32LE(output, 0, 4);
		writeUInt32LE(output, 4, headerSize);
		writeUInt32LE(output, 8, innerPayloadSize);
		writeUInt32LE(output, 12, jsonBytes.byteLength);
		output.set(jsonBytes, ASAR_JSON_OFFSET);
		let offset = dataOffset;
		for (const payload of payloads) {
			output.set(payload, offset);
			offset += payload.byteLength;
		}
		return output;
	} catch (error) {
		if (error instanceof ArchiveError) throw error;
		throw new ArchiveError(`Failed to encode ASAR archive: ${describeError(error)}`);
	}
}
