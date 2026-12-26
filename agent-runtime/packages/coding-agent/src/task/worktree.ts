import type { Dirent } from "node:fs";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { VcsCommitAuthor, VcsGitRepo } from "@lina-agent-runtime/natives";
import * as natives from "@lina-agent-runtime/natives";
import * as vcs from "@lina-agent-runtime/natives/vcs";
import {
	errorMessage,
	formatBytes,
	getWorktreeDir,
	isEnoent,
	isEnotdir,
	logger,
	Snowflake,
} from "@lina-agent-runtime/utils";
import type { SettingValueOf } from "../config/registry";
import { patchSectionPaths, splitPatchSections } from "../utils/git-diff-paths";
import { withRepoLock } from "../utils/repo-lock";
import { needsNativeTeardown, writeIsolationOwner, writeRetainedBackend } from "./isolation-ownership";
import { mapWithConcurrencyLimit } from "./parallel";
import type { cfgIsolationBackend } from "./settings";
import type { NestedRepoPatch } from "./task-details";

const { IsoBackendKind } = natives;
type IsoBackendKind = natives.IsoBackendKind;

const TASK_ISOLATION_DIR_PREFIX = "t";
const TASK_ISOLATION_DIR_DIGEST_CHARS = 9;
const TASK_ISOLATION_MOUNT_DIR = "m";
const GIT_NETWORK_TIMEOUT_MS = 30 * 60 * 1000;
const GIT_NO_INDEX_NULL_PATH = process.platform === "win32" ? "NUL" : "/dev/null";

/** Maximum uncommitted bytes buffered per repo baseline (issue #8939). */
export const ISOLATION_BASELINE_MAX_CONTENT_BYTES = 1024 * 1024 * 1024;

/** Baseline state for a single git repository. */
export interface RepoBaseline {
	repoRoot: string;
	headCommit: string;
	staged: string;
	unstaged: string;
	untracked: string[];
	untrackedPatch: string;
}

/** Baseline state for the project, including any nested git repos. */
export interface WorktreeBaseline {
	root: RepoBaseline;
	/** Nested git repos (path relative to root.repoRoot). */
	nested: Array<{ relativePath: string; baseline: RepoBaseline }>;
}

export interface DeltaPatchResult {
	rootPatch: string;
	nestedPatches: NestedRepoPatch[];
}

/** User-facing backend names exposed by the `isolation.backend` setting. */
export type IsolationBackendSetting = SettingValueOf<typeof cfgIsolationBackend>;
type ConcreteIsolationBackend = Exclude<IsolationBackendSetting, "auto">;

const BACKEND_MAP: ReadonlyArray<readonly [ConcreteIsolationBackend, IsoBackendKind]> = [
	["apfs", IsoBackendKind.Apfs],
	["btrfs", IsoBackendKind.Btrfs],
	["zfs", IsoBackendKind.Zfs],
	["reflink", IsoBackendKind.LinuxReflink],
	["overlayfs", IsoBackendKind.Overlayfs],
	["projfs", IsoBackendKind.Projfs],
	["block-clone", IsoBackendKind.WindowsBlockClone],
	["rcopy", IsoBackendKind.Rcopy],
];
const BACKEND_BY_NAME = new Map<string, IsoBackendKind>(BACKEND_MAP);
const NAME_BY_BACKEND = new Map<IsoBackendKind, ConcreteIsolationBackend>(
	BACKEND_MAP.map(([name, kind]) => [kind, name]),
);

/**
 * Translate an {@link IsolationBackendSetting} to the native backend hint.
 * `"auto"` returns `undefined`, allowing the PAL resolver to pick.
 */
export function parseIsolationBackend(backend: IsolationBackendSetting): IsoBackendKind | undefined {
	return backend === "auto" ? undefined : BACKEND_BY_NAME.get(backend);
}

export function formatIsolationBackend(backend: IsoBackendKind): ConcreteIsolationBackend {
	return NAME_BY_BACKEND.get(backend)!;
}

export function getGitNoIndexNullPath(): string {
	return GIT_NO_INDEX_NULL_PATH;
}

/**
 * Thrown when a repo's uncommitted content exceeds the isolation-snapshot
 * budget. Surfaced verbatim so the caller can report the real cause
 * (oversized working tree) rather than masking it as a missing git repository.
 *
 * `contentBytes` is the measured total when the untracked stat pass tripped
 * the budget, and `undefined` when a staged or unstaged diff crossed it while
 * rendering — the renderer stops at the cap, so the full size is unknown.
 */
export class IsolationBaselineTooLargeError extends Error {
	constructor(
		readonly repoRoot: string,
		readonly contentBytes: number | undefined,
		readonly budgetBytes: number = ISOLATION_BASELINE_MAX_CONTENT_BYTES,
	) {
		const measured =
			contentBytes === undefined
				? `more than ${formatBytes(budgetBytes)} of uncommitted content`
				: `${formatBytes(contentBytes)} of uncommitted content, over the ${formatBytes(budgetBytes)} isolation-snapshot budget`;
		super(
			`Working tree at ${repoRoot} carries ${measured}. Isolated task snapshots buffer this content in memory, so proceeding would exhaust the host. Commit or gitignore the bulk (untracked files that aren't ignored are the usual culprit), or set \`task.isolation.enabled: false\` to run tasks without isolation.`,
		);
		this.name = "IsolationBaselineTooLargeError";
	}
}

async function diffTreeOrEmpty(repo: VcsGitRepo, base: string, head: string): Promise<string> {
	try {
		return await repo.diffTree(base, head, true);
	} catch (error) {
		if (vcs.isVcsError(error)) return "";
		throw error;
	}
}

/** Whether a git config value reads as true; unset and unparsable values count as false. */
function isGitTrue(value: string | null | undefined): boolean {
	if (!value) return false;
	const normalized = value.trim().toLowerCase();
	if (normalized === "true" || normalized === "yes" || normalized === "on") return true;
	const num = Number(normalized);
	return Number.isInteger(num) && num !== 0;
}

async function hasGitEntry(dir: string): Promise<boolean> {
	try {
		await fs.lstat(path.join(dir, ".git"));
		return true;
	} catch (error) {
		if (isEnoent(error)) return false;
		throw error;
	}
}

/** Real path of the git common dir owning `dir`, or `undefined` outside any repo. */
async function realCommonDir(dir: string): Promise<string | undefined> {
	const commonDir = vcs.gitInfo(dir)?.commonDir;
	if (!commonDir) return undefined;
	// git writes realpath'd admin pointers; match them across symlinked
	// prefixes (macOS /var -> /private/var).
	return fs.realpath(commonDir).catch(() => path.resolve(commonDir));
}

/**
 * The root of the git work tree holding `cwd`, which isolated tasks copy and
 * merge back into.
 *
 * Throws when `cwd` is in a pure Jujutsu workspace, outside any git
 * repository, or in a bare repository's directory — a container whose `.git`
 * is bare and whose work trees live elsewhere — which has no work tree to copy.
 */
export async function getRepoRoot(cwd: string): Promise<string> {
	// Reject pure-jj workspaces before outer git lookup so we never mutate an enclosing git tree.
	if (vcs.isPureJj(cwd)) {
		throw new Error(
			"Isolated task execution requires a Git checkout, but this workspace is pure Jujutsu (`.jj/` without a colocated `.git/`). Run `jj git init --colocate` to add a Git checkout, or set `task.isolation.enabled: false` to disable task isolation.",
		);
	}
	const repo = vcs.git(cwd);
	if (!repo) throw new Error("Git repository not found for isolated task execution.");
	const { repoRoot, gitDir, commonDir } = repo.info();
	// A linked work tree's git dir differs from the common dir; git ignores
	// `core.bare` there, so only the main git dir can be bare.
	if (gitDir === commonDir && isGitTrue(await repo.configGet("core.bare"))) {
		// The listing names the bare repository itself too, by its real path, and
		// in git's forward-slash form on Windows; `path.resolve` normalizes both.
		const own = new Set(
			[repoRoot, gitDir, await fs.realpath(repoRoot), await fs.realpath(gitDir)].map(d => path.resolve(d)),
		);
		const worktrees = (await repo.worktrees()).map(e => path.resolve(e.path)).filter(d => !own.has(d));
		const remedy =
			worktrees.length > 0
				? `Start the session in one of its work trees: ${worktrees.join(", ")}`
				: "Add a work tree with `git worktree add` and start the session there";
		throw new Error(
			`Isolated task execution requires a Git work tree, but ${repoRoot} holds the bare repository ${gitDir} (core.bare=true). ${remedy}, or set \`task.isolation.enabled: false\` to disable task isolation.`,
		);
	}
	return repoRoot;
}

/**
 * Find nested git repositories (non-submodule) under `repoRoot`.
 *
 * A directory whose common dir belongs to one of `ownRepos` is a linked
 * worktree of the same repository, not a nested repo, and is skipped with
 * everything under it. A copied isolation carries every in-tree linked
 * worktree (e.g. gitignored `.claude/worktrees/*`) whose `.git` pointer still
 * targets the source checkout's admin dir; baselining each one re-hashes its
 * whole tree against a foreign index and froze the host (#16068).
 */
async function discoverNestedRepos(repoRoot: string, ownRepos: readonly string[]): Promise<string[]> {
	// Get submodule paths so we can exclude them
	const submodulePaths = new Set(await vcs.requireGit(repoRoot).submodulePaths());
	const ownCommonDirs = new Set(
		(await Promise.all(ownRepos.map(realCommonDir))).filter((d): d is string => d !== undefined),
	);
	// Find all .git dirs/files that aren't the root or known submodules
	const result: string[] = [];
	const walk = async (dir: string): Promise<void> => {
		let entries: Dirent[];
		try {
			entries = await fs.readdir(dir, { withFileTypes: true });
		} catch {
			return;
		}
		for (const entry of entries) {
			if (entry.name === "node_modules" || entry.name === ".git" || !entry.isDirectory()) continue;
			const full = path.join(dir, entry.name);
			const rel = path.relative(repoRoot, full);
			if (
				(await fs.access(path.join(full, ".git")).then(
					() => true,
					() => false,
				)) &&
				!submodulePaths.has(rel)
			) {
				const commonDir = await realCommonDir(full);
				// Skip linked worktrees belonging to the root repo so we never re-hash foreign indexes.
				if (!commonDir || !ownCommonDirs.has(commonDir)) result.push(rel);
				continue;
			}
			await walk(full);
		}
	};
	await walk(repoRoot);
	return result;
}

async function captureUntrackedPatch(
	repoRoot: string,
	untracked: readonly string[],
	repo = vcs.requireGit(repoRoot),
): Promise<string> {
	if (untracked.length === 0) return "";
	const { results } = await mapWithConcurrencyLimit([...untracked], 8, async entry => {
		try {
			return await repo.diffNoIndex(GIT_NO_INDEX_NULL_PATH, entry, true);
		} catch (error) {
			if (vcs.isVcsError(error)) return "";
			throw error;
		}
	});
	return results.filter((diff): diff is string => !!diff?.trim()).join("\n");
}

/**
 * Capture a repo's pre-spawn baseline: head, staged and unstaged binary diffs,
 * and the untracked-file patch, keeping the buffered content under
 * `budgetBytes`. The two diffs are rendered natively under the remaining
 * budget, so an oversized change set fails inside the renderer instead of
 * after the whole patch is in memory.
 */
async function captureRepoBaseline(repoRoot: string, budgetBytes: number): Promise<RepoBaseline> {
	const repo = vcs.requireGit(repoRoot);
	const headCommit = (await repo.headSha()) ?? "";
	let staged: string;
	let unstaged: string;
	try {
		staged = await repo.diffText({ binary: true, cached: true, maxBytes: budgetBytes });
		// The renderer's cap and the budget are UTF-8 bytes; a render that
		// succeeded is at most `budgetBytes` of them, so the remainder is never
		// negative.
		unstaged = await repo.diffText({ binary: true, maxBytes: budgetBytes - Buffer.byteLength(staged) });
	} catch (error) {
		if (vcs.isVcsError(error) && error.code === "OutputTooLarge") {
			throw new IsolationBaselineTooLargeError(repoRoot, undefined, budgetBytes);
		}
		throw error;
	}
	const untracked = await repo.lsFiles(true, true);
	const { results: sizes } =
		untracked.length === 0
			? { results: [] as (number | undefined)[] }
			: await mapWithConcurrencyLimit([...untracked], 16, async entry =>
					fs.lstat(path.join(repoRoot, entry)).then(
						s => (s.isFile() ? s.size : 0),
						() => 0,
					),
				);
	const contentBytes =
		sizes.reduce((sum: number, s) => sum + (s ?? 0), 0) + Buffer.byteLength(staged) + Buffer.byteLength(unstaged);
	if (contentBytes > budgetBytes) throw new IsolationBaselineTooLargeError(repoRoot, contentBytes, budgetBytes);
	return {
		repoRoot,
		headCommit,
		staged,
		unstaged,
		untracked,
		untrackedPatch: await captureUntrackedPatch(repoRoot, untracked, repo),
	};
}

async function writeSyntheticTree(
	repoDir: string,
	baseTreeish: string,
	patches: readonly string[],
	threeWay = false,
): Promise<string> {
	const tempIndex = path.join(os.tmpdir(), `omp-task-index-${Snowflake.next()}`);
	const repo = vcs.requireGit(repoDir);
	try {
		await repo.readTree(baseTreeish, tempIndex);
		for (const patch of patches) {
			if (!patch.trim()) continue;
			await repo.applyPatch(patch, { cached: true, indexPath: tempIndex, threeWay });
		}
		return await repo.writeTree(tempIndex);
	} finally {
		await fs.rm(tempIndex, { force: true });
	}
}

/**
 * Capture the baseline of `repoRoot` and every nested repo under it. Each repo
 * baseline may buffer at most `budgetBytes` of uncommitted content (the
 * isolation-snapshot budget, {@link ISOLATION_BASELINE_MAX_CONTENT_BYTES}).
 * Linked worktrees of any repo in `ownRepos` are not nested repos (see
 * {@link discoverNestedRepos}).
 */
export async function captureBaseline(
	repoRoot: string,
	budgetBytes: number = ISOLATION_BASELINE_MAX_CONTENT_BYTES,
	ownRepos: readonly string[] = [repoRoot],
): Promise<WorktreeBaseline> {
	const [root, nestedPaths] = await Promise.all([
		captureRepoBaseline(repoRoot, budgetBytes),
		discoverNestedRepos(repoRoot, ownRepos),
	]);
	const nested = await Promise.all(
		nestedPaths.map(async relativePath => ({
			relativePath,
			baseline: await captureRepoBaseline(path.join(repoRoot, relativePath), budgetBytes),
		})),
	);
	return { root, nested };
}

/**
 * Capture the baseline of a freshly materialised isolation and rebind it to
 * the parent checkout at `repoRoot`.
 *
 * The isolation is a point-in-time copy of the parent's working tree, so its
 * own state is the only exact baseline: a baseline read from the live parent
 * before or after the copy also absorbs whatever other agents or merges wrote
 * in between, and that drift would surface as this task's changes.
 *
 * Copied linked worktrees may point at either the isolation's or the parent's
 * admin dir, so both count as the root repository.
 */
export async function captureIsolationBaseline(
	isolationDir: string,
	repoRoot: string,
	budgetBytes: number = ISOLATION_BASELINE_MAX_CONTENT_BYTES,
): Promise<WorktreeBaseline> {
	const { root, nested } = await captureBaseline(isolationDir, budgetBytes, [isolationDir, repoRoot]);
	return {
		root: { ...root, repoRoot },
		nested: nested.map(({ relativePath, baseline }) => ({
			relativePath,
			baseline: { ...baseline, repoRoot: path.join(repoRoot, relativePath) },
		})),
	};
}

function selectPatchFiles(patch: string, files: ReadonlySet<string>, keep: boolean): string {
	return splitPatchSections(patch)
		.filter(section => patchSectionPaths(section).some(file => files.has(file)) === keep)
		.join("");
}

function patchTouchedFiles(patch: string): string[] {
	const files = new Set<string>();
	for (const section of splitPatchSections(patch)) for (const file of patchSectionPaths(section)) files.add(file);
	return [...files];
}

/**
 * The `diff --git` section of `patch` for each file it touches, keyed by that path.
 * Trailing newlines are dropped: captureUntrackedPatch joins the per-file diffs
 * with a newline, so a section ends in one newline or two depending on whether
 * another file follows it in that patch.
 */
function patchSectionsByPath(patch: string): Map<string, string> {
	const sections = new Map<string, string>();
	for (const section of splitPatchSections(patch)) {
		const body = section.replace(/\n+$/, "");
		for (const file of patchSectionPaths(section)) sections.set(file, body);
	}
	return sections;
}

async function captureRepoDeltaPatch(repoDir: string, rb: RepoBaseline, objectRepoDir = repoDir): Promise<string> {
	const repo = vcs.requireGit(repoDir);
	const objectRepo = objectRepoDir === repoDir ? repo : vcs.requireGit(objectRepoDir);
	const currentHead = (await repo.headSha()) ?? "";
	const currentStaged = await repo.diffText({ binary: true, cached: true });
	const currentUnstaged = await repo.diffText({ binary: true });
	const vanished = new Set<string>();
	if (repoDir !== rb.repoRoot && rb.untracked.length > 0) {
		await mapWithConcurrencyLimit([...rb.untracked], 16, async entry => {
			try {
				await fs.lstat(path.join(rb.repoRoot, entry));
			} catch (error) {
				if (!isEnoent(error) && !isEnotdir(error)) throw error;
				vanished.add(entry);
			}
		});
	}
	const currentUntrackedPatch = await captureUntrackedPatch(repoDir, await repo.lsFiles(true, true), repo);
	const unchanged = new Set<string>();
	if (vanished.size > 0) {
		const baseSections = patchSectionsByPath(rb.untrackedPatch);
		const currSections = patchSectionsByPath(currentUntrackedPatch);
		for (const file of vanished) if (currSections.get(file) === baseSections.get(file)) unchanged.add(file);
	}
	const committedPatch =
		currentHead && currentHead !== rb.headCommit ? await diffTreeOrEmpty(repo, rb.headCommit, currentHead) : "";
	const baselineTree = await writeSyntheticTree(objectRepoDir, rb.headCommit, [
		rb.staged,
		rb.unstaged,
		vanished.size === 0 ? rb.untrackedPatch : selectPatchFiles(rb.untrackedPatch, vanished, false),
	]);
	const currentTree = await writeSyntheticTree(objectRepoDir, rb.headCommit, [
		committedPatch,
		currentStaged,
		currentUnstaged,
		unchanged.size === 0 ? currentUntrackedPatch : selectPatchFiles(currentUntrackedPatch, unchanged, false),
	]);
	return diffTreeOrEmpty(objectRepo, baselineTree, currentTree);
}

export async function captureDeltaPatch(isolationDir: string, baseline: WorktreeBaseline): Promise<DeltaPatchResult> {
	// Synthetic tree construction may read a new gitlink commit before the
	// root patch exists. Keep isolation-local objects in the source ODB first;
	// this does not change its refs, HEAD, or index. Submodules added inside
	// the isolation have no source checkout or `modules/<name>` admin dir (a
	// patch apply never creates one), so their objects go to the source root
	// ODB — the only store that survives isolation cleanup.
	const sourceRoot = baseline.root.repoRoot;
	const submodulePaths = new Set([
		...(await vcs.requireGit(sourceRoot).submodulePaths()),
		...(await vcs.requireGit(isolationDir).submodulePaths()),
	]);
	for (const relativePath of submodulePaths) {
		const isolatedDir = path.join(isolationDir, relativePath);
		if (!(await hasGitEntry(isolatedDir))) continue;
		const sourceDir = path.join(sourceRoot, relativePath);
		await vcs.copyGitObjects(isolatedDir, (await hasGitEntry(sourceDir)) ? sourceDir : sourceRoot);
	}
	const rootPatch = await captureRepoDeltaPatch(isolationDir, baseline.root, sourceRoot);
	const nestedPatches: NestedRepoPatch[] = [];
	for (const { relativePath, baseline: nb } of baseline.nested) {
		if (
			!(await fs.access(path.join(isolationDir, relativePath, ".git")).then(
				() => true,
				() => false,
			))
		)
			continue;
		const patch = await captureRepoDeltaPatch(path.join(isolationDir, relativePath), nb, nb.repoRoot);
		if (patch.trim()) nestedPatches.push({ relativePath, patch });
	}
	return { rootPatch, nestedPatches };
}

/**
 * Apply nested repo patches directly to their working directories after parent merge.
 *
 * Pre-existing dirty state in a nested repo is stashed before the patch is
 * applied and popped back (with `--index` so staged WIP stays staged) after
 * the commit, so unrelated user edits never get folded into the agent's
 * commit. A failing `git stash pop` (e.g. user edits collide with the patched
 * lines) leaves the stash entry intact, emits a `logger.warn`, and is
 * returned to the caller as a human-readable warning string — the agent
 * commit already landed, so this is a partial success the workflow needs to
 * see, not a thrown failure.
 *
 * Returns the collected stash-restore warnings (empty when every nested repo
 * was restored cleanly). Throws when the patch apply itself fails.
 *
 * @param commitMessage Optional async function to generate a commit message from the combined diff.
 *                      If omitted or returns null, falls back to a generic message.
 */
export async function applyNestedPatches(
	repoRoot: string,
	patches: NestedRepoPatch[],
	commitMessage?: (diff: string) => Promise<string | null>,
): Promise<string[]> {
	const warnings: string[] = [];
	// Group patches by target repo to apply all at once and commit
	const byRepo = new Map<string, NestedRepoPatch[]>();
	for (const p of patches) {
		if (!p.patch.trim()) continue;
		(byRepo.get(p.relativePath) ?? byRepo.set(p.relativePath, []).get(p.relativePath)!).push(p);
	}
	for (const [relativePath, repoPatches] of byRepo) {
		const nestedDir = path.join(repoRoot, relativePath);
		if (
			!(await fs.access(path.join(nestedDir, ".git")).then(
				() => true,
				() => false,
			))
		)
			continue;
		const combinedDiff = repoPatches.map(p => p.patch).join("\n");
		const touchedFiles = [...new Set(repoPatches.flatMap(p => patchTouchedFiles(p.patch)))];
		// Concurrent merge-backs would interleave stash/apply/commit on the
		// same nested repo and drop each other's edits; serialize per repo.
		await withRepoLock(nestedDir, async () => {
			const repository = vcs.requireGit(nestedDir);
			// Preserve any pre-existing dirty state (tracked + untracked) so we
			// commit only the agent delta, not the user's in-flight work.
			const stashed = (await repository.isDirty())
				? await repository.stashPush(`omp-isolation-${Snowflake.next()}`)
				: false;
			try {
				for (const { patch } of repoPatches) await repository.applyPatch(patch, {});
				if (await repository.isDirty()) {
					if (touchedFiles.length === 0) {
						throw new Error(`Nested repo patch for ${relativePath} did not include stageable file paths.`);
					}
					const msg = (await commitMessage?.(combinedDiff)) ?? "changes from isolated task(s)";
					await repository.stageFiles(touchedFiles);
					await repository.commitCreate(msg, {});
				}
			} finally {
				if (stashed && !(await repository.stashTryPop(true).catch(() => false))) {
					logger.warn("Pre-existing nested-repo dirty state could not be auto-restored", { nestedDir });
					warnings.push(
						`Pre-existing dirty state in nested repo \`${relativePath}\` could not be auto-restored after the agent commit; stash entry preserved.`,
					);
				}
			}
		});
	}
	return warnings;
}

export interface IsolationHandle {
	/** Merged view materialised by the backend; pass this to the task. */
	mergedDir: string;
	/** Backend the PAL actually used. */
	backend: IsoBackendKind;
	/** True when the resolver downgraded from `preferred` to `backend`. */
	fellBack: boolean;
	/** Optional reason associated with `fellBack`. */
	fallbackReason: string | null;
}

/**
 * Deterministic task-isolation dir of one run (`repoRoot` + agent id) under the
 * worktrees dir: it holds the owner marker and either the native `m` mount or
 * the record of an ovnfs checkout (see `./ovnfs`).
 */
export function taskIsolationBaseDir(repoRoot: string, id: string): string {
	const digest = Bun.hash(`${path.resolve(repoRoot)}\0${id}`)
		.toString(16)
		.padStart(16, "0")
		.slice(-TASK_ISOLATION_DIR_DIGEST_CHARS);
	return getWorktreeDir(`${TASK_ISOLATION_DIR_PREFIX}${digest}`);
}

/**
 * Submodule pointers in copied checkouts may target the source admin directory
 * or one under the root `.git` that detach removes. Materialize missing trees
 * from parents down, then detach admin state from leaves up.
 */
async function detachSubmodules(sourceRoot: string, isolationRoot: string): Promise<void> {
	const initialized: Array<{ sourceDir: string; isolatedDir: string; isFile: boolean }> = [];
	for (const relativePath of await vcs.requireGit(sourceRoot).submodulePaths()) {
		const sourceDir = path.join(sourceRoot, relativePath);
		const isolatedDir = path.join(isolationRoot, relativePath);
		if (!(await hasGitEntry(sourceDir))) continue;
		let isolatedEntry;
		try {
			isolatedEntry = await fs.lstat(path.join(isolatedDir, ".git"));
		} catch (error) {
			if (!isEnoent(error)) throw error;
			// `git worktree add` (rcopy) checks out gitlinks but not their trees.
			await fs.cp(sourceDir, isolatedDir, { recursive: true });
			isolatedEntry = await fs.lstat(path.join(isolatedDir, ".git"));
		}
		initialized.push({ sourceDir, isolatedDir, isFile: isolatedEntry.isFile() });
	}
	for (const { sourceDir, isolatedDir, isFile } of initialized.reverse()) {
		if (!isFile) continue;
		const info = vcs.requireGit(sourceDir).info();
		// A relative pointer into the copied root `.git/modules` becomes
		// dangling after root detach; read from the source until detached.
		await fs.writeFile(path.join(isolatedDir, ".git"), `gitdir: ${info.gitDir}\n`);
		await vcs.detachGitDir(isolatedDir, info.commonDir);
	}
}

export async function ensureIsolation(
	baseCwd: string,
	id: string,
	preferred?: IsoBackendKind,
): Promise<IsolationHandle> {
	const repoRoot = await getRepoRoot(baseCwd);
	const sourceCommonDir = vcs.requireGit(repoRoot).info().commonDir;
	const baseDir = taskIsolationBaseDir(repoRoot, id);
	const mergedDir = path.join(baseDir, TASK_ISOLATION_MOUNT_DIR);
	const resolution = await natives.isoResolve(preferred ?? null);
	const candidates = resolution.candidates.length > 0 ? resolution.candidates : [resolution.kind];
	let fallbackReason = resolution.reason ?? null;
	for (const candidate of candidates) {
		await fs.rm(baseDir, { recursive: true, force: true });
		// Claim ownership before the backend materialises `m`. Backends only
		// create/replace `mergedDir` (and overlay upper/work), never the base
		// dir, so the marker survives `isoStart` — and a concurrent
		// `omp worktree clear` never sees this sandbox without a live owner,
		// even while a large clone is still in progress.
		await fs.mkdir(baseDir, { recursive: true });
		// Claim ownership before `isoStart` so concurrent `worktree clear` never reaps an in-progress clone.
		await writeIsolationOwner(baseDir, id);
		try {
			await natives.isoStart(candidate, repoRoot, mergedDir);
			// Sever the isolation's git metadata from the source checkout. Copy
			// backends duplicate `repoRoot`'s `.git` verbatim — a linked-worktree
			// pointer file (or the rcopy `git worktree add` registration) leaves
			// the isolation sharing the source's HEAD/index/ref namespace, so a
			// task's git operations would mutate the parent checkout and stack
			// parallel task branches. Detaching gives each isolation a private,
			// frozen repo that still borrows the source object DB via alternates.
			await detachSubmodules(repoRoot, mergedDir);
			await vcs.detachGitDir(mergedDir, sourceCommonDir);
			return {
				mergedDir,
				backend: candidate,
				fellBack: candidate !== resolution.kind || resolution.fellBack,
				fallbackReason,
			};
		} catch (err) {
			await fs.rm(baseDir, { recursive: true, force: true });
			const message = errorMessage(err);
			if (!natives.isoIsUnavailableError(message)) throw err;
			fallbackReason ??= message;
		}
	}
	throw new Error(fallbackReason ?? "No isolation backend is available.");
}

/**
 * Tear down a handle returned by {@link ensureIsolation}. When native teardown fails for a mount or
 * subvolume backend, the workspace is kept with a retained-backend sidecar (recursive `rm` would
 * traverse the live mount); `omp worktree clear` retries the teardown later.
 */
export async function cleanupIsolation(handle: IsolationHandle): Promise<void> {
	const baseDir = path.dirname(handle.mergedDir);
	try {
		await natives.isoStop(handle.backend, handle.mergedDir);
	} catch (err) {
		const retain = needsNativeTeardown(handle.backend);
		logger.warn("isolation backend stop failed during cleanup", {
			backend: handle.backend,
			mergedDir: handle.mergedDir,
			error: err instanceof Error ? err.message : String(err),
			retained: retain,
		});
		if (retain) {
			await writeRetainedBackend(baseDir, handle.backend).catch(writeErr =>
				logger.warn("retained-backend record write failed; unmount the workspace manually", {
					mergedDir: handle.mergedDir,
					error: writeErr instanceof Error ? writeErr.message : String(writeErr),
				}),
			);
			return;
		}
	}
	await fs.rm(baseDir, { recursive: true, force: true });
}

// ═══════════════════════════════════════════════════════════════════════════
// Branch-mode isolation
// ═══════════════════════════════════════════════════════════════════════════
export interface CommitToBranchResult {
	branchName?: string;
	rootPatch: string;
	nestedPatches: NestedRepoPatch[];
	baseSha?: string;
}

/**
 * Baseline WIP context needed to safely apply a delta patch whose hunks were
 * captured against `HEAD + WIP` (see {@link captureRepoDeltaPatch}). Passed
 * whenever {@link baselineHasRootWip} is true so {@link patchTree} can replay
 * the WIP first, then rewind WIP-only files after applying the delta.
 */
interface BaselineWipContext {
	readonly staged: string;
	readonly unstaged: string;
	readonly untrackedPatch: string;
}

function baselineWipPatches(wip: BaselineWipContext | undefined): string[] {
	return wip ? [wip.staged, wip.unstaged, wip.untrackedPatch].filter(p => p.trim()) : [];
}

/** Resolve `parentSha + patchText` via temporary index, falling back to `--3way` then WIP replay + rewind. */
async function patchTree(
	repoDir: string,
	parentSha: string,
	taskId: string,
	patchText: string,
	baselineWip?: BaselineWipContext,
): Promise<string> {
	let plainErr: vcs.VcsError;
	try {
		return await writeSyntheticTree(repoDir, parentSha, [patchText]);
	} catch (err) {
		if (!vcs.isVcsError(err)) throw err;
		plainErr = err;
	}
	let threeWayErr: vcs.VcsError;
	try {
		return await writeSyntheticTree(repoDir, parentSha, [patchText], true);
	} catch (err) {
		if (!vcs.isVcsError(err)) throw err;
		threeWayErr = err;
	}
	const wipPatches = baselineWipPatches(baselineWip);
	const logContext = {
		taskId,
		threeWayStderr: threeWayErr.stderr.slice(0, 2000),
		initialStderr: plainErr.stderr.slice(0, 2000),
		patchSize: patchText.length,
		patchHead: patchText.slice(0, 500),
	};
	if (wipPatches.length === 0) {
		logger.error("commitToBranch: git apply --3way failed", logContext);
		throw new Error(`git apply --3way failed for task ${taskId}: ${logContext.threeWayStderr}`);
	}
	try {
		const withWip = await writeSyntheticTree(repoDir, parentSha, wipPatches);
		const deltaFiles = new Set(patchTouchedFiles(patchText));
		const wipOnly = new Set(wipPatches.flatMap(patchTouchedFiles).filter(f => !deltaFiles.has(f)));
		const rewind =
			wipOnly.size > 0
				? selectPatchFiles(await diffTreeOrEmpty(vcs.requireGit(repoDir), withWip, parentSha), wipOnly, true)
				: "";
		return await writeSyntheticTree(repoDir, parentSha, [...wipPatches, patchText, rewind]);
	} catch (wipErr) {
		if (!vcs.isVcsError(wipErr)) throw wipErr;
		const stderr = wipErr.stderr.slice(0, 2000);
		logger.error("commitToBranch: git apply with baseline WIP failed", { ...logContext, stderr });
		throw new Error(`git apply with baseline WIP failed for task ${taskId}: ${stderr}`);
	}
}

/** Commit `parentSha + patchText` as a detached commit object; returns its sha. */
async function commitPatch(
	repoDir: string,
	parentSha: string,
	taskId: string,
	patchText: string,
	message: string,
	author?: VcsCommitAuthor,
	baselineWip?: BaselineWipContext,
): Promise<string> {
	const tree = await patchTree(repoDir, parentSha, taskId, patchText, baselineWip);
	return vcs.requireGit(repoDir).commitTree(tree, [parentSha], message, author);
}

async function replayFilteredAgentCommits(opts: {
	baseline: WorktreeBaseline;
	commitMessage?: (diff: string) => Promise<string | null>;
	fallbackMessage: string;
	isolationDir: string;
	isolationHead: string;
	repoRoot: string;
	rootPatch: string;
	taskId: string;
}): Promise<string> {
	const baselineSha = opts.baseline.root.headCommit;
	const repo = vcs.requireGit(opts.repoRoot);
	const isolationRepo = vcs.requireGit(opts.isolationDir);
	const agentCommits = await isolationRepo.revListRange(baselineSha, opts.isolationHead);
	const baselineWip = [opts.baseline.root.staged, opts.baseline.root.unstaged, opts.baseline.root.untrackedPatch];
	// Seed dirty-side blobs into parent ODB before `--3way` synthesis.
	await writeSyntheticTree(opts.repoRoot, baselineSha, baselineWip);
	const dirtyBaselineTree = await writeSyntheticTree(opts.isolationDir, baselineSha, baselineWip);
	// The agent can branch from a commit older than the baseline (`git switch
	// -c work <older>`). Measure its work from where it forked, or every state
	// below also undoes what the baseline commit added since that fork.
	const forkSha = (await isolationRepo.mergeBase(baselineSha, opts.isolationHead)) ?? baselineSha;
	const dirtyForkTree =
		forkSha === baselineSha
			? dirtyBaselineTree
			: await writeSyntheticTree(opts.isolationDir, forkSha, baselineWip).catch(err => {
					if (!vcs.isVcsError(err)) throw err;
					return writeSyntheticTree(opts.isolationDir, forkSha, []);
				});
	let tip = baselineSha;
	let previousFilteredTree = baselineSha;
	for (const commitSha of agentCommits) {
		const taskStatePatch = await diffTreeOrEmpty(isolationRepo, dirtyForkTree, `${commitSha}^{tree}`);
		// The delta is captured against `HEAD + baseline WIP`, so synthesise the
		// filtered tree through `patchTree` with that WIP context: hunks that
		// touch WIP paths — including deletions of untracked WIP the agent never
		// committed — replay against the WIP state and are rewound afterwards
		// instead of failing against the clean baseline tree with
		// "patch does not apply: … does not exist".
		const currentFilteredTree = await patchTree(
			opts.repoRoot,
			baselineSha,
			opts.taskId,
			taskStatePatch,
			opts.baseline.root,
		);
		const commitPatchText = await diffTreeOrEmpty(repo, previousFilteredTree, currentFilteredTree);
		if (commitPatchText.trim()) {
			const details = await isolationRepo.commitDetails(commitSha);
			tip = await commitPatch(
				opts.repoRoot,
				tip,
				opts.taskId,
				commitPatchText,
				details.message || commitSha,
				details.author,
			);
		}
		previousFilteredTree = currentFilteredTree;
	}
	// `rootPatch` is measured from the dirty baseline; rebase it onto the fork
	// point like the commits above. Both the no-commit path and the leftover
	// below use it.
	const finalStatePatch =
		forkSha === baselineSha
			? opts.rootPatch
			: await diffTreeOrEmpty(
					isolationRepo,
					dirtyForkTree,
					await writeSyntheticTree(opts.isolationDir, dirtyBaselineTree, [opts.rootPatch]),
				);
	if (tip === baselineSha) {
		// No filtered commit landed. Synthesising `HEAD + rootPatch` fails
		// whenever rootPatch's WIP context can't be applied to a HEAD-only
		// index (untracked WIP + agent modifies, staged-new WIP + agent
		// modifies — see #4136), so collapse the isolation output onto a
		// single WIP-seeded commit, matching the no-agent-commit path. This
		// also covers an agent that committed only baseline WIP.
		if (!finalStatePatch.trim()) return tip;
		const msg = (opts.commitMessage && (await opts.commitMessage(finalStatePatch))) || opts.fallbackMessage;
		return commitPatch(opts.repoRoot, tip, opts.taskId, finalStatePatch, msg, undefined, opts.baseline.root);
	}
	// Reconstruct the final HEAD-derived tree with the same dirty-side blobs
	// and 3-way synthesis used above; anything left is uncommitted work. The
	// same WIP context applies: `rootPatch` is captured against `HEAD + WIP`,
	// so synthesise through `patchTree` or hunks touching WIP paths fail on the
	// clean baseline tree ("patch does not apply: … does not exist").
	const finalFilteredTree = await patchTree(
		opts.repoRoot,
		baselineSha,
		opts.taskId,
		finalStatePatch,
		opts.baseline.root,
	);
	const leftoverPatch = await diffTreeOrEmpty(repo, previousFilteredTree, finalFilteredTree);
	if (!leftoverPatch.trim()) return tip;
	const msg = (opts.commitMessage && (await opts.commitMessage(leftoverPatch))) || opts.fallbackMessage;
	return commitPatch(opts.repoRoot, tip, opts.taskId, leftoverPatch, msg);
}

/**
 * Capture task-only changes from the isolation worktree onto a parent-repo
 * branch named `omp/task/${taskId}`. Only root-repo changes go on the branch;
 * nested-repo patches are returned separately because the parent git can't
 * track files inside gitlinks.
 *
 * Commits are built as detached objects through temporary indexes and the
 * branch ref is written once the whole chain exists, so no checkout is ever
 * materialised and a crash mid-capture leaves no branch or worktree behind.
 *
 * If the agent committed inside isolation (HEAD moved past
 * `baseline.root.headCommit`), clean-baseline runs fetch the raw commit range
 * into the parent repo and later cherry-pick `baseSha..branchName`, preserving
 * every message and author verbatim. Dirty-baseline runs rewrite each agent
 * commit against the captured baseline WIP before committing it to the task
 * branch, so user staged/unstaged/untracked changes present at isolation
 * start are not replayed into the parent commit history.
 *
 * If the agent did not commit, the captured delta is collapsed onto a single
 * branch commit with an AI-generated (or fallback) message.
 *
 * Returns `null` when no root or nested changes exist. `delta` is the run's
 * change set when the caller already read it (as {@link captureDeltaPatch}
 * would); otherwise it is captured here.
 */
export async function commitToBranch(
	isolationDir: string,
	baseline: WorktreeBaseline,
	taskId: string,
	description: string | undefined,
	commitMessage?: (diff: string) => Promise<string | null>,
	delta?: DeltaPatchResult,
): Promise<CommitToBranchResult | null> {
	const baselineSha = baseline.root.headCommit;
	const isolationHead = (await vcs.requireGit(isolationDir).headSha()) ?? "";
	const agentCommitted = isolationHead !== "" && isolationHead !== baselineSha;
	const { rootPatch, nestedPatches } = delta ?? (await captureDeltaPatch(isolationDir, baseline));
	if (!rootPatch.trim() && nestedPatches.length === 0) return null;
	if (!rootPatch.trim()) return { rootPatch, nestedPatches };

	const repoRoot = baseline.root.repoRoot;
	const repo = vcs.requireGit(repoRoot);
	const branchName = `omp/task/${taskId}`;
	const fallbackMessage = description || taskId;
	const hasWip = baselineWipPatches(baseline.root).length > 0;
	let tip: string;
	if (agentCommitted && hasWip) {
		tip = await replayFilteredAgentCommits({
			baseline,
			commitMessage,
			fallbackMessage,
			isolationDir,
			isolationHead,
			repoRoot,
			rootPatch,
			taskId,
		});
	} else if (agentCommitted) {
		// Transfer the agent's commit objects (which live in isolation's `.git`,
		// stranded once `cleanupIsolation` tears the workspace down) into the
		// parent repo's object DB and create the branch at the agent's HEAD.
		// `+HEAD:…` force-overwrites a stale branch from a prior run.
		await repo.fetch(isolationDir, "HEAD", `refs/heads/${branchName}`, GIT_NETWORK_TIMEOUT_MS);
		tip = isolationHead;
		// Leftover = anything still uncommitted in isolation on top of the
		// agent's last commit (staged, unstaged, untracked). The agent didn't
		// commit it, so it goes in as one AI-summarized trailing commit.
		const leftoverPatch = await captureRepoDeltaPatch(isolationDir, {
			repoRoot: isolationDir,
			headCommit: isolationHead,
			staged: "",
			unstaged: "",
			untracked: [],
			untrackedPatch: "",
		});
		if (leftoverPatch.trim()) {
			tip = await commitPatch(
				repoRoot,
				tip,
				taskId,
				leftoverPatch,
				(commitMessage && (await commitMessage(leftoverPatch))) || fallbackMessage,
			);
		}
	} else {
		tip = await commitPatch(
			repoRoot,
			baselineSha,
			taskId,
			rootPatch,
			(commitMessage && (await commitMessage(rootPatch))) || fallbackMessage,
			undefined,
			hasWip ? baseline.root : undefined,
		);
	}
	if (tip === baselineSha) return { rootPatch, baseSha: baselineSha, nestedPatches };
	await repo.createBranch(branchName, tip, true);
	return { branchName, baseSha: baselineSha, rootPatch, nestedPatches };
}

export interface MergeBranchResult {
	merged: string[];
	failed: string[];
	conflict?: string;
}

/**
 * Cherry-pick task branch commits sequentially onto HEAD. When `baseSha` is
 * provided the cherry-pick uses the inclusive range `baseSha..branchName`,
 * replaying every commit individually and preserving each commit's message
 * and author. When omitted, the branch is cherry-picked as a single commit
 * (legacy callers).
 *
 * The working tree is never stashed: each pick rewrites only the paths it
 * changes and is refused when one of them carries uncommitted edits, so
 * unrelated dirty files (and LFS checkouts) are left untouched.
 *
 * Stops on the first conflict and reports which branches succeeded.
 */
export async function mergeTaskBranches(
	repoRoot: string,
	branches: Array<{ branchName: string; taskId: string; description?: string; baseSha?: string }>,
): Promise<MergeBranchResult> {
	// Serialize against other in-process git mutations on this repo: concurrent
	// background merges would race on HEAD and the index.
	return withRepoLock(repoRoot, async () => {
		const repo = vcs.requireGit(repoRoot);
		const merged: string[] = [];
		for (const { branchName, baseSha } of branches) {
			try {
				for (const revision of baseSha ? await repo.revListRange(baseSha, branchName) : [branchName]) {
					await repo.cherryPick(revision).catch(error => {
						if (!vcs.isEmptyCherryPick(error)) throw error;
					});
				}
			} catch (error) {
				const stderr = vcs.isVcsError(error)
					? error.stderr.trim()
					: error instanceof Error
						? error.message
						: String(error);
				return {
					merged,
					failed: branches.slice(merged.length).map(b => b.branchName),
					conflict: `${branchName}: ${stderr}`,
				};
			}
			merged.push(branchName);
		}
		return { merged, failed: [] };
	});
}

/** Clean up temporary task branches. */
export async function cleanupTaskBranches(repoRoot: string, branches: string[]): Promise<void> {
	const repo = vcs.requireGit(repoRoot);
	for (const branch of branches) await repo.deleteBranch(branch, true).catch(() => {});
}
