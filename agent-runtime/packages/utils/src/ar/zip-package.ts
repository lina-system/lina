import { UTF8_DECODER } from "./bytes";
import { type ArchiveLimits, assertInMemorySize, DEFAULT_ARCHIVE_LIMITS } from "./limits";
import { openArchive } from "./open";
import type { ArchiveReader } from "./reader";

/**
 * Lazy ZIP-based document package (OOXML, EPUB): counts each distinct inflated member once toward the total-bytes cap
 * so crafted packages cannot amplify past the in-memory limit one member at a time.
 */
export class ZipPackage {
	#archive: ArchiveReader;
	#members = new Set<string>();
	#limits: ArchiveLimits;
	#counted = new Set<string>();
	#inflated = 0;

	constructor(archive: ArchiveReader, maxTotalBytes = DEFAULT_ARCHIVE_LIMITS.maxInMemorySize) {
		this.#archive = archive;
		this.#limits = { ...DEFAULT_ARCHIVE_LIMITS, maxInMemorySize: maxTotalBytes };
		for (const entry of archive.indexEntries()) if (!entry.isDirectory) this.#members.add(entry.path);
	}

	static async open(bytes: Uint8Array, maxTotalBytes?: number): Promise<ZipPackage> {
		return new ZipPackage(await openArchive({ bytes, format: "zip" }), maxTotalBytes);
	}

	get members(): ReadonlySet<string> {
		return this.#members;
	}

	async readBytes(memberPath: string): Promise<Uint8Array | undefined> {
		if (!this.#members.has(memberPath)) return undefined;
		const { bytes } = await this.#archive.readFile(memberPath);
		if (!this.#counted.has(memberPath)) {
			this.#counted.add(memberPath);
			this.#inflated += bytes.length;
			assertInMemorySize(this.#inflated, this.#limits);
		}
		return bytes;
	}

	async readText(memberPath: string): Promise<string | undefined> {
		const bytes = await this.readBytes(memberPath);
		return bytes ? UTF8_DECODER.decode(bytes) : undefined;
	}
}
