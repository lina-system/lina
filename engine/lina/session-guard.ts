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
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { isEexist, isEnoent, isFsError } from "@lina-agent-runtime/utils/fs-error";

const DIR_LOCKED = 0o500;
const FILE_LOCKED = 0o400;
const DIR_WRITABLE = 0o700;
const FILE_WRITABLE = 0o600;
const OWNER_EXEC_BIT = 0o100;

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

/**
 * Locks a directory tree read-only bottom-up (0400/0500 files preserving owner execute, 0500 dirs),
 * never following symlinks.
 */
export async function lockSessionTree(root: string): Promise<void> {
	let stat;
	try {
		stat = await fs.lstat(root);
	} catch (error) {
		if (isEnoent(error)) return;
		throw error;
	}
	if (stat.isSymbolicLink()) return;
	if (!stat.isDirectory()) {
		await fs.chmod(root, FILE_LOCKED | (stat.mode & OWNER_EXEC_BIT)).catch(error => {
			if (!isEnoent(error)) throw error;
		});
		return;
	}
	// Ensure directory is readable/searchable before descending in case of a partial prior lock.
	if ((stat.mode & DIR_LOCKED) !== DIR_LOCKED) {
		await fs.chmod(root, DIR_WRITABLE).catch(error => {
			if (!isEnoent(error)) throw error;
		});
	}
	let entries: string[];
	try {
		entries = await fs.readdir(root);
	} catch (error) {
		if (isEnoent(error)) return;
		throw error;
	}
	for (const name of entries) {
		await lockSessionTree(path.join(root, name));
	}
	await fs.chmod(root, DIR_LOCKED).catch(error => {
		if (!isEnoent(error)) throw error;
	});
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
		await fs.chmod(root, FILE_WRITABLE | (stat.mode & OWNER_EXEC_BIT)).catch(error => {
			if (!isEnoent(error)) throw error;
		});
		return;
	}
	await fs.chmod(root, DIR_WRITABLE).catch(error => {
		if (!isEnoent(error)) throw error;
	});
	let entries: string[];
	try {
		entries = await fs.readdir(root);
	} catch (error) {
		if (isEnoent(error)) return;
		throw error;
	}
	for (const name of entries) {
		await unlockSessionTree(path.join(root, name));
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
	readonly #activeCommands = new Set<number>();
	readonly #pausedCommands = new Map<number, number>();
	readonly #activeWrites = new Set<string>();
	#writeSeq = 0;
	#createdForLock = false;
	#locked = false;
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
			await lockSessionTree(this.#folder);
			this.#locked = true;
		});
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
	async beginWrite(key: string): Promise<void> {
		if (!this.#enabled) return;
		if (this.#activeWrites.has(key)) return;
		while (this.#blockingCommandCount() > 0 || this.#transition) {
			await (this.#transition ?? this.#wait());
		}
		if (this.#activeWrites.has(key)) return;
		const wasEmpty = this.#activeWrites.size === 0;
		this.#activeWrites.add(key);
		if (wasEmpty) {
			try {
				await this.#runTransition(async () => {
					if (await pathExists(this.#folder)) {
						await unlockSessionTree(this.#folder);
					}
					this.#locked = false;
				});
			} catch (error) {
				this.#activeWrites.delete(key);
				this.#wake();
				throw error;
			}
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
		await this.#runTransition(async () => {
			if (await pathExists(this.#folder)) {
				const entries = await fs.readdir(this.#folder).catch(() => []);
				if (entries.length > 0) this.#createdForLock = false;
				await lockSessionTree(this.#folder);
				this.#locked = true;
			}
		});
	}

	/** Runs an engine masked write with the session folder temporarily unlocked, then re-locks it. */
	async withWrite<T>(fn: () => Promise<T>): Promise<T> {
		if (!this.#enabled) return fn();
		const key = `write\0${++this.#writeSeq}`;
		await this.beginWrite(key);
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
				return;
			}
			await unlockSessionTree(this.#folder);
			this.#locked = false;
			if (this.#createdForLock) {
				await fs.rmdir(this.#folder).catch(error => {
					if (!isEnoent(error) && !isDirNotEmpty(error)) throw error;
				});
			}
		});
	}
}
