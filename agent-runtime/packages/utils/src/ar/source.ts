import { Readable, type Transform } from "node:stream";
import { formatBytes } from "../format";
import { LRUCache } from "../lru";
import { ArchiveError, toArchiveError } from "./error";
import { type ArchiveLimits, assertInMemorySize } from "./limits";

/** Byte window into an archive (ranged file, memory, or HTTP) so payloads stay lazy. */
export interface ByteSource {
	readonly size: number;
	read(start: number, end: number): Promise<Uint8Array>;
}

function assertValidRange(start: number, end: number): void {
	if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || end < start) {
		throw new ArchiveError("Invalid archive range");
	}
}

export function memoryByteSource(buffer: Uint8Array): ByteSource {
	return {
		size: buffer.byteLength,
		async read(start, end) {
			assertValidRange(start, end);
			if (end > buffer.byteLength) throw new ArchiveError("Invalid archive: truncated data");
			return buffer.subarray(start, end);
		},
	};
}

export function fileByteSource(filePath: string): ByteSource {
	const file = Bun.file(filePath);
	const size = file.size;
	if (!Number.isSafeInteger(size)) throw new ArchiveError("Archive is too large to read safely");
	return {
		size,
		async read(start, end) {
			assertValidRange(start, end);
			const bytes = await file.slice(start, end).bytes();
			if (bytes.byteLength !== end - start) throw new ArchiveError("Invalid archive: truncated data");
			return bytes;
		},
	};
}

export async function readAllBytes(source: ByteSource): Promise<Uint8Array> {
	return source.read(0, source.size);
}

export async function readWholeArchive(source: ByteSource, limits: ArchiveLimits, format: string): Promise<Uint8Array> {
	assertInMemorySize(source.size, limits);
	let bytes: Uint8Array;
	try {
		bytes = await readAllBytes(source);
	} catch (error) {
		if (error instanceof ArchiveError) throw error;
		throw new ArchiveError(
			`Unable to read ${format} archive: ${error instanceof Error ? error.message : String(error)}`,
		);
	}
	if (bytes.byteLength !== source.size) throw new ArchiveError(`Invalid ${format} archive: truncated data`);
	return bytes;
}

export const STREAM_CHUNK_SIZE = 1024 * 1024;

async function* readChunks(source: ByteSource): AsyncGenerator<Uint8Array> {
	for (let start = 0; start < source.size; start += STREAM_CHUNK_SIZE) {
		yield await source.read(start, Math.min(source.size, start + STREAM_CHUNK_SIZE));
	}
}

/** Decompress a {@link ByteSource} chunk-by-chunk, capping output at `maxOutput` bytes. */
export async function* decodeByteSource(
	source: ByteSource,
	decoder: Transform,
	maxOutput: number,
): AsyncGenerator<Uint8Array> {
	const input = Readable.from(readChunks(source));
	input.once("error", error => decoder.destroy(error));
	let output = 0;
	try {
		for await (const chunk of input.pipe(decoder)) {
			output += chunk.byteLength;
			if (output > maxOutput) {
				throw new ArchiveError(`Archive decompresses past the ${formatBytes(maxOutput)} stream limit`);
			}
			yield chunk;
		}
	} catch (error) {
		throw toArchiveError(error);
	} finally {
		input.destroy();
	}
}

interface HttpByteSourceOptions {
	headers?: Record<string, string>;
	fetch?: typeof fetch;
	maxFallbackBytes?: number;
}

const HTTP_FALLBACK_CAP = 256 * 1024 * 1024;

/** ByteSource over HTTP(S) range requests; falls back to one bounded buffer when Range is ignored. */
export async function httpByteSource(url: string | URL, options: HttpByteSourceOptions = {}): Promise<ByteSource> {
	const doFetch = options.fetch ?? fetch;
	const probe = await doFetch(url, { headers: { ...options.headers, range: "bytes=0-0" } });
	if (probe.status === 200) {
		const cap = options.maxFallbackBytes ?? HTTP_FALLBACK_CAP;
		const declared = Number(probe.headers.get("content-length") ?? 0);
		if (declared > cap) {
			throw new ArchiveError(
				`Remote archive is too large to buffer without range support (${declared} > ${cap} bytes)`,
			);
		}
		const bytes = new Uint8Array(await probe.arrayBuffer());
		if (bytes.byteLength > cap) {
			throw new ArchiveError(`Remote archive is too large to buffer without range support (> ${cap} bytes)`);
		}
		return memoryByteSource(bytes);
	}
	await probe.body?.cancel();
	if (probe.status !== 206) throw new ArchiveError(`Remote archive request failed (HTTP ${probe.status})`);
	const contentRange = probe.headers.get("content-range");
	const total = contentRange ? Number(/\/(\d+)$/.exec(contentRange)?.[1]) : Number.NaN;
	if (!Number.isSafeInteger(total) || total < 0) {
		throw new ArchiveError("Remote archive did not report a valid size in Content-Range");
	}
	return {
		size: total,
		async read(start, end) {
			assertValidRange(start, end);
			if (start === end) return new Uint8Array(0);
			const response = await doFetch(url, {
				headers: { ...options.headers, range: `bytes=${start}-${end - 1}` },
			});
			if (response.status !== 206) {
				await response.body?.cancel();
				throw new ArchiveError(`Remote archive range request failed (HTTP ${response.status})`);
			}
			const bytes = new Uint8Array(await response.arrayBuffer());
			if (bytes.byteLength !== end - start) throw new ArchiveError("Invalid archive: truncated data");
			return bytes;
		},
	};
}

interface CachingByteSourceOptions {
	blockSize?: number;
	maxBlocks?: number;
}

/** Aligned-block LRU cache coalescing small header reads; reads spanning >2 blocks bypass it. */
export function cachingByteSource(source: ByteSource, options: CachingByteSourceOptions = {}): ByteSource {
	const blockSize = options.blockSize ?? 256 * 1024;
	const blocks = new LRUCache<number, Promise<Uint8Array>>({ max: options.maxBlocks ?? 64 });
	const readBlock = (index: number): Promise<Uint8Array> => {
		const cached = blocks.get(index);
		if (cached) return cached;
		const start = index * blockSize;
		const pending = source.read(start, Math.min(start + blockSize, source.size));
		blocks.set(index, pending);
		pending.catch(() => blocks.delete(index));
		return pending;
	};
	return {
		size: source.size,
		async read(start, end) {
			assertValidRange(start, end);
			if (end > source.size) throw new ArchiveError("Invalid archive: truncated data");
			if (start === end) return new Uint8Array(0);
			const firstBlock = Math.floor(start / blockSize);
			const lastBlock = Math.floor((end - 1) / blockSize);
			if (lastBlock - firstBlock > 1) return source.read(start, end);
			const out = new Uint8Array(end - start);
			for (let index = firstBlock; index <= lastBlock; index++) {
				const block = await readBlock(index);
				const blockStart = index * blockSize;
				const from = Math.max(start, blockStart);
				const to = Math.min(end, blockStart + block.byteLength);
				if (to < Math.min(end, blockStart + blockSize)) throw new ArchiveError("Invalid archive: truncated data");
				out.set(block.subarray(from - blockStart, to - blockStart), from - start);
			}
			return out;
		},
	};
}
