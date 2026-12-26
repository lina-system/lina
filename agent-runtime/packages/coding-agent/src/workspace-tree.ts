import type { Dirent } from "node:fs";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { FileType, type GlobMatch, listWorkspace } from "@lina-agent-runtime/natives";
import { formatAge, formatBytes } from "@lina-agent-runtime/utils";
import { sanitizeDisplayWarning, TRUNCATE_LENGTHS } from "./utils/render-utils";
import { truncateToWidth } from "./utils/text-width";

const WORKSPACE_DEFAULTS = { maxDepth: 3, perDirLimit: 12, lineCap: 120 } as const;

/** Hard cap on AGENTS.md files surfaced by `buildWorkspaceTree`, mirroring the native cap. */
export const AGENTS_MD_LIMIT = 200;

export interface DirectoryTree {
	rootPath: string;
	rendered: string;
	truncated: boolean;
	totalLines: number;
}

export interface WorkspaceTree extends DirectoryTree {
	agentsMdFiles: string[];
}

export interface BuildDirectoryTreeOptions {
	maxDepth?: number;
	perDirLimit?: number | null;
	rootLimit?: number | null;
	lineCap?: number | null;
}

export interface BuildWorkspaceTreeOptions {
	timeoutMs?: number;
}

/**
 * Build a generic directory tree (hidden files shown, .gitignore ignored, no
 * excluded-dir pruning) for the read tool. Rejects when the root cannot be
 * listed; unreadable subdirectories stay marked `[unreadable: …]`.
 */
export async function buildDirectoryTree(cwd: string, options: BuildDirectoryTreeOptions = {}): Promise<DirectoryTree> {
	const rootPath = path.resolve(cwd);
	const maxDepth = options.maxDepth ?? 1;
	const perDirLimit = options.perDirLimit === undefined ? null : options.perDirLimit;
	const rootLimit = options.rootLimit === undefined ? perDirLimit : options.rootLimit;
	const result = await listWorkspace({
		path: rootPath,
		maxDepth,
		hidden: true,
		gitignore: false,
		pruneExcludedDirs: false,
		reportDirectoryErrors: true,
	});
	const unreadable = new Set(result.unreadableDirectories.map(dir => dir.path));
	return assembleTree(rootPath, result.entries, {
		special: await listSpecialEntries(rootPath, result.entries, maxDepth, unreadable),
		perDirLimit,
		rootLimit,
		lineCap: options.lineCap === undefined ? null : options.lineCap,
		nativeTruncated: result.truncated,
		// Strip control characters and bound error text so one entry stays on one line.
		unreadable: new Map(
			result.unreadableDirectories.map(dir => [
				dir.path,
				truncateToWidth(sanitizeDisplayWarning(dir.message), TRUNCATE_LENGTHS.CONTENT),
			]),
		),
		ageMode: "relative",
		compactMetadata: true,
	});
}

/** Build the system-prompt workspace tree and collect AGENTS.md paths in one native scan. */
export async function buildWorkspaceTree(cwd: string, options: BuildWorkspaceTreeOptions = {}): Promise<WorkspaceTree> {
	const rootPath = path.resolve(cwd);
	try {
		const result = await listWorkspace({
			path: rootPath,
			maxDepth: WORKSPACE_DEFAULTS.maxDepth,
			hidden: false,
			gitignore: true,
			collectAgentsMd: true,
			timeoutMs: options.timeoutMs,
		});
		const tree = assembleTree(rootPath, result.entries, {
			perDirLimit: WORKSPACE_DEFAULTS.perDirLimit,
			rootLimit: WORKSPACE_DEFAULTS.perDirLimit,
			lineCap: WORKSPACE_DEFAULTS.lineCap,
			nativeTruncated: result.truncated,
			// Absolute mtimes keep the cached system-prompt prefix byte-stable across builds.
			ageMode: "absolute",
			compactMetadata: false,
		});
		return { ...tree, agentsMdFiles: result.agentsMdFiles };
	} catch {
		return { rootPath, rendered: "", truncated: false, totalLines: 0, agentsMdFiles: [] };
	}
}

interface Node {
	name: string;
	isDir: boolean;
	mtimeMs: number;
	size: number;
	depth: number;
	children: Node[];
	droppedCount: number;
	unreadable?: string;
	special?: SpecialKind;
}

interface RenderedLine {
	label: string;
	depth: number;
	isRoot: boolean;
	size?: string;
	age?: string;
}

interface AssembleOptions {
	perDirLimit: number | null;
	rootLimit: number | null;
	lineCap: number | null;
	nativeTruncated: boolean;
	special?: readonly SpecialEntry[];
	unreadable?: ReadonlyMap<string, string>;
	ageMode: "relative" | "absolute";
	compactMetadata: boolean;
}

function formatLines(lines: readonly RenderedLine[], compactMetadata: boolean): string {
	if (compactMetadata) {
		return lines
			.map(line => (line.age ? `${line.label}${line.size ? ` ${line.size}` : ""} ${line.age}` : line.label))
			.join("\n");
	}
	const maxLabelLength = lines.reduce((max, line) => Math.max(max, line.label.length), 0);
	return lines
		.map(line =>
			line.age
				? `${line.label.padEnd(maxLabelLength + 2)}${(line.size ?? "").padEnd(8)}  ${line.age.padEnd(4)}`.trimEnd()
				: line.label,
		)
		.join("\n");
}

function assembleTree(rootPath: string, entries: readonly GlobMatch[], opts: AssembleOptions): DirectoryTree {
	const byParent = new Map<string, Node[]>();
	const addNode = (entryPath: string, isDir: boolean, mtimeMs: number, size: number, special?: SpecialKind): void => {
		const slash = entryPath.lastIndexOf("/");
		const parentPath = slash === -1 ? "" : entryPath.slice(0, slash);
		const node: Node = {
			name: slash === -1 ? entryPath : entryPath.slice(slash + 1),
			isDir,
			mtimeMs,
			size,
			depth: parentPath ? parentPath.split("/").length + 1 : 1,
			children: [],
			droppedCount: 0,
			unreadable: opts.unreadable?.get(entryPath),
			special,
		};
		let bucket = byParent.get(parentPath);
		if (!bucket) byParent.set(parentPath, (bucket = []));
		bucket.push(node);
	};
	for (const entry of entries) {
		addNode(entry.path, entry.fileType === FileType.Dir, entry.mtime ?? 0, entry.size ?? 0);
	}
	for (const entry of opts.special ?? []) addNode(entry.path, false, entry.mtimeMs, 0, entry.kind);

	const root: Node = { name: ".", isDir: true, mtimeMs: 0, size: 0, depth: 0, children: [], droppedCount: 0 };
	let truncated = opts.nativeTruncated;
	const stack: Array<{ node: Node; relPath: string }> = [{ node: root, relPath: "" }];
	while (stack.length > 0) {
		const { node, relPath } = stack.pop()!;
		const all = (byParent.get(relPath) ?? [])
			.slice()
			.sort((a, b) => b.mtimeMs - a.mtimeMs || a.name.localeCompare(b.name));
		const limit = node.depth === 0 ? opts.rootLimit : opts.perDirLimit;
		if (limit !== null && all.length > limit) {
			node.children = limit <= 1 ? all.slice(0, Math.max(0, limit)) : [...all.slice(0, limit - 1), all.at(-1)!];
			node.droppedCount = all.length - limit;
			truncated = true;
		} else {
			node.children = all;
		}
		for (const child of node.children) {
			if (child.isDir) stack.push({ node: child, relPath: relPath ? `${relPath}/${child.name}` : child.name });
		}
	}

	const rawLines: RenderedLine[] = [];
	renderNode(root, makeAgeFormatter(opts.ageMode), rawLines);
	const { lines, elidedCount } = applyLineCap(rawLines, opts.lineCap);
	return {
		rootPath,
		rendered: formatLines(lines, opts.compactMetadata),
		truncated: truncated || elidedCount > 0,
		totalLines: lines.length,
	};
}

function makeAgeFormatter(mode: "relative" | "absolute"): (mtimeMs: number) => string {
	if (mode === "absolute")
		return mtimeMs => (mtimeMs ? new Date(mtimeMs).toISOString().slice(0, 16).replace("T", " ") : "");
	const nowMs = Date.now();
	// Entries modified this second still render "just now" so size/kind columns stay present.
	return mtimeMs => formatAge(Math.max(1, Math.floor((nowMs - mtimeMs) / 1000)));
}

function renderNode(node: Node, formatNodeAge: (mtimeMs: number) => string, out: RenderedLine[]): void {
	if (node.depth === 0) {
		out.push({ label: node.name, depth: 0, isRoot: true });
	} else {
		const unreadable = node.unreadable ? ` [unreadable: ${node.unreadable}]` : "";
		out.push({
			label: `${"  ".repeat(node.depth)}- ${node.name}${node.isDir ? "/" : ""}${unreadable}`,
			depth: node.depth,
			isRoot: false,
			size: node.isDir ? undefined : (node.special ?? formatBytes(node.size)),
			age: formatNodeAge(node.mtimeMs),
		});
	}
	if (node.droppedCount === 0) {
		for (const child of node.children) renderNode(child, formatNodeAge, out);
		return;
	}
	// Layout: recent children, "… N more" marker, then the oldest child.
	for (const child of node.children.slice(0, -1)) renderNode(child, formatNodeAge, out);
	const childDepth = node.depth + 1;
	out.push({ label: `${"  ".repeat(childDepth)}- … ${node.droppedCount} more`, depth: childDepth, isRoot: false });
	const oldest = node.children.at(-1);
	if (oldest) renderNode(oldest, formatNodeAge, out);
}

function applyLineCap(
	lines: readonly RenderedLine[],
	lineCap: number | null,
): { lines: RenderedLine[]; elidedCount: number } {
	if (lineCap === null || lines.length <= lineCap) return { lines: [...lines], elidedCount: 0 };
	const target = Math.max(1, lineCap - 1);
	const removable = lines
		.map((line, index) => ({ line, index }))
		.filter(({ line }) => !line.isRoot && line.depth > 1)
		.sort((a, b) => b.line.depth - a.line.depth || b.index - a.index)
		.slice(0, lines.length - target);
	if (removable.length === 0) return { lines: [...lines], elidedCount: 0 };
	const removed = new Set(removable.map(item => item.index));
	const kept = lines.filter((_, index) => !removed.has(index));
	kept.push({ label: `[…${removable.length}ln elided…]`, depth: 0, isRoot: false });
	return { lines: kept, elidedCount: removable.length };
}

type SpecialKind = "socket" | "fifo" | "char-device" | "block-device";
interface SpecialEntry {
	path: string;
	kind: SpecialKind;
	mtimeMs: number;
}

const specialKindOf = (dirent: Dirent): SpecialKind | undefined =>
	dirent.isSocket()
		? "socket"
		: dirent.isFIFO()
			? "fifo"
			: dirent.isCharacterDevice()
				? "char-device"
				: dirent.isBlockDevice()
					? "block-device"
					: undefined;

/** Find sockets, FIFOs, and devices skipped by the native listing layer (non-Windows). */
async function listSpecialEntries(
	rootPath: string,
	entries: readonly GlobMatch[],
	maxDepth: number,
	unreadable: ReadonlySet<string>,
): Promise<SpecialEntry[]> {
	if (process.platform === "win32" || maxDepth < 1) return [];
	const dirs = [""];
	for (const entry of entries) {
		if (entry.fileType === FileType.Dir && !unreadable.has(entry.path) && entry.path.split("/").length < maxDepth) {
			dirs.push(entry.path);
		}
	}
	const perDir = await Promise.all(
		dirs.map(async relDir => {
			const absDir = relDir ? path.join(rootPath, relDir) : rootPath;
			const dirents = await fs.readdir(absDir, { withFileTypes: true }).catch(() => [] as Dirent[]);
			const found: SpecialEntry[] = [];
			for (const dirent of dirents) {
				const kind = specialKindOf(dirent);
				if (!kind) continue;
				const stat = await fs.lstat(path.join(absDir, dirent.name)).catch(() => undefined);
				found.push({ path: relDir ? `${relDir}/${dirent.name}` : dirent.name, kind, mtimeMs: stat?.mtimeMs ?? 0 });
			}
			return found;
		}),
	);
	return perDir.flat();
}
