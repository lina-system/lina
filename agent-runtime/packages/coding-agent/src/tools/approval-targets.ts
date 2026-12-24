/** `always-ask-cached` grant keys shared by every path-based tool: one approved target, one key. */
import { isReadableUrlPath } from "./details/read";
import * as fs from "node:fs";
import * as path from "node:path";
import { parseArchivePathCandidates } from "@lina-agent-runtime/utils/ar";
import { InternalUrlRouter } from "../internal-urls/router";
import { bareHost, isPrivateHostName } from "../web/private-address";
import { approvalCacheKeyForPath, approvalCacheKeysForPath } from "./approval-cache";
import { resolveToCwd } from "./path-utils";
import { parseSqlitePathCandidates, parseSqliteSelectorBoundaryCandidates } from "./sqlite-reader";

/** Key prefix for a recursive search of a tree: opaque, so no folder or file grant matches it. */
const APPROVAL_TREE_SEARCH_PREFIX = "tree\0";

/** Entries a listing scans before it stops: the counts become lower bounds, and huge folders cannot stall a prompt. */
const APPROVAL_FOLDER_SCAN_LIMIT = 200;

/** Cache key for a recursive search: it reads below subfolders, so only a grant for that same tree covers it. */
export function approvalTreeSearchKey(directoryKey: string): string {
	return `${APPROVAL_TREE_SEARCH_PREFIX}${directoryKey}`;
}

/** The folder key a tree key was minted from, or `undefined` when the key is not a tree key. */
export function approvalTreeSearchFolderKey(key: string): string | undefined {
	return key.startsWith(APPROVAL_TREE_SEARCH_PREFIX) ? key.slice(APPROVAL_TREE_SEARCH_PREFIX.length) : undefined;
}

/** Whether a readable URL's host is public, so Ask and remember can leave it ungated. */
export function isApprovalPublicUrl(url: string): boolean {
	let host: string;
	try {
		// A readable URL may be written without a scheme (`www.example.com/docs`).
		host = URL.canParse(url) ? new URL(url).hostname : new URL(`https://${url}`).hostname;
	} catch {
		return false;
	}
	return !isPrivateHostName(bareHost(host));
}

/** Whether a grant target names a file (a missing path counts) rather than a directory, tree key, or URL. */
export function approvalTargetNamesFile(target: string): boolean {
	if (target.startsWith(APPROVAL_TREE_SEARCH_PREFIX)) return false;
	const router = InternalUrlRouter.instance();
	if (router.canHandle(router.normalize(target)) || isReadableUrlPath(target)) return false;
	try {
		return !fs.statSync(target).isDirectory();
	} catch {
		return true;
	}
}

/** One tool argument's approval-cache key (raw text when unresolvable), or `undefined` when blank. */
export function approvalTargetKey(cwd: string, target: string): string | undefined {
	// Trimming only tests for blank input: surrounding spaces are real filename bytes.
	const trimmed = target.trim();
	if (trimmed.length === 0) return undefined;
	const router = InternalUrlRouter.instance();
	const normalized = router.normalize(trimmed);
	if (router.canHandle(normalized)) return normalized;
	if (isReadableUrlPath(trimmed)) return trimmed;
	try {
		return approvalCacheKeyForPath(resolveToCwd(target, cwd));
	} catch {
		return target;
	}
}

/** {@link approvalTargetKey} for every file `target` can open ({@link approvalCacheKeysForPath}). */
export function approvalTargetKeys(cwd: string, target: string): string[] {
	const key = approvalTargetKey(cwd, target);
	if (key === undefined) return [];
	if (!path.isAbsolute(key)) return [key];
	return approvalCacheKeysForPath(resolveToCwd(target, cwd));
}

/** Whether `file` is a file or could be made one; a text that is too long for a name is neither. */
function mayBecomeFile(file: string): boolean {
	try {
		return fs.statSync(file, { throwIfNoEntry: false })?.isFile() ?? true;
	} catch {
		return false;
	}
}

/**
 * Keys of the archives and databases `target` may name a part of (`a.zip:dir/f.txt`, `x.db:table:key`). The part is no
 * file of its own, so the key of the whole text says nothing about the file that is opened. With `sniffed`, also those
 * of files whose name does not show what they are, which reads tell by their first bytes; an earlier call of the same
 * message may still make such a file.
 */
export function approvalContainerKeys(cwd: string, target: string, sniffed = false): string[] {
	if (isReadableUrlPath(target)) return [];
	const files = new Set([
		...parseArchivePathCandidates(target).map(candidate => candidate.archivePath),
		...parseSqlitePathCandidates(target).map(candidate => candidate.sqlitePath),
	]);
	const keys = new Set([...files].filter(file => file !== target).flatMap(file => approvalTargetKeys(cwd, file)));
	const router = InternalUrlRouter.instance();
	if (sniffed && !router.canHandle(router.normalize(target))) {
		for (const { sqlitePath } of parseSqliteSelectorBoundaryCandidates(target)) {
			for (const key of approvalTargetKeys(cwd, sqlitePath)) {
				if (mayBecomeFile(key)) keys.add(key);
			}
		}
	}
	return [...keys];
}

/** What a folder grant on a directory reaches: its own entries, `limit` of them named. */
export interface ApprovalFolderListing {
	/** Sorted names, folders with a trailing slash; `rest` more are counted but not named. */
	readonly entries: readonly string[];
	readonly rest: number;
	readonly folders: number;
	readonly files: number;
	readonly total: number;
	/** The scan stopped at its bound, so the counts are lower bounds. */
	readonly truncated: boolean;
}

/** The entries one level inside `directory` for the approval prompt, or `undefined` when it is unreadable. */
export async function approvalFolderListing(
	directory: string,
	limit: number,
): Promise<ApprovalFolderListing | undefined> {
	let handle: fs.Dir;
	try {
		handle = await fs.promises.opendir(directory);
	} catch {
		return undefined;
	}
	const scanned: string[] = [];
	let folders = 0;
	let truncated = false;
	try {
		for await (const entry of handle) {
			if (scanned.length >= APPROVAL_FOLDER_SCAN_LIMIT) {
				truncated = true;
				break;
			}
			if (entry.isDirectory()) folders++;
			scanned.push(entry.isDirectory() ? `${entry.name}/` : entry.name);
		}
	} catch {
		// Show whatever a folder that fails midway managed to list.
	} finally {
		await handle.close().catch(() => {});
	}
	scanned.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
	const total = scanned.length;
	const entries = scanned.slice(0, limit);
	return { entries, rest: total - entries.length, folders, files: total - folders, total, truncated };
}
