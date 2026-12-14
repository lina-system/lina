/**
 * Prevents external shell commands from writing directly into a session's folder when OS-level
 * scratch confinement (Linux Landlock) is not active.
 *
 * The session folder and its files stay read-only (0500 directories, 0400 files) once a command
 * runs or the engine writes to it, and are unlocked only during the engine's own serialized masked
 * writes (when no shell command is running) and on clean shutdown. Existing masked files remain
 * readable in the same turn and in later turns; files outside the session folder are untouched.
 */
import * as fs from "node:fs/promises";
import * as path from "node:path";

const DIR_LOCKED = 0o500;
const FILE_LOCKED = 0o400;
const DIR_WRITABLE = 0o700;
const FILE_WRITABLE = 0o600;

function isEnoent(error: unknown): boolean {
	return typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT";
}

function isEnotempty(error: unknown): boolean {
	return (
		typeof error === "object" &&
		error !== null &&
		"code" in error &&
		(error.code === "ENOTEMPTY" || error.code === "EEXIST")
	);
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

/** Locks a directory tree read-only bottom-up (0400 files, 0500 dirs), never following symlinks. */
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
		await fs.chmod(root, FILE_LOCKED).catch(error => {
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

/** Unlocks a directory tree top-down (0700 dirs, 0600 files), never following symlinks. */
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
		await fs.chmod(root, FILE_WRITABLE).catch(error => {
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

export class SessionFolderGuard {
	readonly #folder: string;
	readonly #enabled: boolean;
	#activeCommands = 0;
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

	#wait(): Promise<void> {
		const { promise, resolve } = Promise.withResolvers<void>();
		this.#waiters.push(resolve);
		return promise;
	}

	#wake(): void {
		for (const resolve of this.#waiters.splice(0)) resolve();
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

	/**
	 * Enters an external command run: waits for any in-flight engine write to finish, locks the
	 * session folder read-only, and returns an idempotent release callback. The folder stays locked
	 * after the command ends so lingering background children cannot write unmasked bytes either.
	 */
	async enterCommand(): Promise<() => void> {
		if (!this.#enabled) return () => {};
		while (this.#activeWrites.size > 0 || this.#transition) {
			await (this.#transition ?? this.#wait());
		}
		this.#activeCommands++;
		try {
			if (!this.#locked) {
				await this.#runTransition(async () => {
					if (!(await pathExists(this.#folder))) {
						await fs.mkdir(this.#folder, { recursive: true });
						this.#createdForLock = true;
					}
					await lockSessionTree(this.#folder);
					this.#locked = true;
				});
			}
		} catch (error) {
			this.#activeCommands = Math.max(0, this.#activeCommands - 1);
			this.#wake();
			throw error;
		}
		let released = false;
		return () => {
			if (released) return;
			released = true;
			this.#activeCommands = Math.max(0, this.#activeCommands - 1);
			if (this.#activeCommands === 0) this.#wake();
		};
	}

	/**
	 * Begins an engine masked write into the session folder: waits until no command is running,
	 * unlocks the session folder if it exists, and holds the write lease under `key`.
	 */
	async beginWrite(key: string): Promise<void> {
		if (!this.#enabled) return;
		if (this.#activeWrites.has(key)) return;
		while (this.#activeCommands > 0 || this.#transition) {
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
					if (!isEnoent(error) && !isEnotempty(error)) throw error;
				});
			}
		});
	}
}
