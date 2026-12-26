import { blobExtensionForImageMimeType, normalizeBlobExtension } from "../utils/image-format";
import * as fs from "node:fs";
import * as fsp from "node:fs/promises";
import * as path from "node:path";
import {
	BLOB_HASH_RE,
	BLOB_PREFIX,
	isBlobRef,
	parseBlobRef as parseCanonicalBlobRef,
} from "@lina-agent-runtime/ai/utils/blob-ref";
import { isEexist, isEnoent, logger, Snowflake } from "@lina-agent-runtime/utils";

export { BLOB_HASH_RE, isBlobRef };

/**
 * Refresh reused blobs older than this so `omp gc`'s write-grace window covers
 * blobs whose new reference has not reached disk yet.
 */
const BLOB_REUSE_TOUCH_MS = 60_000;

export interface BlobPutOptions {
	extension?: string;
	hash?: string;
}

export interface BlobPutResult {
	hash: string;
	path: string;
	displayPath: string;
	get ref(): string;
}

function makePutResult(dir: string, data: Buffer, options?: BlobPutOptions): BlobPutResult {
	const hash =
		options?.hash !== undefined && BLOB_HASH_RE.test(options.hash)
			? options.hash
			: new Bun.SHA256().update(data).digest("hex");
	const blobPath = path.join(dir, hash);
	const ext = normalizeBlobExtension(options?.extension);
	return {
		hash,
		path: blobPath,
		displayPath: ext ? `${blobPath}.${ext}` : blobPath,
		get ref() {
			return `${BLOB_PREFIX}${hash}`;
		},
	};
}

function stagingPath(target: string): string {
	return path.join(path.dirname(target), `.${path.basename(target)}.${Snowflake.next()}.tmp`);
}

function touchIfOldSync(blobPath: string, mtimeMs: number): boolean {
	const now = new Date();
	if (now.getTime() - mtimeMs < BLOB_REUSE_TOUCH_MS) return true;
	try {
		fs.utimesSync(blobPath, now, now);
	} catch (err) {
		if (isEnoent(err)) return false;
		logger.debug("Failed to refresh reused blob mtime", { blobPath, error: String(err) });
	}
	return true;
}

async function touchIfOld(blobPath: string, mtimeMs: number): Promise<boolean> {
	const now = new Date();
	if (now.getTime() - mtimeMs < BLOB_REUSE_TOUCH_MS) return true;
	try {
		await fsp.utimes(blobPath, now, now);
	} catch (err) {
		if (isEnoent(err)) return false;
		logger.debug("Failed to refresh reused blob mtime", { blobPath, error: String(err) });
	}
	return true;
}

function writeAtomicSync(target: string, data: Buffer): void {
	const tmp = stagingPath(target);
	try {
		fs.writeFileSync(tmp, data);
		fs.renameSync(tmp, target);
	} catch (err) {
		try {
			fs.unlinkSync(tmp);
		} catch {}
		// A racing writer may have published the same bytes (Windows blocks replace on open files).
		if (fs.statSync(target, { throwIfNoEntry: false })?.size === data.length) return;
		throw err;
	}
}

async function writeAtomic(target: string, data: Buffer): Promise<void> {
	const tmp = stagingPath(target);
	try {
		await Bun.write(tmp, data);
		await fsp.rename(tmp, target);
	} catch (err) {
		try {
			await fsp.unlink(tmp);
		} catch {}
		try {
			if ((await fsp.stat(target)).size === data.length) return;
		} catch {}
		throw err;
	}
}

export class BlobStore {
	constructor(readonly dir: string) {}

	async put(data: Buffer, options?: BlobPutOptions): Promise<BlobPutResult> {
		const res = makePutResult(this.dir, data, options);
		let stored: fs.Stats | undefined;
		try {
			stored = await fsp.stat(res.path);
		} catch (err) {
			if (!isEnoent(err)) throw err;
		}
		if (!stored || stored.size !== data.length || !(await touchIfOld(res.path, stored.mtimeMs))) {
			await writeAtomic(res.path, data);
		}
		if (res.displayPath !== res.path) {
			let complete = false;
			try {
				complete = (await fsp.stat(res.displayPath)).size === data.length;
			} catch {}
			if (!complete) {
				try {
					await fsp.link(res.path, res.displayPath);
				} catch (err) {
					if (!isEexist(err)) {
						logger.debug("Blob display hardlink failed; falling back to copy", {
							blobPath: res.path,
							displayPath: res.displayPath,
							error: String(err),
						});
					}
					await writeAtomic(res.displayPath, data);
				}
			}
		}
		return res;
	}

	/** Synchronous variant for persistence hot paths where bytes must land before return. */
	putSync(data: Buffer, options?: BlobPutOptions): BlobPutResult {
		const res = makePutResult(this.dir, data, options);
		const stored = fs.statSync(res.path, { throwIfNoEntry: false });
		if (!stored || stored.size !== data.length || !touchIfOldSync(res.path, stored.mtimeMs)) {
			try {
				writeAtomicSync(res.path, data);
			} catch (err) {
				if (!isEnoent(err)) throw err;
				fs.mkdirSync(this.dir, { recursive: true });
				writeAtomicSync(res.path, data);
			}
		}
		if (
			res.displayPath !== res.path &&
			fs.statSync(res.displayPath, { throwIfNoEntry: false })?.size !== data.length
		) {
			try {
				fs.linkSync(res.path, res.displayPath);
			} catch (err) {
				if (!isEexist(err)) {
					logger.debug("Blob display hardlink failed; falling back to copy", {
						blobPath: res.path,
						displayPath: res.displayPath,
						error: String(err),
					});
				}
				writeAtomicSync(res.displayPath, data);
			}
		}
		return res;
	}

	async get(hash: string): Promise<Buffer | null> {
		try {
			return Buffer.from(await Bun.file(path.join(this.dir, hash)).arrayBuffer());
		} catch (err) {
			if (isEnoent(err)) return null;
			throw err;
		}
	}

	getSync(hash: string): Buffer | null {
		try {
			return fs.readFileSync(path.join(this.dir, hash));
		} catch (err) {
			if (isEnoent(err)) return null;
			throw err;
		}
	}

	sizeSync(hash: string): number | null {
		try {
			return fs.statSync(path.join(this.dir, hash)).size;
		} catch (err) {
			if (isEnoent(err)) return null;
			throw err;
		}
	}

	async has(hash: string): Promise<boolean> {
		try {
			await fsp.access(path.join(this.dir, hash));
			return true;
		} catch {
			return false;
		}
	}
}

/**
 * Validate a canonical 64-char lowercase hex SHA-256 blob ref. Single choke
 * point keeping `get`/`getSync` confined to the blob dir (no `../` escape).
 */
export function parseBlobRef(data: string): string | null {
	if (!isBlobRef(data)) return null;
	const hash = parseCanonicalBlobRef(data);
	if (!hash) {
		logger.warn("Rejected malformed blob reference", { suffix: data.slice(BLOB_PREFIX.length) });
		return null;
	}
	return hash;
}

export function isImageDataUrl(data: string): boolean {
	return data.startsWith("data:image/") && data.includes(";base64,");
}

export function externalizeImageDataUrlSync(blobStore: BlobStore, dataUrl: string): string {
	return isBlobRef(dataUrl) ? dataUrl : blobStore.putSync(Buffer.from(dataUrl, "utf8")).ref;
}

export function externalizeImageDataSync(blobStore: BlobStore, base64Data: string, mimeType?: string): string {
	return isBlobRef(base64Data)
		? base64Data
		: blobStore.putSync(Buffer.from(base64Data, "base64"), { extension: blobExtensionForImageMimeType(mimeType) })
				.ref;
}

async function resolveBlob(
	blobStore: BlobStore,
	data: string,
	encoding: "utf8" | "base64",
	label: string,
): Promise<string> {
	const hash = parseBlobRef(data);
	if (!hash) return data;
	const buf = await blobStore.get(hash);
	if (!buf) {
		logger.warn(label, { hash });
		return data;
	}
	return buf.toString(encoding);
}

function resolveBlobSync(blobStore: BlobStore, data: string, encoding: "utf8" | "base64", label: string): string {
	const hash = parseBlobRef(data);
	if (!hash) return data;
	const buf = blobStore.getSync(hash);
	if (!buf) {
		logger.warn(label, { hash });
		return data;
	}
	return buf.toString(encoding);
}

export function resolveImageDataUrl(blobStore: BlobStore, data: string): Promise<string> {
	return resolveBlob(blobStore, data, "utf8", "Blob not found for persisted image data URL");
}

export function resolveImageDataUrlSync(blobStore: BlobStore, data: string): string {
	return resolveBlobSync(blobStore, data, "utf8", "Blob not found for persisted image data URL");
}

export function resolveImageData(blobStore: BlobStore, data: string): Promise<string> {
	return resolveBlob(blobStore, data, "base64", "Blob not found for image reference");
}

export function resolveImageDataSync(blobStore: BlobStore, data: string): string {
	return resolveBlobSync(blobStore, data, "base64", "Blob not found for image reference");
}

/** Price a persisted frame payload without reading it; drops missing blobs. */
export function lazyImageDataSync(
	blobStore: BlobStore,
	data: string,
): { bytes: number; read: () => string } | undefined {
	const hash = parseBlobRef(data);
	if (!hash) return isBlobRef(data) ? undefined : { bytes: data.length, read: () => data };
	const size = blobStore.sizeSync(hash);
	if (size === null) {
		logger.warn("Blob not found for image reference", { hash });
		return undefined;
	}
	return { bytes: Math.ceil(size / 3) * 4, read: () => resolveImageDataSync(blobStore, data) };
}
