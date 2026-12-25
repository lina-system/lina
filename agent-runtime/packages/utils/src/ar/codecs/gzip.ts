import { promisify } from "node:util";
import type * as Zlib from "node:zlib";
import { toArchiveError } from "../error";
import { type ByteSource, decodeByteSource, STREAM_CHUNK_SIZE } from "../source";

let zlibCache: typeof Zlib | undefined;
let gzipAsync: ((buf: Zlib.InputType, options?: Zlib.ZlibOptions) => Promise<Buffer>) | undefined;
let gunzipAsync: ((buf: Zlib.InputType, options?: Zlib.ZlibOptions) => Promise<Buffer>) | undefined;
const getZlib = (): typeof Zlib => (zlibCache ??= require("node:zlib") as typeof Zlib);

/** gzip magic: 0x1f 0x8b. */
export function isGzip(bytes: Uint8Array): boolean {
	return bytes.byteLength >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
}

/** Decompress one gzip stream, bounded so a gzip bomb cannot inflate without limit. */
export async function gzipDecompress(bytes: Uint8Array, maxOutput: number): Promise<Uint8Array> {
	try {
		return await (gunzipAsync ??= promisify(getZlib().gunzip))(bytes, { maxOutputLength: Math.max(maxOutput, 1) });
	} catch (error) {
		throw toArchiveError(error);
	}
}

/** Decompress a gzip source as a stream of chunks, bounded to `maxOutput` bytes. */
export function gzipDecompressStream(source: ByteSource, maxOutput: number): AsyncGenerator<Uint8Array> {
	return decodeByteSource(source, getZlib().createGunzip({ chunkSize: STREAM_CHUNK_SIZE }), maxOutput);
}

/** Compress bytes as one gzip stream (tar.gz writing). */
export function gzipCompress(bytes: Uint8Array): Promise<Uint8Array> {
	return (gzipAsync ??= promisify(getZlib().gzip))(bytes);
}
