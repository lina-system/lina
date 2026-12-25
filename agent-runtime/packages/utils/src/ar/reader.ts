import { ensureParentDirectories, resolveArchiveLinkPath, upsertArchiveEntry } from "./entries";
import { ArchiveError } from "./error";
import { type ArchiveLimits, assertArchiveMemberSize, DEFAULT_ARCHIVE_LIMITS } from "./limits";
import { formatArchivePathForError, normalizeArchiveLookupPath } from "./paths";
import type {
	ArchiveDirectoryEntry,
	ArchiveFormat,
	ArchiveIndexEntry,
	ArchiveNode,
	ExtractedArchiveFile,
} from "./types";

/** Indexed read-only archive view: payloads stay lazy and symlink aliases resolve on demand. */
export class ArchiveReader {
	#entries = new Map<string, ArchiveIndexEntry>();

	constructor(
		readonly format: ArchiveFormat,
		entries: ArchiveIndexEntry[],
		readonly limits: ArchiveLimits = DEFAULT_ARCHIVE_LIMITS,
	) {
		for (const entry of entries) upsertArchiveEntry(this.#entries, entry);
		ensureParentDirectories(this.#entries, limits);
	}

	indexEntries(): IterableIterator<ArchiveIndexEntry> {
		return this.#entries.values();
	}

	getNode(subPath?: string): ArchiveNode | undefined {
		const normalized = normalizeArchiveLookupPath(subPath);
		if (normalized === undefined) return undefined;
		if (normalized === "") return { path: "", isDirectory: true, size: 0 };
		const resolved = resolveArchiveLinkPath(this.#entries, normalized, this.limits.maxLinkDepth);
		if (resolved === "") return { path: normalized, isDirectory: true, size: 0 };
		const entry = this.#entries.get(resolved);
		if (!entry) return undefined;
		const { isDirectory, size, mtimeMs, mode } = entry;
		return { path: normalized, isDirectory, size, mtimeMs, mode };
	}

	listDirectory(subPath?: string): ArchiveDirectoryEntry[] {
		const normalized = normalizeArchiveLookupPath(subPath);
		if (normalized === undefined) throw new ArchiveError("Archive path cannot contain '..'");
		const resolved = normalized ? resolveArchiveLinkPath(this.#entries, normalized, this.limits.maxLinkDepth) : "";
		if (normalized && resolved !== "") {
			const entry = this.#entries.get(resolved);
			if (!entry) throw new ArchiveError(`Archive path '${normalized}' not found`);
			if (!entry.isDirectory) throw new ArchiveError(`Archive path '${normalized}' is not a directory`);
		}
		const sourcePrefix = resolved ? `${resolved}/` : "";
		const children = new Map<string, ArchiveDirectoryEntry>();
		for (const entry of this.#entries.values()) {
			if (resolved && (!entry.path.startsWith(sourcePrefix) || entry.path === resolved)) continue;
			const relativePath = resolved ? entry.path.slice(sourcePrefix.length) : entry.path;
			const nextSegment = relativePath.split("/")[0];
			if (!nextSegment) continue;
			const childPath = normalized ? `${normalized}/${nextSegment}` : nextSegment;
			if (children.has(childPath)) continue;
			const sourceChildPath = resolved ? `${resolved}/${nextSegment}` : nextSegment;
			const resolvedChild = resolveArchiveLinkPath(this.#entries, sourceChildPath, this.limits.maxLinkDepth);
			const childEntry = resolvedChild ? this.#entries.get(resolvedChild) : undefined;
			const isDirectory = resolvedChild === "" || childEntry?.isDirectory === true || relativePath.includes("/");
			children.set(childPath, {
				name: nextSegment,
				path: childPath,
				isDirectory,
				size: isDirectory ? 0 : (childEntry?.size ?? entry.size),
				mtimeMs: childEntry?.mtimeMs ?? entry.mtimeMs,
				mode: childEntry?.mode ?? entry.mode,
			});
		}
		return [...children.values()].sort((left, right) =>
			left.name.toLowerCase().localeCompare(right.name.toLowerCase()),
		);
	}

	async readFile(subPath: string): Promise<ExtractedArchiveFile> {
		const normalized = normalizeArchiveLookupPath(subPath);
		if (!normalized) throw new ArchiveError("Archive file path is required");
		const resolved = resolveArchiveLinkPath(this.#entries, normalized, this.limits.maxLinkDepth);
		if (resolved === "") throw new ArchiveError(`Archive path '${normalized}' is a directory`);
		const entry = this.#entries.get(resolved);
		if (!entry) throw new ArchiveError(`Archive file '${normalized}' not found`);
		if (entry.isDirectory) throw new ArchiveError(`Archive path '${normalized}' is a directory`);
		if (!entry.storage) throw new ArchiveError(`Archive file '${normalized}' has no readable storage`);
		assertArchiveMemberSize(entry.size, normalized, this.limits);
		if (entry.storage.type === "link") {
			throw new ArchiveError(
				`Archive symlink '${formatArchivePathForError(normalized)}' cannot be materialized from target '${formatArchivePathForError(entry.storage.targetPath)}'`,
			);
		}
		const bytes = await entry.storage.source.read(entry.size, normalized);
		const { size, mtimeMs, mode } = entry;
		return { path: normalized, isDirectory: false, size, mtimeMs, mode, bytes };
	}
}
