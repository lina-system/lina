/** `always-ask-cached` keys for search tools, so a search cannot leak what a `read` of the same path prompts for. */
import { isReadableUrlPath } from "./details/read";
import * as fs from "node:fs";
import { InternalUrlRouter } from "../internal-urls/router";
import { approvalCacheKeysForPath, approvalDirectoryKey } from "./approval-cache";
import { approvalTargetKeys, approvalTreeSearchKey, isApprovalPublicUrl } from "./approval-targets";
import { delimitedPathParts, normalizePathLikeInput, resolveToCwd } from "./path-utils";

/** List delimiters the execution-side path parser splits a root on. */
export const APPROVAL_ROOT_DELIMITERS = /[;,\s]+/;

const SPLIT_MODES = ["semicolon", "comma", "whitespace", "mixed"] as const;

/** Splits and quotes in each other that are looked into. A search of what lies deeper is refused where it opens it. */
const MAX_SPLIT_LAYERS = 8;

/**
 * Roots to key for one raw entry, without their quotes: itself, then the parts execution may fan it out to. Which
 * split it takes (`a;b`, `a,b`, `a b`) depends on what exists when it runs, so every split's parts are named.
 */
export function approvalRootCandidates(rawRoot: string): string[] {
	const found = new Set<string>();
	const add = (entry: string, layer: number): void => {
		const root = normalizePathLikeInput(entry);
		if (root.length === 0 || found.has(root)) return;
		found.add(root);
		if (layer === MAX_SPLIT_LAYERS) return;
		for (const mode of SPLIT_MODES) for (const part of delimitedPathParts(root, mode) ?? []) add(part, layer + 1);
		for (const part of root.split(APPROVAL_ROOT_DELIMITERS)) add(part, layer + 1);
	};
	add(rawRoot, 0);
	return [...found];
}

/**
 * Keys for one search call (no roots means the cwd), or `undefined` when none resolves: a file's
 * key, a folder's key, or for `isRecursive` roots its tree key. `splitBase` maps a glob root to the walked folder.
 */
export function searchApprovalCacheTargets(
	roots: readonly string[],
	cwd: string,
	splitBase: (root: string) => string,
	isRecursive: (root: string) => boolean = () => true,
	skipCandidate?: (candidate: string, wholeList: boolean) => boolean,
): readonly string[] | undefined {
	const keys = new Set<string>();
	for (const rawRoot of roots.length > 0 ? roots : ["."]) {
		const root = normalizePathLikeInput(rawRoot);
		if (root.length === 0) continue;
		const candidates = approvalRootCandidates(root);
		for (const [index, candidate] of candidates.entries()) {
			// A caller's own list syntax (grep's `!glob` exclusions) names parts that search nothing.
			if (skipCandidate?.(candidate, candidates.length > 1 && index === 0)) continue;
			// A glob right below the root has an empty base, which the search takes for the working folder.
			const base = normalizePathLikeInput(splitBase(candidate)) || "/";
			for (const key of searchRootApprovalKeys(base, cwd, isRecursive(candidate))) keys.add(key);
			// The search prefers a file that is really named like a glob or a line range (`app/[id]`, `notes:1-2`).
			if (base !== candidate) for (const key of literalApprovalKeys(candidate, cwd)) keys.add(key);
		}
	}
	return keys.size > 0 ? [...keys] : undefined;
}

/** Keys of the file or folder that has the whole `name`; none for an address. */
function literalApprovalKeys(name: string, cwd: string): string[] {
	const router = InternalUrlRouter.instance();
	if (isReadableUrlPath(name) || router.canHandle(router.normalize(name))) return [];
	return searchRootApprovalKeys(name, cwd, true);
}

function searchRootApprovalKeys(root: string, cwd: string, recursive: boolean): string[] {
	if (root.length === 0) return [];
	// A private host is gated like a file. A public page is ungated like a public read, but a folder may have such a name
	// (`www.notes`), and then it is searched.
	if (isReadableUrlPath(root) && !isApprovalPublicUrl(root)) return approvalTargetKeys(cwd, root);
	const router = InternalUrlRouter.instance();
	if (router.canHandle(router.normalize(root))) return approvalTargetKeys(cwd, root);
	let keys: string[];
	try {
		keys = approvalCacheKeysForPath(resolveToCwd(root, cwd));
	} catch {
		// Unknown URL schemes have no filesystem target worth remembering.
		return [];
	}
	return keys.flatMap(key => {
		let stat: fs.Stats | undefined;
		try {
			stat = fs.statSync(key, { throwIfNoEntry: false });
		} catch {
			// Something stands there that cannot be looked at (a link to itself, a file for a folder): still a target.
			return [key];
		}
		// A missing path has nothing to search.
		if (!stat?.isDirectory()) return stat ? [key] : [];
		const directoryKey = approvalDirectoryKey(key);
		return [recursive ? approvalTreeSearchKey(directoryKey) : directoryKey];
	});
}
