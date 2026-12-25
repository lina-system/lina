import { promisify } from "node:util";
import type * as Zlib from "node:zlib";
import { toArchiveError } from "../error";
import { type ByteSource, decodeByteSource, STREAM_CHUNK_SIZE } from "../source";

let zlibCache: typeof Zlib | undefined;
let zstdCompressAsync: ((buf: Zlib.InputType, options?: Zlib.ZstdOptions) => Promise<Buffer>) | undefined;
let zstdDecompressAsync: ((buf: Zlib.InputType, options?: Zlib.ZstdOptions) => Promise<Buffer>) | undefined;
const getZlib = (): typeof Zlib => (zlibCache ??= require("node:zlib") as typeof Zlib);

/** zstd frame magic: 28 b5 2f fd. */
export function isZstd(bytes: Uint8Array): boolean {
	return bytes.byteLength >= 4 && bytes[0] === 0x28 && bytes[1] === 0xb5 && bytes[2] === 0x2f && bytes[3] === 0xfd;
}

/** Decompress one zstd frame, bounded to `maxOutput` bytes. */
export async function zstdDecompress(bytes: Uint8Array, maxOutput: number): Promise<Uint8Array> {
	try {
		return await (zstdDecompressAsync ??= promisify(getZlib().zstdDecompress))(bytes, {
			maxOutputLength: Math.max(maxOutput, 1),
		});
	} catch (error) {
		throw toArchiveError(error);
	}
}

/** Decompress a zstd source as a stream of chunks, bounded to `maxOutput` bytes. */
export function zstdDecompressStream(source: ByteSource, maxOutput: number): AsyncGenerator<Uint8Array> {
	return decodeByteSource(source, getZlib().createZstdDecompress({ chunkSize: STREAM_CHUNK_SIZE }), maxOutput);
}

/** Compress bytes as one zstd frame (tar.zst writing). */
export function zstdCompress(bytes: Uint8Array): Promise<Uint8Array> {
	return (zstdCompressAsync ??= promisify(getZlib().zstdCompress))(bytes);
}
