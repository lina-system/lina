/** Shared isolation lifecycle: prepare repo root, run in isolated workspace, capture, and merge back. */
import * as fs from "node:fs/promises";
import * as path from "node:path";
import type * as natives from "@lina-agent-runtime/natives";
import * as vcs from "@lina-agent-runtime/natives/vcs";
import { postmortem, prompt } from "@lina-agent-runtime/utils";
import isolationErrorTemplate from "../prompts/tools/isolation-error.md" with { type: "text" };
import isolationSummaryTemplate from "../prompts/tools/isolation-summary.md" with { type: "text" };
import {
	AgentIdOwnedError,
	AgentLifecycleManager,
	freeAgentIdForSpawn,
	releaseLaunchAfter,
} from "../registry/agent-lifecycle";
import { AgentRegistry } from "../registry/agent-registry";
import type { FileChangeReport, ToolSession } from "../tools";
import { readSnapshot } from "../tools/file-changes";
import { generateCommitMessage } from "../utils/commit-message-generator";
import { patchSectionPaths, splitPatchSections } from "../utils/git-diff-paths";
import { trackLateCleanup } from "../utils/late-cleanup";
import { withRepoLock } from "../utils/repo-lock";
import { type ExecutorOptions, runSubprocess } from "./executor";
import { needsNativeTeardown, writeRetainedBackend } from "./isolation-ownership";
import { cfgTaskIsolationCommits } from "./settings";
import type { NestedRepoPatch, SingleResult } from "./task-details";
import {
	applyNestedPatches,
	captureDeltaPatch,
	captureIsolationBaseline,
	cleanupIsolation,
	cleanupTaskBranches,
	commitToBranch,
	type CommitToBranchResult,
	type DeltaPatchResult,
	ensureIsolation,
	getRepoRoot,
	mergeTaskBranches,
	type WorktreeBaseline,
} from "./worktree";

type IsoBackendKind = natives.IsoBackendKind;

/** Which isolation outcome `isolation-summary.md` should describe. */
export type IsolationSummaryKind =
	| "captured"
	| "capture-error"
	| "nested-apply-failed"
	| "not-applied"
	| "branch-merge-failed"
	| "branch-capture-failed"
	| "merge-error";

/** Context for `isolation-summary.md`; unused fields are simply absent. */
export interface IsolationSummaryContext {
	kind: IsolationSummaryKind;
	branchName?: string;
	/** Root patch path, only when it holds changes. */
	rootPatchPath?: string;
	nestedCount?: number;
	nestedPatchPaths?: string[];
	error?: string;
	conflict?: string;
}

/**
 * Render one isolation outcome as the model-facing suffix appended to a task
 * result. Always starts with a blank line so it separates from the output it
 * follows.
 */
export function renderIsolationSummary(context: IsolationSummaryContext): string {
	return `\n\n${prompt.render(isolationSummaryTemplate, { ...context })}`;
}

/**
 * Record artifact locations for `agent://` and mark the result as an isolated run. A result with none records
 * nothing: a launch refused for an id another agent holds wrote none, and the record under the id is that agent's.
 */
function rememberAgentArtifacts(result: SingleResult): SingleResult {
	const { outputPath, patchPath, branchName, nestedPatchPaths } = result;
	if ([outputPath, patchPath, branchName, nestedPatchPaths].some(v => v !== undefined)) {
		AgentRegistry.global().setHistory(result.id, { outputPath, patchPath, branchName, nestedPatchPaths });
	}
	return { ...result, isolated: true };
}

/** Keep a task branch when it holds commits or probe fails; delete only confirmed empty/absent branches. */
async function rescueTaskBranch(repoRoot: string, branchName: string, baseSha: string): Promise<string | undefined> {
	const repo = vcs.git(repoRoot);
	try {
		if ((await vcs.requireGit(repoRoot).revListRange(baseSha, branchName)).length > 0) return branchName;
	} catch {
		try {
			if (await repo?.refExists(`refs/heads/${branchName}`)) return branchName;
		} catch {
			// An inconclusive recovery probe must never risk deleting the only ref.
			return branchName;
		}
	}
	await repo?.deleteBranch(branchName, true).catch(() => {});
	return undefined;
}

/** Resolved repo shared by every isolated spawn in a single call. */
export interface IsolationContext {
	repoRoot: string;
}

/**
 * Resolve the git repo root isolated spawns are copied from and merged back
 * into. Throws when the cwd is not inside a git repository; callers surface
 * the error as a task-tool failure. Each spawn captures its own baseline from
 * its isolation copy (see {@link captureIsolationBaseline}).
 */
export async function prepareIsolationContext(cwd: string): Promise<IsolationContext> {
	return { repoRoot: await getRepoRoot(cwd) };
}

/** Fingerprint of a captured delta, used to skip re-committing an unchanged workspace on release. */
function deltaFingerprint(rootPatch: string, nestedPatches: readonly NestedRepoPatch[]): bigint | number {
	let key = rootPatch;
	for (const { relativePath, patch } of nestedPatches) key += `\0${relativePath}\0${patch}`;
	return Bun.hash(key);
}

/** Build a commit-message callback for branch/nested commits; `undefined` ⇒ fall back to generic message. */
export type BuildCommitMessage = () => undefined | ((diff: string) => Promise<string | null>);

/**
 * Construct the commit-message factory used by isolation branch commits and
 * nested-repo patch commits. Returns a closure that, each time it's called,
 * either yields an AI-backed `(diff) => Promise<string|null>` callback (when
 * `task.isolation.commits === "ai"` and a model registry is available) or
 * `undefined` so the caller falls back to a generic commit message.
 *
 * Centralized so `TaskTool` and the eval `agent()` bridge share one wiring;
 * a drift here previously meant the two callers built subtly different
 * generators for the same setting.
 */
export function makeIsolationCommitMessage(session: ToolSession): BuildCommitMessage {
	return () => {
		if (cfgTaskIsolationCommits.get(session.settings) !== "ai" || !session.modelRegistry) return undefined;
		const registry = session.modelRegistry;
		const settings = session.settings;
		const sessionId = session.getSessionId?.() ?? undefined;
		return async diff =>
			generateCommitMessage(
				diff,
				registry,
				settings,
				sessionId,
				session.getActiveModel?.()?.provider,
				session.sessionManager,
			);
	};
}

export interface IsolatedRunOptions {
	/**
	 * Base run options handed to the subagent subprocess. This helper sets
	 * `worktree`, clears prepared/path extension preloads and custom-tool paths
	 * (isolated runs re-discover inside the worktree), and forwards everything
	 * else unchanged.
	 */
	baseOptions: ExecutorOptions;
	/** Context returned by {@link prepareIsolationContext}. */
	context: IsolationContext;
	/** Materialises the run's workspace: {@link nativeWorkspace} or `ovnfsWorkspace` (`./ovnfs`). */
	openWorkspace: OpenWorkspace;
	agentId: string;
	mergeMode: "patch" | "branch";
	/** Output dir for `${agentId}.patch` artifacts (patch mode and branch-mode commit failures). */
	artifactsDir: string;
	/** Human description carried onto the branch commit (branch mode). */
	description?: string;
	/** Build a commit-message callback (`task.isolation.commits === "ai"`). */
	buildCommitMessage?: BuildCommitMessage;
	/**
	 * Construct a `SingleResult` when isolation setup throws — the caller has
	 * the full metadata (index, agent, assignment, modelOverride) needed to
	 * build a result shape consistent with their non-isolated path.
	 */
	buildFailureResult: (err: unknown) => SingleResult;
	/** Observe the real child result before post-run isolation work. */
	onSubprocessResult?: (result: SingleResult) => void;
}

/**
 * Write each nested-repo patch to `${artifactsDir}/${agentId}.nested-<n>-<path>.patch`
 * and return the paths. Throws on the first write failure: the caller must
 * then keep the isolation workspace alive, because it is the only other copy.
 * Every attempted destination is removed best-effort on failure — including
 * the in-progress file, which `Bun.write` may have created or truncated
 * before rejecting — so a half-written set cannot be mistaken for the
 * complete capture by the persisted-agent scanner.
 */
export async function persistNestedPatches(
	artifactsDir: string,
	agentId: string,
	nestedPatches: readonly NestedRepoPatch[],
): Promise<string[]> {
	const saved: string[] = [];
	try {
		for (const [index, nestedPatch] of nestedPatches.entries()) {
			const destination = path.join(
				artifactsDir,
				`${agentId}.nested-${index}-${nestedPatch.relativePath.replace(/[^a-zA-Z0-9._-]/g, "_") || "root"}.patch`,
			);
			// Track before writing: a mid-write failure (ENOSPC, quota) can
			// leave a truncated file behind, and `force: true` makes removing
			// a never-created path a no-op.
			saved.push(destination);
			await Bun.write(destination, nestedPatch.patch);
		}
	} catch (error) {
		await Promise.all(saved.map(file => fs.rm(file, { force: true }).catch(() => undefined)));
		throw error;
	}
	return saved;
}

interface IsolationPatchCapture {
	artifacts: {
		patchPath: string;
		hasRootChanges: boolean;
		nestedPatches: NestedRepoPatch[];
		nestedPatchPaths: string[];
	};
	/** The delta written. */
	delta: DeltaPatchResult;
	/** {@link deltaFingerprint} of the written delta. */
	fingerprint: bigint | number;
}

/**
 * Capture the isolation delta and write every part of it to disk — the root
 * patch and one file per nested repo — before the caller tears the workspace
 * down. Throws when any write fails so nothing captured is ever the only copy.
 */
async function writeIsolationPatch(
	changes: RunChanges,
	artifactsDir: string,
	agentId: string,
): Promise<IsolationPatchCapture> {
	const delta = await changes.delta();
	const patchPath = path.join(artifactsDir, `${agentId}.patch`);
	await Bun.write(patchPath, delta.rootPatch);
	const nestedPatchPaths = await persistNestedPatches(artifactsDir, agentId, delta.nestedPatches);
	return {
		artifacts: {
			patchPath,
			hasRootChanges: delta.rootPatch.trim().length > 0,
			nestedPatches: delta.nestedPatches,
			nestedPatchPaths,
		},
		delta,
		fingerprint: deltaFingerprint(delta.rootPatch, delta.nestedPatches),
	};
}

/** How an isolated run's changes are read: relative to the state its workspace opened in. */
interface RunChanges {
	/** Every change since the workspace opened. */
	delta(): Promise<DeltaPatchResult>;
	baseline(): Promise<WorktreeBaseline>;
}

/**
 * Read `workspace`'s changes. A workspace that keeps its own starting state
 * ({@link IsolationWorkspace.start}) needs nothing taken now; any other gets
 * its baseline captured before the run begins.
 */
async function trackChanges(workspace: IsolationWorkspace, repoRoot: string): Promise<RunChanges> {
	const start = workspace.start;
	if (!start) {
		const baseline = await captureIsolationBaseline(workspace.dir, repoRoot);
		return { delta: () => captureDeltaPatch(workspace.dir, baseline), baseline: async () => baseline };
	}
	let pending: Promise<WorktreeBaseline> | undefined;
	const baseline = (): Promise<WorktreeBaseline> =>
		(pending ??= start.baseline().catch((err: unknown) => {
			pending = undefined;
			throw err;
		}));
	return {
		delta: async () => {
			const rootPatch = await start.rootPatch();
			return rootPatch !== undefined
				? { rootPatch, nestedPatches: [] }
				: captureDeltaPatch(workspace.dir, await baseline());
		},
		baseline,
	};
}

/**
 * Move a retained isolation workspace out of its deterministic
 * (`repoRoot` + agent id) slot into a globally unique sibling, so a later
 * isolated run with the same id cannot wipe it: `ensureIsolation`
 * unconditionally removes the deterministic base dir before writing its
 * owner marker. The owner marker, `m` mount, and backend sidecar move along,
 * so `omp worktree clear` still classifies and reclaims the workspace with
 * native teardown. Backends needing it (mounts, Btrfs subvolumes) record the
 * sidecar BEFORE the move so it travels atomically — a crash between rename
 * and a later write would leave a mounted workspace with a dead owner and
 * no metadata, and cleanup would traverse the live mount.
 */
export interface RetainedWorkspace {
	dir: string;
	/**
	 * False when cleanup metadata is missing that `clear` would need: the
	 * sidecar could not be written (plausible under the same disk pressure
	 * that forced retention). The error must then say the mount needs a
	 * manual unmount instead of advertising plain `worktree clear`.
	 */
	sidecarOk: boolean;
}

export async function retainIsolationWorkspace(
	isolationDir: string,
	backend?: natives.IsoBackendKind,
): Promise<RetainedWorkspace> {
	const baseDir = path.dirname(isolationDir);
	let sidecarOk = true;
	// Record mount metadata before renaming so a crash never leaves a live mount unclassified.
	if (backend !== undefined && needsNativeTeardown(backend)) {
		sidecarOk = await writeRetainedBackend(baseDir, backend).then(
			() => true,
			() => false,
		);
	}
	const retainedBase = await vacateIsolationSlot(baseDir);
	return { dir: retainedBase ? path.join(retainedBase, path.basename(isolationDir)) : isolationDir, sidecarOk };
}

/**
 * Move a task-isolation base dir out of its deterministic slot into a unique
 * sibling and return the sibling, or `undefined` when the move keeps failing
 * (the workspace then stays where it is).
 */
export async function vacateIsolationSlot(baseDir: string): Promise<string | undefined> {
	const retainedBase = `${baseDir}.retained-${Date.now().toString(36)}-${Math.floor(Math.random() * 2 ** 32).toString(16)}`;
	// A valid move can still fail transiently (Windows AV/indexer locks);
	// retry briefly before conceding the deterministic slot.
	for (let attempt = 0; attempt < 3; attempt++) {
		try {
			await fs.rename(baseDir, retainedBase);
			return retainedBase;
		} catch {
			if (attempt < 2) await Bun.sleep(25);
		}
	}
	return undefined;
}

/**
 * The state a workspace opened in, kept by the workspace itself (an ovnfs
 * checkout's capture), so the runner need not take a baseline when it opens.
 */
export interface WorkspaceStart {
	/**
	 * The root repo's changes since the workspace opened, as `git diff --binary`
	 * writes them; `undefined` when only git can tell (they are then diffed
	 * against {@link baseline}).
	 */
	rootPatch(): Promise<string | undefined>;
	baseline(): Promise<WorktreeBaseline>;
}

/**
 * The checkout an isolated run works in, from materialisation to teardown:
 * a native copy or mount ({@link nativeWorkspace}) or an ovnfs checkout
 * (`ovnfsWorkspace` in `./ovnfs`). Capture and merge only see {@link dir}.
 */
export interface IsolationWorkspace {
	/** The checkout the subagent runs in. */
	readonly dir: string;
	/** Set when the workspace keeps the state it opened in; then no baseline is taken at start. */
	readonly start?: WorkspaceStart;
	/** Keep the workspace past the run (its changes could not be captured) and say where it stays. */
	retain(): Promise<RetainedWorkspace>;
	/** Tear the workspace down. */
	cleanup(): Promise<void>;
}

/** Opens the workspace of one isolated run in `repoRoot` for agent `agentId`. */
export type OpenWorkspace = (repoRoot: string, agentId: string) => Promise<IsolationWorkspace>;

/** Workspaces materialised by the natives PAL, `backend` a hint (`undefined` ⇒ the resolver picks). */
export function nativeWorkspace(backend: IsoBackendKind | undefined): OpenWorkspace {
	return async (repoRoot, agentId) => {
		const handle = await ensureIsolation(repoRoot, agentId, backend);
		return {
			dir: handle.mergedDir,
			retain: () => retainIsolationWorkspace(handle.mergedDir, handle.backend),
			cleanup: () => cleanupIsolation(handle),
		};
	};
}

function renderIsolationError(context: {
	kind: "merge-failed" | "patch-capture-failed" | "nested-capture-failed";
	message: string;
	captureError?: string;
	rescueBranch?: string;
	/** Set when the workspace was kept because its changes could not be written out. */
	retainedDir?: string;
	/**
	 * Set when the retained mount's unmount metadata is missing: cleanup
	 * cannot unmount before removal, so the message must direct a manual
	 * unmount instead of advertising plain `worktree clear`.
	 */
	sidecarMissing?: boolean;
}): string {
	return prompt.render(isolationErrorTemplate, { ...context });
}

/**
 * Run a subagent inside an isolation worktree and capture its changes.
 *
 * Branch mode: on success, commits the diff onto `omp/task/${agentId}` and
 * returns `branchName` + `nestedPatches` (+ `nestedPatchPaths`). On commit
 * failure the still-live isolation diff is written to
 * `${artifactsDir}/${agentId}.patch`, the task branch is kept when it already
 * carries commits (deleted otherwise), and `result.error` carries the
 * merge-failure message plus recovery hint.
 *
 * Patch mode: on success, writes `${artifactsDir}/${agentId}.patch` plus one
 * `${agentId}.nested-<n>-<path>.patch` per nested repo and returns
 * `patchPath` + `nestedPatches` + `nestedPatchPaths`.
 *
 * Failure paths preserve the underlying `SingleResult` whenever possible so
 * the caller can still surface the subagent's output; only isolation setup
 * itself routes through {@link IsolatedRunOptions.buildFailureResult}, and so
 * does a launch for an id another agent holds, refused before its workspace
 * opens so the holder's workspace, patches, branch and record stay as they were.
 *
 * Kept-alive runs retain the isolation handle through idle/parked lifecycle
 * transitions, then capture final changes and clean up on release. One-shot
 * and failed startup paths clean up in `finally`. If captured changes cannot
 * be written to disk, the workspace is retained under a unique `.retained-*`
 * sibling and its path is named in the resulting error.
 */
export async function runIsolatedSubprocess(opts: IsolatedRunOptions): Promise<SingleResult> {
	let changes: RunChanges | undefined;
	/** Fingerprint of the delta already handed to the caller at run end; release only re-captures on change. */
	let handedOff: bigint | number | undefined;
	let workspace: IsolationWorkspace | undefined;
	let deferredCleanup: Promise<void> | undefined;
	let retainWorkspace = false;
	let baseReleasePromise: Promise<void> | undefined;
	let cleanupPromise: Promise<void> | undefined;
	let releasePromise: Promise<void> | undefined;
	/** The run's IRC wake hold, released only once the run-end capture is done. */
	let releaseIrcWakes: (() => void) | undefined;
	/** The launch reservation of the id this launch holds, from the registry on main. */
	let reservation: string | undefined;

	const refusal = (): SingleResult => ({
		...opts.buildFailureResult(new AgentIdOwnedError(opts.agentId)),
		isolated: true,
	});
	const releaseBase = (): Promise<void> =>
		(baseReleasePromise ??= opts.baseOptions.onRelease?.() ?? Promise.resolve());
	const cleanupHandle = (): Promise<void> =>
		(cleanupPromise ??= (async () => {
			await releaseBase();
			if (workspace && !retainWorkspace) await workspace.cleanup();
		})());
	const retainWithError = async (
		result: SingleResult,
		ctx: Omit<Parameters<typeof renderIsolationError>[0], "retainedDir" | "sidecarMissing">,
	): Promise<SingleResult> => {
		retainWorkspace = true;
		const retained = await workspace!.retain();
		return rememberAgentArtifacts({
			...result,
			error: renderIsolationError({ ...ctx, retainedDir: retained.dir, sidecarMissing: !retained.sidecarOk }),
		});
	};
	const releaseIsolation = (): Promise<void> => {
		if (releasePromise) return releasePromise;
		releasePromise = (async () => {
			if (!workspace || !changes || retainWorkspace) return cleanupHandle();
			try {
				const capture = await writeIsolationPatch(changes, opts.artifactsDir, opts.agentId).catch(
					async captureErr => {
						retainWorkspace = true;
						const retained = await workspace!.retain();
						throw new Error(
							renderIsolationError({
								kind: "patch-capture-failed",
								message: captureErr instanceof Error ? captureErr.message : String(captureErr),
								retainedDir: retained.dir,
								sidecarMissing: !retained.sidecarOk,
							}),
						);
					},
				);
				const { patchPath, nestedPatchPaths } = capture.artifacts;
				AgentRegistry.global().setHistory(opts.agentId, { patchPath, nestedPatchPaths });
				// Nothing changed since the run-end capture the caller already
				// merged or applied: a branch now would only duplicate that work.
				if (capture.fingerprint === handedOff) return;
				const commitResult = await commitToBranch(
					workspace.dir,
					await changes.baseline(),
					opts.agentId,
					opts.description,
					undefined,
					capture.delta,
				);
				AgentRegistry.global().setHistory(opts.agentId, {
					patchPath,
					branchName: commitResult?.branchName,
					nestedPatchPaths,
				});
			} finally {
				await cleanupHandle();
			}
		})();
		// Session teardown has only a short grace period. Once the session has
		// stopped, let a signal exit wait for the final capture and backend stop
		// rather than abandoning a large sandbox when that grace period expires.
		const unregister = postmortem.register(`isolation-release:${opts.agentId}`, () => releasePromise, {
			exitOnly: true,
			deadlineMs: 120_000,
			waitMessage: "Finishing isolated task cleanup",
		});
		void releasePromise.then(unregister, unregister);
		return releasePromise;
	};

	try {
		// The workspace slot is keyed by the id, and an agent holding the id owns the
		// checkout there: the id must be free before the workspace opens. The launch
		// reserves the id in main's registry, in one step with checking that no other
		// launch on any thread holds it, then asks whether the id is free while it
		// holds that reservation.
		const registry = AgentRegistry.global();
		reservation = registry.reserveLaunch(opts.agentId);
		if (reservation === undefined || !(await freeAgentIdForSpawn(registry, opts.agentId))) return refusal();
		workspace = await opts.openWorkspace(opts.context.repoRoot, opts.agentId);
		changes = await trackChanges(workspace, opts.context.repoRoot);
		const result = await runSubprocess({
			...opts.baseOptions,
			worktree: workspace.dir,
			launchReservation: reservation,
			preloadedExtensionPaths: undefined,
			preloadedPreparedExtensions: undefined,
			preloadedCustomToolPaths: undefined,
			onCleanupDeferred: completion => {
				deferredCleanup = completion;
				opts.baseOptions.onCleanupDeferred?.(completion);
			},
			// One-shot runs get `releaseBase` (never touches the worktree): their
			// `finalizeSubagentLifecycle` calls `onRelease` before this function's
			// post-run capture, so the handle must survive until the `finally`
			// below cleans it up. Only kept-alive runs hand full capture+cleanup
			// (`releaseIsolation`) to the agent lifecycle.
			onRelease: opts.baseOptions.keepAlive === false ? releaseBase : releaseIsolation,
			deferIrcWakeRelease: release => {
				releaseIrcWakes = release;
			},
		});
		opts.onSubprocessResult?.(result);
		if (deferredCleanup && result.exitCode === 0) await deferredCleanup;
		if (result.exitCode !== 0) return rememberAgentArtifacts(result);

		if (opts.mergeMode === "branch") {
			let commitResult: CommitToBranchResult | null;
			let baseline: WorktreeBaseline | undefined;
			try {
				baseline = await changes.baseline();
				commitResult = await commitToBranch(
					workspace.dir,
					baseline,
					opts.agentId,
					opts.description,
					opts.buildCommitMessage?.(),
					await changes.delta(),
				);
			} catch (mergeErr) {
				// Preserve the task branch if it already carries agent commits before tearing down the workspace.
				const rescueBranch = baseline
					? await rescueTaskBranch(opts.context.repoRoot, `omp/task/${opts.agentId}`, baseline.root.headCommit)
					: undefined;
				const message = mergeErr instanceof Error ? mergeErr.message : String(mergeErr);
				try {
					const capture = await writeIsolationPatch(changes, opts.artifactsDir, opts.agentId);
					return rememberAgentArtifacts({
						...result,
						...capture.artifacts,
						error: renderIsolationError({ kind: "merge-failed", message, rescueBranch }),
					});
				} catch (patchErr) {
					return retainWithError(result, {
						kind: "merge-failed",
						message,
						captureError: patchErr instanceof Error ? patchErr.message : String(patchErr),
						rescueBranch,
					});
				}
			}
			handedOff = deltaFingerprint(commitResult?.rootPatch ?? "", commitResult?.nestedPatches ?? []);
			const branchMeta = {
				branchName: commitResult?.branchName,
				branchBaseSha: commitResult?.baseSha,
				nestedPatches: commitResult?.nestedPatches,
			};
			try {
				const nestedPatchPaths = await persistNestedPatches(
					opts.artifactsDir,
					opts.agentId,
					commitResult?.nestedPatches ?? [],
				);
				return rememberAgentArtifacts({ ...result, ...branchMeta, nestedPatchPaths });
			} catch (persistErr) {
				return retainWithError(
					{ ...result, ...branchMeta },
					{
						kind: "nested-capture-failed",
						message: persistErr instanceof Error ? persistErr.message : String(persistErr),
					},
				);
			}
		}

		try {
			const capture = await writeIsolationPatch(changes, opts.artifactsDir, opts.agentId);
			handedOff = capture.fingerprint;
			return rememberAgentArtifacts({ ...result, ...capture.artifacts });
		} catch (patchErr) {
			return retainWithError(result, {
				kind: "patch-capture-failed",
				message: patchErr instanceof Error ? patchErr.message : String(patchErr),
			});
		}
	} catch (err) {
		return rememberAgentArtifacts(opts.buildFailureResult(err));
	} finally {
		/** The workspace cleanup this `finally` hands on past the run's deferred executor cleanup. */
		let lateCleanup: Promise<void> | undefined;
		try {
			if (
				workspace &&
				!retainWorkspace &&
				!releasePromise &&
				!(opts.baseOptions.keepAlive !== false && AgentLifecycleManager.global().has(opts.agentId))
			) {
				if (deferredCleanup) {
					lateCleanup = deferredCleanup.then(cleanupHandle);
					trackLateCleanup(lateCleanup, { agentId: opts.agentId, resource: "isolation" });
				} else {
					await cleanupHandle();
				}
			}
			// The worktree is captured: a held peer message may now wake a turn in it.
			if (releaseIrcWakes && opts.baseOptions.deferIrcWakeRelease)
				opts.baseOptions.deferIrcWakeRelease(releaseIrcWakes);
			else releaseIrcWakes?.();
		} finally {
			if (reservation !== undefined)
				releaseLaunchAfter(AgentRegistry.global(), opts.agentId, reservation, lateCleanup ?? deferredCleanup);
		}
	}
}

export interface IsolationMergeOptions {
	result: SingleResult;
	repoRoot: string;
	mergeMode: "patch" | "branch";
	/**
	 * Journal each file a patch-mode merge rewrites as the subagent's change
	 * (see {@link ToolSession.recordFileChange}); the subagent's own edit records
	 * name its isolated checkout, not this repository.
	 */
	recordFileChange?: (change: FileChangeReport) => void;
	/** Agent id of the session merging the result (the subagent's parent). */
	parentAgentId?: string;
}

export interface IsolationMergeOutcome {
	summary: string;
	changesApplied: boolean | null;
	hadAnyChanges: boolean;
	mergedBranchForNestedPatches: boolean;
}

/**
 * Apply changes captured by {@link runIsolatedSubprocess} back to the parent
 * repo: patch apply (patch mode) or cherry-pick + cleanup (branch mode).
 *
 * The caller decides whether to run this at all — eval `agent()` with
 * `apply=False` skips this step and surfaces the patch artifact / branch name
 * instead.
 */
export async function mergeIsolatedChanges(opts: IsolationMergeOptions): Promise<IsolationMergeOutcome> {
	const { result, repoRoot, mergeMode } = opts;
	const repo = vcs.requireGit(repoRoot);
	try {
		if (mergeMode === "branch") {
			if (!result.branchName && result.exitCode === 0 && !result.aborted && result.error) {
				return {
					summary: renderIsolationSummary({
						kind: "branch-capture-failed",
						error: result.error,
						rootPatchPath: result.patchPath,
						nestedPatchPaths: result.nestedPatchPaths,
					}),
					changesApplied: false,
					hadAnyChanges: false,
					mergedBranchForNestedPatches: false,
				};
			}
			const nestedOnly =
				!result.branchName && result.exitCode === 0 && !result.aborted && (result.nestedPatches?.length ?? 0) > 0;
			if (!result.branchName || result.exitCode !== 0 || result.aborted) {
				return {
					summary: nestedOnly
						? "\n\nNo root changes to apply; nested repository patches captured."
						: "\n\nNo changes to apply.",
					changesApplied: true,
					hadAnyChanges: nestedOnly,
					mergedBranchForNestedPatches: nestedOnly,
				};
			}
			const mergeResult = await mergeTaskBranches(repoRoot, [
				{
					branchName: result.branchName,
					taskId: result.id,
					description: result.description,
					baseSha: result.branchBaseSha,
				},
			]);
			const merged = mergeResult.merged.includes(result.branchName);
			const changesApplied = mergeResult.failed.length === 0;
			const hadAnyChanges = changesApplied && mergeResult.merged.length > 0;
			if (changesApplied) await cleanupTaskBranches(repoRoot, [result.branchName]);
			return {
				summary: changesApplied
					? hadAnyChanges
						? `\n\nMerged branch: ${result.branchName}`
						: "\n\nNo changes to apply."
					: renderIsolationSummary({
							kind: "branch-merge-failed",
							branchName: result.branchName,
							conflict: mergeResult.conflict,
							nestedPatchPaths: result.nestedPatchPaths,
						}),
				changesApplied,
				hadAnyChanges,
				mergedBranchForNestedPatches: merged,
			};
		}

		let changesApplied = true;
		let hadAnyChanges = false;
		if (result.exitCode === 0 && !result.error && !result.aborted) {
			if (!result.patchPath) {
				changesApplied = false;
			} else {
				const patchText = await Bun.file(result.patchPath).text();
				if (patchText.trim()) {
					const normalized = patchText.endsWith("\n") ? patchText : `${patchText}\n`;
					const touchedFiles = new Set<string>();
					for (const section of splitPatchSections(normalized))
						for (const file of patchSectionPaths(section)) touchedFiles.add(file);
					const touched = opts.recordFileChange
						? await Promise.all(
								[...touchedFiles].map(async file => ({
									absolute: path.join(repoRoot, file),
									before: await readSnapshot(path.join(repoRoot, file)),
								})),
							)
						: [];
					({ changesApplied, hadAnyChanges } = await applyRootPatch(repo, repoRoot, normalized));
					if (changesApplied && hadAnyChanges) {
						for (const { absolute, before } of touched) {
							const after = await readSnapshot(absolute);
							if (!before || !after || before.text === after.text) continue;
							opts.recordFileChange?.({
								path: absolute,
								tool: "task",
								before: before.text,
								after: after.text,
								agent: { agent: result.id, parent: opts.parentAgentId },
							});
						}
					}
				}
			}
		}
		return {
			summary: changesApplied
				? hadAnyChanges
					? "\n\nApplied patches: yes"
					: "\n\nNo changes to apply."
				: renderIsolationSummary({
						kind: "not-applied",
						rootPatchPath: result.patchPath,
						nestedPatchPaths: result.nestedPatchPaths,
					}),
			changesApplied,
			hadAnyChanges,
			mergedBranchForNestedPatches: false,
		};
	} catch (mergeErr) {
		return {
			summary: renderIsolationSummary({
				kind: "merge-error",
				error: mergeErr instanceof Error ? mergeErr.message : String(mergeErr),
				branchName: result.branchName,
				rootPatchPath: result.patchPath,
				nestedPatchPaths: result.nestedPatchPaths,
			}),
			changesApplied: false,
			hadAnyChanges: false,
			mergedBranchForNestedPatches: false,
		};
	}
}

/**
 * Check and apply one isolated run's root patch to the parent worktree.
 *
 * Holds the per-repo lock across the checks and the apply: `git apply`
 * rewrites each touched file whole, so concurrent merge-backs touching the
 * same file would otherwise read the same preimage and the last writer would
 * silently drop the others' hunks while every caller reports success.
 */
async function applyRootPatch(
	repo: natives.VcsGitRepo,
	repoRoot: string,
	patch: string,
): Promise<{ changesApplied: boolean; hadAnyChanges: boolean }> {
	return withRepoLock(repoRoot, async () => {
		// Idempotence: declare a no-op only when the reverse patch applies AND
		// the forward patch does not. `--reverse --check` alone can theoretically
		// succeed if the file happens to carry the postimage at another location
		// via git-apply's fuzz factor; requiring the forward check to fail
		// removes that ambiguity while still catching true already-applied
		// runs. Reads only — neither call touches the worktree, unlike
		// `--3way --check`, which exits 0 even when the real apply would
		// leave conflict markers and unmerged index entries.
		const [alreadyApplied, forwardApplies] = await Promise.all([
			repo.canApplyPatch(patch, { reverse: true }).catch(() => false),
			repo.canApplyPatch(patch, {}).catch(() => false),
		]);
		if (alreadyApplied && !forwardApplies) return { changesApplied: true, hadAnyChanges: false };
		if (!forwardApplies) return { changesApplied: false, hadAnyChanges: false };
		return repo.applyPatch(patch, {}).then(
			() => ({ changesApplied: true, hadAnyChanges: true }),
			() => ({ changesApplied: false, hadAnyChanges: false }),
		);
	});
}

export interface NestedPatchApplyOptions {
	result: SingleResult;
	repoRoot: string;
	mergeMode: "patch" | "branch";
	changesApplied: boolean | null;
	mergedBranchForNestedPatches: boolean;
	/** Optional AI commit-message callback for nested commits; falls back to a generic message. */
	commitMessage?: (diff: string) => Promise<string | null>;
}

/**
 * Apply nested-repo patches after the parent merge phase. Centralizes the
 * three-way gate (exitCode/aborted, patch-mode failed parent, branch-mode
 * branch-merged) and the non-fatal failure handling so `TaskTool` and the
 * eval `agent()` bridge use one implementation.
 *
 * Returns a system-notification suffix to append to the parent merge summary,
 * or an empty string when nothing was applied or the nested apply succeeded.
 */
export async function applyEligibleNestedPatches(opts: NestedPatchApplyOptions): Promise<string> {
	const { result, repoRoot, mergeMode, changesApplied, mergedBranchForNestedPatches, commitMessage } = opts;
	const nestedPatches = result.nestedPatches ?? [];
	if (
		(mergeMode === "patch" && changesApplied === false) ||
		nestedPatches.length === 0 ||
		result.exitCode !== 0 ||
		result.aborted ||
		(mergeMode === "branch" && !mergedBranchForNestedPatches)
	) {
		return "";
	}
	try {
		const warnings = await applyNestedPatches(repoRoot, nestedPatches, commitMessage);
		return warnings.length === 0 ? "" : `\n\n<system-notification>${warnings.join("\n")}</system-notification>`;
	} catch (applyErr) {
		// Nested patch failures are non-fatal to the parent merge, but the patch
		// files are the only surviving copy of that work — name them.
		return renderIsolationSummary({
			kind: "nested-apply-failed",
			error: applyErr instanceof Error ? applyErr.message : String(applyErr),
			nestedPatchPaths: result.nestedPatchPaths,
		});
	}
}
