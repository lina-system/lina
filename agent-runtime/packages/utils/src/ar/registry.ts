import * as path from "node:path";
import { formatBytes } from "../format";
import { readArj, sniffArj } from "./arj";
import { readAsar, sniffAsar } from "./asar";
import { readUInt32LE } from "./bytes";
import { readCab, sniffCab } from "./cab";
import { bzip2Decompress, isBzip2 } from "./codecs/bzip2";
import { gzipDecompressStream, isGzip } from "./codecs/gzip";
import { lzmaAloneDecompress } from "./codecs/lzma";
import { isCompressZ, lzwDecompress } from "./codecs/lzw";
import { isXz, xzDecompress } from "./codecs/xz";
import { isZstd, zstdDecompressStream } from "./codecs/zstd";
import { readCpio, sniffCpio } from "./cpio";
import { readDeb, sniffDeb } from "./deb";
import { ArchiveError } from "./error";
import { readIso, sniffIso } from "./iso";
import { assertInMemorySize } from "./limits";
import { readLzh, sniffLzh } from "./lzh";
import { readRar, sniffRar } from "./rar";
import { readRpm, sniffRpm } from "./rpm";
import { readSevenZip, sniffSevenZip } from "./sevenzip";
import { type ByteSource, readAllBytes } from "./source";
import { readTar, readTarEntriesFromBuffer, readTarEntriesFromStream, sniffTar } from "./tar";
import type { ArchiveFormat, ArchiveIndexEntry, FormatReader, FormatReadOptions, MemberSource } from "./types";
import { readUnixAr, sniffUnixAr } from "./unix-ar";
import { readZip, sniffZip } from "./zip";

/** Extensions recognized per format, lowercase, without the leading dot. */
const FORMAT_EXTENSIONS: Record<ArchiveFormat, readonly string[]> = {
	zip: ["zip", "jar", "war", "ear", "apk", "whl", "ipa", "xpi", "vsix", "nupkg", "cbz"],
	tar: ["tar"],
	"tar.gz": ["tar.gz", "tgz"],
	"tar.bz2": ["tar.bz2", "tbz2", "tbz"],
	"tar.xz": ["tar.xz", "txz"],
	"tar.zst": ["tar.zst", "tzst"],
	"tar.Z": ["tar.z"],
	asar: ["asar"],
	rar: ["rar", "cbr"],
	"7z": ["7z"],
	iso: ["iso"],
	cab: ["cab"],
	cpio: ["cpio"],
	rpm: ["rpm"],
	ar: ["ar", "a", "lib"],
	deb: ["deb"],
	lzh: ["lzh", "lha"],
	arj: ["arj"],
	gz: ["gz"],
	bz2: ["bz2"],
	xz: ["xz"],
	zst: ["zst"],
	Z: ["z"],
	lzma: ["lzma"],
};

const EXTENSION_TABLE: readonly (readonly [string, ArchiveFormat])[] = Object.entries(FORMAT_EXTENSIONS)
	.flatMap(([format, extensions]) => extensions.map(ext => [ext, format as ArchiveFormat] as const))
	.sort((left, right) => right[0].length - left[0].length);

/** Longest-first regex alternation shared with `parseArchivePathCandidates` so extension recognition never drifts. */
export const ARCHIVE_EXTENSION_ALTERNATION = EXTENSION_TABLE.map(([ext]) => ext.replace(/\./g, "\\.")).join("|");

export function archiveFormatFromPath(filePath: string): ArchiveFormat | undefined {
	const normalized = filePath.toLowerCase();
	for (const [ext, format] of EXTENSION_TABLE) if (normalized.endsWith(`.${ext}`)) return format;
	return undefined;
}

function stemMemberName(archivePath: string | undefined): string {
	if (!archivePath) return "data";
	const base = path.basename(archivePath.replace(/\\/g, "/"));
	const lower = base.toLowerCase();
	for (const [ext] of EXTENSION_TABLE) {
		if (lower.length > ext.length + 1 && lower.endsWith(`.${ext}`))
			return base.slice(0, base.length - ext.length - 1);
	}
	return base || "data";
}

class BufferMember implements MemberSource {
	#bytes: Uint8Array;
	constructor(bytes: Uint8Array) {
		this.#bytes = bytes;
	}
	async read(): Promise<Uint8Array> {
		return this.#bytes;
	}
}

async function readDecompressed(inner: Uint8Array, options: FormatReadOptions): Promise<ArchiveIndexEntry[]> {
	assertInMemorySize(inner.byteLength, options.limits);
	if (sniffTar(inner)) return readTarEntriesFromBuffer(inner, options);
	return [
		{
			path: stemMemberName(options.archivePath),
			isDirectory: false,
			size: inner.byteLength,
			storage: { type: "member", source: new BufferMember(inner) },
		},
	];
}

function compressedReader(decompress: (bytes: Uint8Array, maxOutput: number) => Promise<Uint8Array>): FormatReader {
	return async (source, options) => {
		assertInMemorySize(source.size, options.limits);
		return readDecompressed(await decompress(await readAllBytes(source), options.limits.maxInMemorySize), options);
	};
}

function streamedReader(
	decompress: (source: ByteSource, maxOutput: number) => AsyncIterable<Uint8Array>,
): FormatReader {
	return async (source, options) => {
		const { maxInMemorySize, maxStreamSize } = options.limits;
		const chunks: Uint8Array[] = [];
		let size = 0;
		for await (const chunk of decompress(source, maxStreamSize)) {
			chunks.push(chunk);
			size += chunk.byteLength;
			if (size > maxInMemorySize) break;
		}
		// Copy out what is needed, then drop chunks so they are not retained alongside it.
		const kept = Buffer.concat(chunks, size <= maxInMemorySize ? size : Math.min(size, 512));
		chunks.length = 0;
		if (size <= maxInMemorySize) return readDecompressed(kept, options);
		if (!sniffTar(kept)) {
			throw new ArchiveError(
				`Archive is too large to read in memory (decompressed > ${formatBytes(maxInMemorySize)} limit)`,
			);
		}
		return readTarEntriesFromStream(() => decompress(source, maxStreamSize), options);
	};
}

const gzipStream = streamedReader(gzipDecompressStream);
const bzip2 = compressedReader(bzip2Decompress);
const xz = compressedReader(xzDecompress);
const zstdStream = streamedReader(zstdDecompressStream);
const lzw = compressedReader(lzwDecompress);

const READERS: Record<ArchiveFormat, FormatReader> = {
	zip: readZip,
	tar: readTar,
	"tar.gz": gzipStream,
	"tar.bz2": bzip2,
	"tar.xz": xz,
	"tar.zst": zstdStream,
	"tar.Z": lzw,
	asar: readAsar,
	rar: readRar,
	"7z": readSevenZip,
	iso: readIso,
	cab: readCab,
	cpio: readCpio,
	rpm: readRpm,
	ar: readUnixAr,
	deb: readDeb,
	lzh: readLzh,
	arj: readArj,
	gz: gzipStream,
	bz2: bzip2,
	xz,
	zst: zstdStream,
	Z: lzw,
	lzma: compressedReader(lzmaAloneDecompress),
};

export function formatReaderFor(format: ArchiveFormat): FormatReader {
	return READERS[format];
}

// Magic-at-zero formats first, then structural probes, compression wrappers, offset magics (tar/ISO), then ZIP EOCD tail scan.
const SNIFFERS: readonly (readonly [ArchiveFormat, (bytes: Uint8Array) => boolean])[] = [
	["zip", sniffZip],
	["rar", sniffRar],
	["7z", sniffSevenZip],
	["cab", sniffCab],
	["rpm", sniffRpm],
	["arj", sniffArj],
	["lzh", sniffLzh],
	["cpio", sniffCpio],
	["deb", sniffDeb],
	["ar", sniffUnixAr],
	["asar", sniffAsar],
	["tar.gz", isGzip],
	["tar.bz2", isBzip2],
	["tar.xz", isXz],
	["tar.zst", isZstd],
	["tar.Z", isCompressZ],
	["iso", sniffIso],
	["tar", sniffTar],
];

export function sniffArchiveFormat(bytes: Uint8Array): ArchiveFormat | undefined {
	for (const [format, sniff] of SNIFFERS) if (sniff(bytes)) return format;
	// ZIP with prepended SFX data: bounded backward scan for end-of-central-directory signature.
	const limit = Math.max(0, bytes.byteLength - 22 - 0xffff);
	for (let offset = bytes.byteLength - 22; offset >= limit; offset--) {
		if (readUInt32LE(bytes, offset) === 0x06054b50) return "zip";
	}
	return undefined;
}
