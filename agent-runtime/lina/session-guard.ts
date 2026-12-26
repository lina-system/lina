/**
 * Prevents external shell commands from writing directly into a session's folder when OS-level
 * scratch confinement (Linux Landlock) is not active.
 *
 * The session folder and its files stay read-only (0500 directories, 0400/0500 files preserving
 * the owner execute bit) once a command runs or the engine writes to it, and are unlocked only
 * during the engine's own serialized masked writes (when no shell command is running) and on clean
 * shutdown. Existing masked files remain readable in the same turn and in later turns; files
 * outside the session folder are untouched.
 */
import type * as nodeFs from "node:fs";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { isEexist, isEnoent, isFsError } from "@lina-agent-runtime/utils/fs-error";

const DIR_LOCKED = 0o500;
const FILE_LOCKED = 0o400;
const DIR_WRITABLE = 0o700;
const FILE_WRITABLE = 0o600;
const OWNER_EXEC_BIT = 0o100;
const MODE_BITS = 0o777;
const FS_BATCH_SIZE = 16;

// Shared with ArtifactManager.save() through a zero-import symbol so `session-guard` stays light
// and `fn => guard.withWrite(fn)` wrappers still receive the target directory hint synchronously.
const PENDING_WRITE_TARGET_KEY = Symbol.for("lina.sessionGuard.pendingWriteTarget");

interface PendingWriteTarget {
	readonly dir: string;
	readonly created: Set<string>;
	lockFile?: (filePath: string) => Promise<void>;
}

function takePendingWriteTarget(): PendingWriteTarget | undefined {
	const slot = globalThis as Record<symbol, PendingWriteTarget | undefined>;
	const target = slot[PENDING_WRITE_TARGET_KEY];
	slot[PENDING_WRITE_TARGET_KEY] = undefined;
	return target;
}

async function mapBatched<T>(items: readonly T[], fn: (item: T) => Promise<void>): Promise<void> {
	if (items.length === 0) return;
	if (items.length === 1) {
		await fn(items[0]!);
		return;
	}
	for (let i = 0; i < items.length; i += FS_BATCH_SIZE) {
		await Promise.all(items.slice(i, i + FS_BATCH_SIZE).map(fn));
	}
}

/** Sets the mode unless `target` already has it. Returns `false` when `target` is gone. */
async function chmodIfNeeded(target: string, currentMode: number, desiredMode: number): Promise<boolean> {
	return (currentMode & MODE_BITS) === desiredMode || (await chmodIfPresent(target, desiredMode));
}

/** Returns `false` when `target` is gone. */
async function chmodIfPresent(target: string, mode: number): Promise<boolean> {
	try {
		await fs.chmod(target, mode);
		return true;
	} catch (error) {
		if (isEnoent(error)) return false;
		throw error;
	}
}

function relativeWithin(root: string, target: string): string | undefined {
	const rel = path.relative(path.resolve(root), path.resolve(target));
	if (rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel))) return rel;
	return undefined;
}

function isDirNotEmpty(error: unknown): boolean {
	return isEexist(error) || (isFsError(error) && error.code === "ENOTEMPTY");
}

function abortError(signal: AbortSignal): Error {
	if (signal.reason instanceof Error) return signal.reason;
	const error = new Error(typeof signal.reason === "string" ? signal.reason : "Aborted");
	error.name = "AbortError";
	return error;
}

/** Whether the OS kernel already confines shell commands to a scratch root (Linux Landlock). */
export function isOsScratchConfined(
	platform: NodeJS.Platform = process.platform,
	env: NodeJS.ProcessEnv = process.env,
): boolean {
	return platform === "linux" && Boolean(env.LINA_LANDLOCK_FD && env.LINA_WRITE_ROOT);
}

async function pathExists(target: string): Promise<boolean> {
	try {
		await fs.lstat(target);
		return true;
	} catch (error) {
		if (isEnoent(error)) return false;
		throw error;
	}
}

interface WalkFile {
	readonly path: string;
	readonly stat?: nodeFs.Stats;
}

// On FUSE/network filesystems `readdir(..., { withFileTypes: true })` may yield DT_UNKNOWN where
// all three predicates return false; fall back to `lstat` so directories still descend and symlinks stay skipped.
async function classifyEntries(
	root: string,
	entries: readonly nodeFs.Dirent[],
): Promise<{ dirs: string[]; files: WalkFile[] }> {
	const dirs: string[] = [];
	const files: WalkFile[] = [];
	const unknown: string[] = [];
	for (const entry of entries) {
		if (entry.isSymbolicLink()) continue;
		const child = path.join(root, entry.name);
		if (entry.isDirectory()) dirs.push(child);
		else if (entry.isFile()) files.push({ path: child });
		else unknown.push(child);
	}
	await mapBatched(unknown, async child => {
		let stat: nodeFs.Stats;
		try {
			stat = await fs.lstat(child);
		} catch (error) {
			if (isEnoent(error)) return;
			throw error;
		}
		if (stat.isSymbolicLink()) return;
		if (stat.isDirectory()) dirs.push(child);
		else files.push({ path: child, stat });
	});
	return { dirs, files };
}

/** Returns `false` when `root` is gone or a symlink, so nothing was locked. */
async function lockTree(root: string, state?: { hasEntries: boolean }, isRoot = true): Promise<boolean> {
	let stat;
	try {
		stat = await fs.lstat(root);
	} catch (error) {
		if (isEnoent(error)) return false;
		throw error;
	}
	if (stat.isSymbolicLink()) return false;
	if (!stat.isDirectory()) {
		return chmodIfNeeded(root, stat.mode, FILE_LOCKED | (stat.mode & OWNER_EXEC_BIT));
	}
	// Ensure directory is readable/searchable before descending in case of a partial prior lock.
	if ((stat.mode & DIR_LOCKED) !== DIR_LOCKED) {
		await chmodIfPresent(root, DIR_WRITABLE);
	}
	let entries: nodeFs.Dirent[];
	try {
		entries = await fs.readdir(root, { withFileTypes: true });
	} catch (error) {
		if (isEnoent(error)) return false;
		throw error;
	}
	if (isRoot && state && entries.length > 0) state.hasEntries = true;
	const { dirs, files } = await classifyEntries(root, entries);
	await mapBatched(files, async file => {
		let fileStat = file.stat;
		if (!fileStat) {
			try {
				fileStat = await fs.lstat(file.path);
			} catch (error) {
				if (isEnoent(error)) return;
				throw error;
			}
		}
		if (fileStat.isSymbolicLink()) return;
		await chmodIfNeeded(file.path, fileStat.mode, FILE_LOCKED | (fileStat.mode & OWNER_EXEC_BIT));
	});
	for (const dir of dirs) {
		await lockTree(dir, state, false);
	}
	return chmodIfNeeded(root, (stat.mode & DIR_LOCKED) !== DIR_LOCKED ? DIR_WRITABLE : stat.mode, DIR_LOCKED);
}

/**
 * Locks a directory tree read-only bottom-up (0400/0500 files preserving owner execute, 0500 dirs),
 * never following symlinks.
 */
export async function lockSessionTree(root: string): Promise<void> {
	await lockTree(root);
}

/**
 * Unlocks a directory tree top-down (0700 dirs, 0600/0700 files preserving owner execute),
 * never following symlinks.
 */
export async function unlockSessionTree(root: string): Promise<void> {
	let stat;
	try {
		stat = await fs.lstat(root);
	} catch (error) {
		if (isEnoent(error)) return;
		throw error;
	}
	if (stat.isSymbolicLink()) return;
	if (!stat.isDirectory()) {
		await chmodIfNeeded(root, stat.mode, FILE_WRITABLE | (stat.mode & OWNER_EXEC_BIT));
		return;
	}
	await chmodIfNeeded(root, stat.mode, DIR_WRITABLE);
	let entries: nodeFs.Dirent[];
	try {
		entries = await fs.readdir(root, { withFileTypes: true });
	} catch (error) {
		if (isEnoent(error)) return;
		throw error;
	}
	const { dirs, files } = await classifyEntries(root, entries);
	await mapBatched(files, async file => {
		let fileStat = file.stat;
		if (!fileStat) {
			try {
				fileStat = await fs.lstat(file.path);
			} catch (error) {
				if (isEnoent(error)) return;
				throw error;
			}
		}
		if (fileStat.isSymbolicLink()) return;
		await chmodIfNeeded(file.path, fileStat.mode, FILE_WRITABLE | (fileStat.mode & OWNER_EXEC_BIT));
	});
	for (const dir of dirs) {
		await unlockSessionTree(dir);
	}
}

export interface SessionFolderGuardOptions {
	/** Override OS confinement detection (defaults to `isOsScratchConfined()`). */
	osConfined?: boolean;
	/** Override platform check (defaults to `process.platform`). */
	platform?: NodeJS.Platform;
}

export interface CommandRunLease {
	/** Releases the command lease once the shell run finishes or aborts. */
	release(): void;
	/**
	 * Runs a host-side tool-command callback invoked while this shell command is paused waiting for
	 * it, allowing masked writes inside the callback without deadlocking on its own lease and
	 * guaranteeing the session folder is locked again before returning to the shell.
	 */
	runCallback<T>(fn: () => Promise<T>): Promise<T>;
}

export class SessionFolderGuard {
	readonly #folder: string;
	readonly #enabled: boolean;
	#commandSeq = 0;
	// Monotonic: once any command runs, every write batch ends with a full tree lock so loosened siblings cannot survive.
	#commandSeen = false;
	readonly #activeCommands = new Set<number>();
	readonly #pausedCommands = new Map<number, number>();
	readonly #activeWrites = new Set<string>();
	#writeSeq = 0;
	#writeScope: "none" | "targeted" | "full" = "none";
	#fullUnlocked = false;
	#primaryTargetedDir: string | undefined;
	readonly #targetedDirs = new Set<string>();
	readonly #targetedTargets: PendingWriteTarget[] = [];
	#createdForLock = false;
	#locked = false;
	#rootVerifiedLocked = false;
	// Set while a lock runs and left set when it fails: what it missed is unknown, so the next lock covers the whole tree.
	#lockIncomplete = false;
	#transition: Promise<void> | undefined;
	readonly #waiters: Array<() => void> = [];

	constructor(folder: string, options: SessionFolderGuardOptions = {}) {
		this.#folder = folder;
		const platform = options.platform ?? process.platform;
		const confined = options.osConfined ?? isOsScratchConfined(platform);
		this.#enabled = platform !== "win32" && !confined;
	}

	get enabled(): boolean {
		return this.#enabled;
	}

	#wait(signal?: AbortSignal): Promise<void> {
		if (signal?.aborted) return Promise.reject(abortError(signal));
		const { promise, resolve, reject } = Promise.withResolvers<void>();
		const onWake = () => {
			signal?.removeEventListener("abort", onAbort);
			resolve();
		};
		const onAbort = () => {
			const index = this.#waiters.indexOf(onWake);
			if (index !== -1) this.#waiters.splice(index, 1);
			reject(abortError(signal!));
		};
		this.#waiters.push(onWake);
		signal?.addEventListener("abort", onAbort, { once: true });
		return promise;
	}

	#waitForTransition(transition: Promise<void>, signal?: AbortSignal): Promise<void> {
		if (!signal) return transition;
		if (signal.aborted) return Promise.reject(abortError(signal));
		const { promise, resolve, reject } = Promise.withResolvers<void>();
		const onAbort = () => reject(abortError(signal));
		signal.addEventListener("abort", onAbort, { once: true });
		transition.then(
			() => {
				signal.removeEventListener("abort", onAbort);
				resolve();
			},
			error => {
				signal.removeEventListener("abort", onAbort);
				reject(error);
			},
		);
		return promise;
	}

	#wake(): void {
		for (const resolve of this.#waiters.splice(0)) resolve();
	}

	#blockingCommandCount(): number {
		let count = 0;
		for (const id of this.#activeCommands) {
			if (!this.#pausedCommands.has(id)) count++;
		}
		return count;
	}

	async #runTransition(fn: () => Promise<void>): Promise<void> {
		const task = (async () => {
			try {
				await fn();
			} finally {
				this.#transition = undefined;
				this.#wake();
			}
		})();
		this.#transition = task;
		await task;
	}

	async #ensureLocked(): Promise<void> {
		if (this.#locked) return;
		await this.#runTransition(async () => {
			if (!(await pathExists(this.#folder))) {
				await fs.mkdir(this.#folder, { recursive: true });
				this.#createdForLock = true;
			}
			await this.#lockFolder();
			if (!this.#locked) throw new Error("The session folder could not be locked");
		});
	}

	/** Locks the whole session folder. It counts as locked only when it was there and was locked. */
	async #lockFolder(): Promise<void> {
		const state = { hasEntries: false };
		const locked = await lockTree(this.#folder, state);
		if (state.hasEntries) this.#createdForLock = false;
		this.#locked = locked;
		this.#rootVerifiedLocked = locked;
		this.#lockIncomplete = false;
	}

	/**
	 * Unlocks only `dir` (and any missing ancestor chain inside `#folder` down to `dir`).
	 * Returns `false` if `dir` is outside `#folder` or traverses a symlink inside `#folder`.
	 */
	async #unlockTargetedDir(dir: string): Promise<boolean> {
		const rel = relativeWithin(this.#folder, dir);
		if (rel === undefined) return false;
		const resolvedRoot = path.resolve(this.#folder);
		const resolvedTarget = path.resolve(dir);
		const segments = rel === "" ? [] : rel.split(path.sep);
		// Multi-segment targets verify every existing segment inside `#folder` is not a symlink.
		if (segments.length > 1) {
			let cur = resolvedRoot;
			for (let i = 0; i < segments.length - 1; i++) {
				cur = path.join(cur, segments[i]!);
				try {
					const segStat = await fs.lstat(cur);
					if (segStat.isSymbolicLink() || !segStat.isDirectory()) return false;
				} catch (error) {
					if (isEnoent(error)) break;
					throw error;
				}
			}
		}
		const missing: string[] = [];
		let cur = resolvedTarget;
		for (;;) {
			let stat;
			try {
				stat = await fs.lstat(cur);
			} catch (error) {
				if (!isEnoent(error)) throw error;
				missing.push(cur);
				if (cur === resolvedRoot) {
					for (const pending of missing) this.#targetedDirs.add(pending);
					return true;
				}
				cur = path.dirname(cur);
				continue;
			}
			if (stat.isSymbolicLink() || !stat.isDirectory()) return false;
			if (cur !== resolvedRoot) this.#createdForLock = false;
			await chmodIfNeeded(cur, stat.mode, DIR_WRITABLE);
			this.#targetedDirs.add(cur);
			for (const pending of missing) this.#targetedDirs.add(pending);
			return true;
		}
	}

	#attachLockFile(target: PendingWriteTarget): void {
		// Overlap per-file chmod(0400) with concurrent saves instead of stacking all chmods in endWrite.
		target.lockFile = async filePath => {
			if (this.#writeScope !== "targeted") return;
			this.#createdForLock = false;
			await chmodIfPresent(filePath, FILE_LOCKED);
			target.created.delete(filePath);
		};
	}

	async #relockAfterFailure(): Promise<void> {
		this.#writeScope = "none";
		this.#fullUnlocked = false;
		this.#clearTargeted();
		this.#locked = false;
		this.#rootVerifiedLocked = false;
		this.#lockIncomplete = true;
		await this.#lockFolder();
	}

	async #unlockAndTrack(key: string, unlock: () => Promise<void>, onFail?: () => void): Promise<void> {
		let unlockError: { value: unknown } | undefined;
		await this.#runTransition(async () => {
			try {
				await unlock();
			} catch (error) {
				this.#activeWrites.delete(key);
				onFail?.();
				// Relock before clearing #transition so waiting enterCommand() wakes onto a locked tree
				// without inheriting this write's unlock error.
				if (this.#activeWrites.size === 0) await this.#relockAfterFailure();
				unlockError = { value: error };
			}
		});
		if (unlockError) throw unlockError.value;
	}

	#dropTargetedTarget(target: PendingWriteTarget): void {
		target.lockFile = undefined;
		const idx = this.#targetedTargets.indexOf(target);
		if (idx !== -1) this.#targetedTargets.splice(idx, 1);
	}

	#clearTargeted(): void {
		for (const target of this.#targetedTargets) target.lockFile = undefined;
		this.#targetedTargets.length = 0;
		this.#targetedDirs.clear();
		this.#primaryTargetedDir = undefined;
	}

	async #lockTargetedBatch(): Promise<void> {
		const files: string[] = [];
		for (const target of this.#targetedTargets) {
			target.lockFile = undefined;
			for (const file of target.created) files.push(file);
		}
		const dirCount = this.#targetedDirs.size;
		const dirs =
			dirCount === 1 ? [...this.#targetedDirs] : [...this.#targetedDirs].sort((a, b) => b.length - a.length);
		this.#targetedTargets.length = 0;
		this.#targetedDirs.clear();
		this.#primaryTargetedDir = undefined;
		if (files.length > 0) this.#createdForLock = false;
		// Check root BEFORE locking `dirs` so a fresh guard on an unlocked tree catches unlocked siblings too.
		const rootWasVerified = this.#rootVerifiedLocked;
		this.#rootVerifiedLocked = false;
		if (!rootWasVerified) {
			let rootStat;
			try {
				rootStat = await fs.lstat(this.#folder);
			} catch (error) {
				if (isEnoent(error)) return;
				throw error;
			}
			if (rootStat.isSymbolicLink() || (rootStat.mode & MODE_BITS) !== DIR_LOCKED) {
				await this.#lockFolder();
				return;
			}
			this.#rootVerifiedLocked = true;
		}
		if (files.length > 0) {
			await mapBatched(files, async file => {
				await chmodIfPresent(file, FILE_LOCKED);
			});
		}
		let present = true;
		for (const dir of dirs) {
			if (!(await chmodIfPresent(dir, DIR_LOCKED))) present = false;
		}
		// A missing folder may mean the session folder went with it, so the next command checks the whole tree.
		this.#locked = present;
		if (!present) this.#rootVerifiedLocked = false;
	}

	/**
	 * Enters an external command run: waits for any in-flight engine write to finish, locks the
	 * session folder read-only, and returns a lease with an idempotent release callback and a
	 * callback wrapper for mounted host tool commands. The folder stays locked after the command
	 * ends so lingering background children cannot write unmasked bytes either.
	 */
	async enterCommand(signal?: AbortSignal): Promise<CommandRunLease> {
		if (signal?.aborted) throw abortError(signal);
		if (!this.#enabled) {
			return {
				release: () => {},
				runCallback: fn => fn(),
			};
		}
		this.#commandSeen = true;
		if (this.#writeScope === "targeted") {
			this.#writeScope = "full";
			this.#rootVerifiedLocked = false;
			this.#clearTargeted();
		}
		while (this.#activeWrites.size > 0 || this.#transition) {
			if (signal?.aborted) throw abortError(signal);
			if (this.#transition) {
				await this.#waitForTransition(this.#transition, signal);
			} else {
				await this.#wait(signal);
			}
		}
		if (signal?.aborted) throw abortError(signal);
		const id = ++this.#commandSeq;
		this.#activeCommands.add(id);
		try {
			await this.#ensureLocked();
			if (signal?.aborted) throw abortError(signal);
		} catch (error) {
			this.#activeCommands.delete(id);
			this.#wake();
			throw error;
		}
		let released = false;
		const release = () => {
			if (released) return;
			released = true;
			this.#activeCommands.delete(id);
			this.#pausedCommands.delete(id);
			this.#wake();
		};
		const runCallback = async <T>(fn: () => Promise<T>): Promise<T> => {
			if (released) return fn();
			this.#pausedCommands.set(id, (this.#pausedCommands.get(id) ?? 0) + 1);
			this.#wake();
			try {
				return await fn();
			} finally {
				while (this.#activeWrites.size > 0 || this.#transition) {
					await (this.#transition ?? this.#wait());
				}
				const remaining = (this.#pausedCommands.get(id) ?? 1) - 1;
				if (remaining <= 0) this.#pausedCommands.delete(id);
				else this.#pausedCommands.set(id, remaining);
				if (!released && !this.#locked) {
					await this.#ensureLocked();
				}
			}
		};
		return { release, runCallback };
	}

	/**
	 * Begins an engine masked write into the session folder: waits until no active (unpaused)
	 * command is running, unlocks the session folder if it exists, and holds the write lease under
	 * `key`.
	 */
	async beginWrite(key: string, target?: PendingWriteTarget): Promise<void> {
		if (!this.#enabled) return;
		if (this.#activeWrites.has(key)) return;
		while (this.#blockingCommandCount() > 0 || this.#transition) {
			await (this.#transition ?? this.#wait());
		}
		if (this.#activeWrites.has(key)) return;
		const wasEmpty = this.#activeWrites.size === 0;
		const effectiveTarget = this.#commandSeen ? undefined : target;
		this.#activeWrites.add(key);
		if (wasEmpty) {
			if (effectiveTarget) {
				this.#writeScope = "targeted";
				this.#fullUnlocked = false;
				this.#targetedTargets.push(effectiveTarget);
				await this.#unlockAndTrack(
					key,
					async () => {
						this.#locked = false;
						const ok = await this.#unlockTargetedDir(effectiveTarget.dir);
						if (!ok) {
							this.#writeScope = "full";
							this.#rootVerifiedLocked = false;
							this.#clearTargeted();
							if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
							this.#fullUnlocked = true;
						} else if (this.#commandSeen || this.#writeScope !== "targeted") {
							this.#writeScope = "full";
							this.#rootVerifiedLocked = false;
							this.#clearTargeted();
						} else {
							this.#primaryTargetedDir = effectiveTarget.dir;
							this.#attachLockFile(effectiveTarget);
						}
					},
					() => this.#dropTargetedTarget(effectiveTarget),
				);
				return;
			}
			this.#writeScope = "full";
			this.#fullUnlocked = false;
			await this.#unlockAndTrack(key, async () => {
				this.#locked = false;
				this.#rootVerifiedLocked = false;
				if (await pathExists(this.#folder)) {
					await unlockSessionTree(this.#folder);
				}
				this.#fullUnlocked = true;
			});
			return;
		}
		if (this.#writeScope === "targeted") {
			if (effectiveTarget) {
				this.#targetedTargets.push(effectiveTarget);
				if (
					effectiveTarget.dir === this.#primaryTargetedDir ||
					this.#targetedDirs.has(path.resolve(effectiveTarget.dir))
				) {
					this.#attachLockFile(effectiveTarget);
					return;
				}
				await this.#unlockAndTrack(
					key,
					async () => {
						if (this.#commandSeen || this.#writeScope !== "targeted") {
							this.#writeScope = "full";
							this.#rootVerifiedLocked = false;
							this.#clearTargeted();
							if (!this.#fullUnlocked) {
								this.#locked = false;
								if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
								this.#fullUnlocked = true;
							}
							return;
						}
						this.#locked = false;
						const ok = await this.#unlockTargetedDir(effectiveTarget.dir);
						if (!ok) {
							this.#writeScope = "full";
							this.#rootVerifiedLocked = false;
							this.#clearTargeted();
							if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
							this.#fullUnlocked = true;
						} else if (this.#commandSeen || this.#writeScope !== "targeted") {
							this.#writeScope = "full";
							this.#rootVerifiedLocked = false;
							this.#clearTargeted();
							if (!this.#fullUnlocked) {
								if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
								this.#fullUnlocked = true;
							}
						} else {
							this.#attachLockFile(effectiveTarget);
						}
					},
					() => this.#dropTargetedTarget(effectiveTarget),
				);
			} else {
				// An unhinted write overlaps a targeted batch: escalate cleanly to full unlock/relock.
				this.#writeScope = "full";
				this.#rootVerifiedLocked = false;
				this.#clearTargeted();
				await this.#unlockAndTrack(key, async () => {
					this.#locked = false;
					if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
					this.#fullUnlocked = true;
				});
			}
			return;
		}
		if (this.#writeScope === "full" && !this.#fullUnlocked) {
			// enterCommand() escalated an in-flight targeted batch to "full" without unlocking siblings yet.
			await this.#unlockAndTrack(key, async () => {
				this.#locked = false;
				if (await pathExists(this.#folder)) await unlockSessionTree(this.#folder);
				this.#fullUnlocked = true;
			});
		}
	}

	/** Ends a write lease started with `beginWrite(key)` (or all leases of an agent when `prefix` is true). */
	async endWrite(key: string, prefix = false): Promise<void> {
		if (!this.#enabled) return;
		let removed = false;
		if (prefix) {
			for (const active of this.#activeWrites) {
				if (active.startsWith(key)) {
					this.#activeWrites.delete(active);
					removed = true;
				}
			}
		} else {
			removed = this.#activeWrites.delete(key);
		}
		if (!removed || this.#activeWrites.size > 0) return;
		while (this.#transition) await this.#transition;
		if (this.#activeWrites.size > 0) return;
		const scope = this.#writeScope;
		this.#writeScope = "none";
		this.#fullUnlocked = false;
		await this.#runTransition(async () => {
			this.#locked = false;
			const targeted = scope === "targeted" && !this.#commandSeen && !this.#lockIncomplete;
			this.#lockIncomplete = true;
			if (targeted) {
				await this.#lockTargetedBatch();
				this.#lockIncomplete = false;
				return;
			}
			this.#rootVerifiedLocked = false;
			this.#clearTargeted();
			await this.#lockFolder();
		});
	}

	/** Runs an engine masked write with the session folder temporarily unlocked, then re-locks it. */
	async withWrite<T>(fn: () => Promise<T>): Promise<T> {
		const target = takePendingWriteTarget();
		if (!this.#enabled) return fn();
		const key = `write\0${++this.#writeSeq}`;
		await this.beginWrite(key, target);
		try {
			return await fn();
		} finally {
			await this.endWrite(key);
		}
	}

	/**
	 * Restores normal owner permissions on clean engine shutdown (after shell processes have been
	 * disposed) and removes an empty folder created solely for locking.
	 */
	async close(): Promise<void> {
		if (!this.#enabled) return;
		while (this.#transition) await this.#transition;
		await this.#runTransition(async () => {
			if (!(await pathExists(this.#folder))) {
				this.#locked = false;
				this.#rootVerifiedLocked = false;
				return;
			}
			await unlockSessionTree(this.#folder);
			this.#locked = false;
			this.#rootVerifiedLocked = false;
			if (this.#createdForLock) {
				await fs.rmdir(this.#folder).catch(error => {
					if (!isEnoent(error) && !isDirNotEmpty(error)) throw error;
				});
			}
		});
	}
}
