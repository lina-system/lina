import * as fs from "node:fs";
import * as fsp from "node:fs/promises";
import * as path from "node:path";
import { FileLock as NativeFileLock } from "@lina-agent-runtime/natives";
import { getSessionOwnersDir, getSessionsDir, getTestTempDir } from "@lina-agent-runtime/utils/dirs";
import { isBunTestRuntime } from "@lina-agent-runtime/utils/env";
import {
	acquireFileLockSync,
	type FileLockHandle,
	isFileLockHeld,
	tryAcquireFileLock,
	withFileLockSync,
} from "@lina-agent-runtime/utils/file-lock";
import { type FsError, hasFsCode, isEnoent } from "@lina-agent-runtime/utils/fs-error";
import * as logger from "@lina-agent-runtime/utils/logger";
import { popLoopPhase, pushLoopPhase, withLoopPhase } from "@lina-agent-runtime/utils/loop-phase";
import { peekFileEnds } from "@lina-agent-runtime/utils/peek-file";
import { isPidAlive } from "@lina-agent-runtime/utils/pid";
import { Snowflake } from "@lina-agent-runtime/utils/snowflake";
import { toError } from "@lina-agent-runtime/utils/type-guards";
import { purgeDeletedSessionRows } from "./session-db-purge";
import { readSessionHeaderIdSync } from "./session-header-id";
import { overlayTitleSlotContent, type SessionTitleUpdate, serializeTitleSlot } from "./session-title-slot";

const SESSION_WRITE_FLAGS = fs.constants.O_WRONLY | fs.constants.O_CREAT;
const SESSION_PUBLISH_LOCK_WAIT_MS = 500;
const SESSION_PUBLISH_LOCK_POLL_MS = 2;
const LINE_STREAM_CHUNK = 1 << 20;
const TEST_SESSION_OWNERS_DIR_ENV = "PI_TEST_SESSION_OWNERS_DIR";
const DRAFT_MARKER_SUFFIX = ".draft.json";
const utf8Decoder = new TextDecoder("utf-8");
const publishLockSleepBuffer = new Int32Array(new SharedArrayBuffer(4));
const sessionLeases = new Map<string, { lease: FileLockHandle; holders: number; draftMarker?: string }>();
const writerRegistry = new FinalizationRegistry<number>(fd => {
	try {
		fs.closeSync(fd);
	} catch {}
});

function sessionStagingPath(target: string): string {
	return path.join(path.dirname(target), `.${path.basename(target)}.${Snowflake.next()}.tmp`);
}

/** Rewrite through a symlink's target so renaming never replaces the link (#15878). */
function sessionPublishTarget(fpath: string): string {
	try {
		if (fs.lstatSync(fpath).isSymbolicLink()) return fs.realpathSync(fpath);
	} catch {}
	return fpath;
}

export interface SessionStorageStat {
	size: number;
	mtimeMs: number;
	mtime: Date;
}

export interface SessionStorageWriter {
	append(line: string): Promise<void>;
	appendSync?(line: string): void;
	flush(): Promise<void>;
	flushSync?(): void;
	isOpen(): boolean;
	close(): Promise<void>;
	getError(): Error | undefined;
}

export interface SessionStorageWriteOptions {
	expectedSize?: number | null;
}

export class SessionWriteConflictError extends Error {
	readonly path: string;
	readonly expectedSize: number | null;
	readonly actualSize: number | null;

	constructor(fpath: string, expectedSize: number | null, actualSize: number | null) {
		const expected = expectedSize === null ? "missing" : `${expectedSize} bytes`;
		const actual = actualSize === null ? "missing" : `${actualSize} bytes`;
		super(`Session file changed before rewrite: ${fpath} (expected ${expected}, found ${actual}).`);
		this.name = "SessionWriteConflictError";
		this.path = fpath;
		this.expectedSize = expectedSize;
		this.actualSize = actualSize;
	}
}

export class SessionLockError extends Error {
	readonly path: string;

	constructor(fpath: string, detail: string) {
		super(
			`Session publish lock unavailable for ${fpath}: ${detail}. The staged rewrite was discarded without publishing.`,
		);
		this.name = "SessionLockError";
		this.path = fpath;
	}
}

export interface WriteTextAtomicOptions extends SessionStorageWriteOptions {
	commitGuard?: () => boolean;
}

export interface SessionStorage {
	readonly defersSyncPublish?: boolean;
	confirmWrites?(path: string): Promise<void>;
	ensureDirSync(dir: string): void;
	existsSync(path: string): boolean;
	existsConfirmedSync?(path: string): boolean;
	writeTextSync(path: string, content: string, options?: SessionStorageWriteOptions): void;
	writeLinesSync?(path: string, lines: readonly string[], options?: SessionStorageWriteOptions): void;
	updateSessionTitle(path: string, update: SessionTitleUpdate): Promise<void>;
	statSync(path: string): SessionStorageStat;
	listFilesSync(dir: string, pattern: string): string[];
	exists(path: string): Promise<boolean>;
	readText(path: string): Promise<string>;
	readTextSync?(path: string): string;
	readTextSlices(path: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]>;
	scanLines?(path: string, visit: (line: string) => boolean): Promise<void>;
	writeText(path: string, content: string): Promise<void>;
	writeTextAtomic(path: string, content: string, options?: WriteTextAtomicOptions): Promise<void>;
	writeLinesAtomic?(path: string, lines: readonly string[], options?: WriteTextAtomicOptions): Promise<void>;
	rename(path: string, nextPath: string): Promise<void>;
	unlink(path: string): Promise<void>;
	deleteSessionWithArtifacts(
		sessionPath: string,
		options?: { historyDbPath?: string; statsDbPath?: string },
	): Promise<void>;
	withSessionFileLockSync?<T>(sessionPath: string, operation: () => T): T;
	claimSession?(
		sessionId: string,
		sessionPath: string,
		options?: { draftCwd?: string; draftDirectories?: readonly string[] },
	): (() => void) | null;
	isSessionOwnedElsewhere?(sessionPath: string): boolean;
	deleteSessionWithArtifactsIf?(sessionPath: string, shouldDelete: (content: string) => boolean): Promise<boolean>;
	openWriter(path: string, options?: { flags?: "a" | "w"; onError?: (err: Error) => void }): SessionStorageWriter;
	drain(): Promise<void>;
}

/** Compare identity through descriptors because by-name and handle stats disagree on Windows FSLogix. */
function statPathByHandle(filePath: string): fs.BigIntStats | undefined {
	let fd: number;
	try {
		fd = fs.openSync(filePath, "r");
	} catch (err) {
		if (isEnoent(err)) return undefined;
		throw err;
	}
	try {
		return fs.fstatSync(fd, { bigint: true });
	} finally {
		try {
			fs.closeSync(fd);
		} catch {}
	}
}

// Held-descriptor append keeps partial/crashed lines isolated without losing earlier lines;
// fsync is intentionally omitted so turns do not stall, while rollback truncates partial writes.
class FileSessionStorageWriter implements SessionStorageWriter {
	#fd: number;
	#heldIdentity: { ino: bigint; dev: bigint } | undefined;
	#pathIdentity: { ino: bigint; dev: bigint } | undefined;
	#fpath: string;
	#publishLock: ((append: () => void, landed: () => boolean) => void) | undefined;
	#closed = false;
	#error: Error | undefined;
	#onError: ((err: Error) => void) | undefined;

	constructor(
		fpath: string,
		options?: {
			flags?: "a" | "w";
			onError?: (err: Error) => void;
			publishLock?: (append: () => void, landed: () => boolean) => void;
		},
	) {
		this.#fpath = fpath;
		this.#publishLock = options?.publishLock;
		this.#onError = options?.onError;
		const dir = path.dirname(fpath);
		if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
		this.#fd = fs.openSync(
			fpath,
			SESSION_WRITE_FLAGS | ((options?.flags ?? "a") === "w" ? fs.constants.O_TRUNC : fs.constants.O_APPEND),
		);
		writerRegistry.register(this, this.#fd, this);
	}

	#heldFile(): { ino: bigint; dev: bigint } {
		if (!this.#heldIdentity) {
			const held = fs.fstatSync(this.#fd, { bigint: true });
			this.#heldIdentity = { ino: held.ino, dev: held.dev };
		}
		return this.#heldIdentity;
	}

	#pathNamesHeld(): boolean | undefined {
		let named: fs.BigIntStats;
		try {
			named = fs.statSync(this.#fpath, { bigint: true });
		} catch (err) {
			if (isEnoent(err)) return undefined;
			throw err;
		}
		if (this.#pathIdentity) return named.ino === this.#pathIdentity.ino && named.dev === this.#pathIdentity.dev;
		const live = statPathByHandle(this.#fpath);
		if (!live) return undefined;
		const held = this.#heldFile();
		if (live.ino !== held.ino || live.dev !== held.dev) return false;
		this.#pathIdentity = { ino: named.ino, dev: named.dev };
		return true;
	}

	#reopenIfReplaced(): number {
		if (this.#pathNamesHeld() !== false) return fs.fstatSync(this.#fd).size;
		const nextFd = fs.openSync(this.#fpath, SESSION_WRITE_FLAGS | fs.constants.O_APPEND);
		writerRegistry.unregister(this);
		try {
			fs.closeSync(this.#fd);
		} catch {}
		this.#fd = nextFd;
		this.#pathIdentity = undefined;
		writerRegistry.register(this, nextFd, this);
		const next = fs.fstatSync(nextFd, { bigint: true });
		this.#heldIdentity = { ino: next.ino, dev: next.dev };
		return Number(next.size);
	}

	// Fail-closed write rollback: restore original size via fd (or verified same-inode path)
	// so a short/failed append never leaves half-written JSONL garbage behind.
	#writeNow(line: string, originalSize: number): void {
		const buf = Buffer.from(line, "utf8");
		let offset = 0;
		try {
			while (offset < buf.length) {
				const written = fs.writeSync(this.#fd, buf, offset, buf.length - offset);
				if (written === 0) throw new Error("Short write");
				offset += written;
			}
		} catch (writeError) {
			try {
				fs.ftruncateSync(this.#fd, originalSize);
			} catch (rollbackError) {
				try {
					const rollbackFd = fs.openSync(this.#fpath, "r+");
					try {
						const orig = fs.fstatSync(this.#fd);
						const cur = fs.fstatSync(rollbackFd);
						if (orig.dev !== cur.dev || orig.ino !== cur.ino) {
							throw new Error("Session file was replaced before append rollback");
						}
						fs.ftruncateSync(rollbackFd, originalSize);
					} finally {
						fs.closeSync(rollbackFd);
					}
				} catch (pathRollbackError) {
					throw new AggregateError(
						[toError(writeError), toError(rollbackError), toError(pathRollbackError)],
						`Session append failed and its partial bytes could not be rolled back: ${toError(writeError).message}`,
					);
				}
			}
			throw writeError;
		}
	}

	appendSync(line: string): void {
		if (this.#closed) throw new Error("Writer closed");
		if (this.#error) throw this.#error;
		try {
			if (this.#publishLock) {
				this.#publishLock(
					() => this.#writeNow(line, this.#reopenIfReplaced()),
					() => this.#pathNamesHeld() !== false,
				);
			} else {
				this.#writeNow(line, fs.fstatSync(this.#fd).size);
			}
		} catch (err) {
			const error = toError(err);
			if (!this.#error) this.#error = error;
			this.#onError?.(error);
			throw error;
		}
	}

	async append(line: string): Promise<void> {
		this.appendSync(line);
	}

	async flush(): Promise<void> {
		if (this.#error) throw this.#error;
	}

	flushSync(): void {
		if (this.#error) throw this.#error;
	}

	isOpen(): boolean {
		return !this.#closed;
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		writerRegistry.unregister(this);
		try {
			fs.closeSync(this.#fd);
		} catch {}
		if (this.#error) throw this.#error;
	}

	getError(): Error | undefined {
		return this.#error;
	}
}

function sleepSyncMs(ms: number): void {
	if ("sleepSync" in Bun && typeof Bun.sleepSync === "function") Bun.sleepSync(ms);
	else Atomics.wait(publishLockSleepBuffer, 0, 0, ms);
}

function testSessionOwnersDir(): string | undefined {
	const exported = process.env[TEST_SESSION_OWNERS_DIR_ENV];
	if (exported || !isBunTestRuntime()) return exported;
	const dir = getTestTempDir("omp-test-session-owners");
	process.env[TEST_SESSION_OWNERS_DIR_ENV] = dir;
	return dir;
}
testSessionOwnersDir();

function sessionOwnersDir(): string {
	return testSessionOwnersDir() ?? getSessionOwnersDir();
}

function sessionLeasePath(sessionId: string, createDir: boolean): string {
	const name = /^[A-Za-z0-9_-]{1,128}$/.test(sessionId)
		? sessionId
		: `h-${Bun.hash.wyhash(sessionId).toString(16).padStart(16, "0")}`;
	const dir = sessionOwnersDir();
	if (process.platform !== "win32") {
		if (createDir) fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
		let st: fs.Stats;
		try {
			st = fs.lstatSync(dir);
		} catch (err) {
			if (!createDir && isEnoent(err)) return path.join(dir, name);
			throw err;
		}
		const uid = process.getuid?.();
		if (!st.isDirectory() || (uid !== undefined && st.uid !== uid) || (st.mode & 0o077) !== 0) {
			throw new Error(`Session ownership lease directory ${dir} is not a private directory owned by this user`);
		}
	}
	return path.join(dir, name);
}

export function tryAcquireSessionLease(sessionId: string): FileLockHandle | null {
	return tryAcquireFileLock(sessionLeasePath(sessionId, true));
}

export function isSessionLeaseHeld(sessionId: string): boolean | null {
	try {
		return isFileLockHeld(sessionLeasePath(sessionId, false));
	} catch {
		return null;
	}
}

function projectMoveLockPath(): string {
	const sessions = getSessionsDir();
	fs.mkdirSync(sessions, { recursive: true });
	return path.join(sessions, ".project-move");
}

export function findActiveSessionDraft(affected: (cwd: string) => boolean): string | undefined {
	const dir = sessionOwnersDir();
	let names: string[];
	try {
		names = fs.readdirSync(dir);
	} catch (error) {
		if (isEnoent(error)) return undefined;
		throw error;
	}
	for (const name of names) {
		if (!name.endsWith(DRAFT_MARKER_SUFFIX)) continue;
		const file = path.join(dir, name);
		try {
			if (!isFileLockHeld(file.slice(0, -DRAFT_MARKER_SUFFIX.length))) continue;
		} catch {}
		try {
			const draft: { id?: unknown; cwd?: unknown; directories?: unknown } = JSON.parse(
				fs.readFileSync(file, "utf8"),
			);
			if (
				typeof draft.id === "string" &&
				((typeof draft.cwd === "string" && affected(draft.cwd)) ||
					(Array.isArray(draft.directories) &&
						draft.directories.some(d => typeof d === "string" && affected(d)))) &&
				isSessionLeaseHeld(draft.id) !== false
			) {
				return draft.id;
			}
		} catch (error) {
			if (!isEnoent(error)) throw error;
		}
	}
	return undefined;
}

function writeLinesToFileSync(target: string, lines: readonly string[]): void {
	withLoopPhase("session.rewrite", () => {
		const fd = fs.openSync(target, "w");
		try {
			let chunk = "";
			for (const line of lines) {
				chunk += line;
				if (chunk.length < LINE_STREAM_CHUNK) continue;
				fs.writeFileSync(fd, chunk);
				chunk = "";
			}
			if (chunk.length > 0) fs.writeFileSync(fd, chunk);
		} finally {
			fs.closeSync(fd);
		}
	});
}

async function writeLinesToFile(target: string, lines: readonly string[]): Promise<void> {
	const sink = Bun.file(target).writer({ highWaterMark: LINE_STREAM_CHUNK });
	try {
		let next = 0;
		while (next < lines.length) {
			let written: number | Promise<number> = 0;
			pushLoopPhase("session.rewrite");
			try {
				while (next < lines.length && typeof written === "number") written = sink.write(lines[next++]);
			} finally {
				popLoopPhase();
			}
			if (typeof written !== "number") await written;
		}
	} catch (err) {
		try {
			await sink.end();
		} catch {}
		throw err;
	}
	await sink.end();
}

export class FileSessionStorage implements SessionStorage {
	#assertExpectedSize(fpath: string, expectedSize: number | null | undefined): void {
		if (expectedSize === undefined) return;
		let actualSize: number | null;
		try {
			actualSize = fs.statSync(fpath).size;
		} catch (error) {
			if (!isEnoent(error)) throw error;
			actualSize = null;
		}
		if (actualSize !== expectedSize) throw new SessionWriteConflictError(fpath, expectedSize, actualSize);
	}

	#publishLockPath(fpath: string): string {
		return path.join(path.dirname(fpath), `.${path.basename(fpath)}.lock`);
	}

	// Persistent OS gate sidecar serializes lockfile claims across current writers
	// (closing the two-reclaimer unlink race, rJDh) while keeping lockfile interop.
	#acquireOsPublishLock(fpath: string, gatePath: string): NativeFileLock {
		const deadline = Date.now() + SESSION_PUBLISH_LOCK_WAIT_MS;
		for (;;) {
			const gate = NativeFileLock.tryAcquire(gatePath);
			if (gate.acquired) return gate;
			gate.release();
			if (Date.now() >= deadline) throw new SessionLockError(fpath, "another writer holds the publish lock");
			sleepSyncMs(SESSION_PUBLISH_LOCK_POLL_MS);
		}
	}

	#withPublishLock(fpath: string, task: () => void): void {
		const lockPath = this.#publishLockPath(fpath);
		this.ensureDirSync(path.dirname(lockPath));
		const osGate = this.#acquireOsPublishLock(fpath, `${lockPath}.os`);
		try {
			this.#acquirePublishLock(fpath, lockPath);
			try {
				task();
			} finally {
				this.#releasePublishLock(fpath, lockPath);
			}
		} finally {
			osGate.release();
		}
	}

	#releasePublishLock(fpath: string, lockPath: string): void {
		try {
			fs.unlinkSync(lockPath);
		} catch (err) {
			if (!isEnoent(err)) logger.warn("Failed to remove session publish lock", { sessionFile: fpath, lockPath });
		}
	}

	// Cross-process publish lock serializes appends and atomic rewrites; when a lock file
	// is missing and the fast append landed on the held inode, skip lock creation.
	#withAppendLock(fpath: string, lockPath: string, gatePath: string, append: () => void, landed: () => boolean): void {
		let osGate: NativeFileLock;
		try {
			osGate = this.#acquireOsPublishLock(fpath, gatePath);
		} catch (err) {
			if (err instanceof SessionLockError) throw err;
			this.ensureDirSync(path.dirname(lockPath));
			osGate = this.#acquireOsPublishLock(fpath, gatePath);
		}
		try {
			let appended = false;
			if (!fs.existsSync(lockPath)) {
				append();
				appended = true;
				if (!fs.existsSync(lockPath) && landed()) return;
			}
			this.#acquirePublishLock(fpath, lockPath);
			try {
				if (!appended || !landed()) append();
			} finally {
				this.#releasePublishLock(fpath, lockPath);
			}
		} finally {
			osGate.release();
		}
	}

	#acquirePublishLock(fpath: string, lockPath: string): void {
		const deadline = Date.now() + SESSION_PUBLISH_LOCK_WAIT_MS;
		for (;;) {
			if (
				this.#tryCreatePublishLock(lockPath) ||
				(this.#stealStalePublishLock(lockPath) && this.#tryCreatePublishLock(lockPath))
			) {
				return;
			}
			if (Date.now() >= deadline) throw new SessionLockError(fpath, "another writer holds the publish lock");
			sleepSyncMs(SESSION_PUBLISH_LOCK_POLL_MS);
		}
	}

	#tryCreatePublishLock(lockPath: string): boolean {
		let fd: number;
		try {
			fd = fs.openSync(lockPath, "wx", 0o600);
		} catch (err) {
			if (!hasFsCode(err, "EEXIST")) throw toError(err);
			return false;
		}
		try {
			fs.writeFileSync(fd, `${process.pid}:${Date.now()}\n`);
		} catch (err) {
			try {
				fs.closeSync(fd);
			} catch {}
			try {
				fs.unlinkSync(lockPath);
			} catch {}
			throw toError(err);
		}
		// Verify the created lock still names our descriptor in case another process unlinked it.
		try {
			const held = fs.fstatSync(fd, { bigint: true });
			const named = statPathByHandle(lockPath);
			return named !== undefined && held.ino === named.ino && held.dev === named.dev;
		} catch {
			return false;
		} finally {
			try {
				fs.closeSync(fd);
			} catch {}
		}
	}

	// Only steal contentless locks after the wait window so an active holder mid-write is preserved.
	#stealStalePublishLock(lockPath: string): boolean {
		let content: string;
		try {
			content = fs.readFileSync(lockPath, "utf8");
		} catch (err) {
			return isEnoent(err);
		}
		const match = /^(\d+):(\d+)\s*$/.exec(content);
		const pid = match ? Number.parseInt(match[1], 10) : undefined;
		if (pid !== undefined && Number.isSafeInteger(pid) && pid > 0) {
			if (isPidAlive(pid)) return false;
		} else {
			try {
				if (Date.now() - fs.statSync(lockPath).mtimeMs <= SESSION_PUBLISH_LOCK_WAIT_MS) return false;
			} catch {
				return true;
			}
		}
		try {
			if (fs.readFileSync(lockPath, "utf8") !== content) return false;
			fs.unlinkSync(lockPath);
			return true;
		} catch (err) {
			return isEnoent(err);
		}
	}

	#commitStaged(tempPath: string, target: string, options: WriteTextAtomicOptions | undefined): void {
		if (options?.commitGuard && !options.commitGuard()) {
			this.#discardTemp(tempPath, target);
			return;
		}
		try {
			this.#withPublishLock(target, () => {
				this.#assertExpectedSize(target, options?.expectedSize);
				try {
					this.renameSync(tempPath, target);
				} catch (err) {
					if (!hasFsCode(err, "EPERM")) throw toError(err);
					this.#replaceAfterEpermSync(tempPath, target, err, options?.commitGuard);
				}
			});
		} catch (err) {
			this.#discardTemp(tempPath, target);
			throw toError(err);
		}
	}

	#publishSync(
		fpath: string,
		stage: (tempPath: string) => void,
		options: SessionStorageWriteOptions | undefined,
	): void {
		const target = sessionPublishTarget(fpath);
		this.ensureDirSync(path.dirname(target));
		this.#assertExpectedSize(target, options?.expectedSize);
		const tempPath = sessionStagingPath(target);
		try {
			stage(tempPath);
		} catch (err) {
			this.#discardTemp(tempPath, target);
			throw toError(err);
		}
		this.#commitStaged(tempPath, target, options);
	}

	async #publishAtomic(
		fpath: string,
		stage: (tempPath: string) => Promise<void>,
		options: WriteTextAtomicOptions | undefined,
	): Promise<void> {
		const target = sessionPublishTarget(fpath);
		await fsp.mkdir(path.dirname(target), { recursive: true });
		if (options?.commitGuard && !options.commitGuard()) return;
		this.#assertExpectedSize(target, options?.expectedSize);
		const tempPath = sessionStagingPath(target);
		try {
			await stage(tempPath);
		} catch (err) {
			this.#discardTemp(tempPath, target);
			throw toError(err);
		}
		// Keep commitGuard check and renameSync synchronous with no intervening await.
		this.#commitStaged(tempPath, target, options);
	}

	ensureDirSync(dir: string): void {
		if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
	}

	existsSync(fpath: string): boolean {
		return fs.existsSync(fpath);
	}

	writeTextSync(fpath: string, content: string, options?: SessionStorageWriteOptions): void {
		this.#publishSync(fpath, tempPath => fs.writeFileSync(tempPath, content), options);
	}

	writeLinesSync(fpath: string, lines: readonly string[], options?: SessionStorageWriteOptions): void {
		if (this.writeTextSync !== FileSessionStorage.prototype.writeTextSync) {
			this.writeTextSync(fpath, lines.join(""), options);
			return;
		}
		this.#publishSync(fpath, tempPath => writeLinesToFileSync(tempPath, lines), options);
	}

	async updateSessionTitle(fpath: string, update: SessionTitleUpdate): Promise<void> {
		const fd = fs.openSync(fpath, "r+");
		try {
			const buf = Buffer.from(serializeTitleSlot(update), "utf8");
			for (let offset = 0; offset < buf.length;) {
				const written = fs.writeSync(fd, buf, offset, buf.length - offset, offset);
				if (written === 0) throw new Error("Short write");
				offset += written;
			}
		} catch (err) {
			throw toError(err);
		} finally {
			fs.closeSync(fd);
		}
	}

	statSync(fpath: string): SessionStorageStat {
		const s = fs.statSync(fpath);
		return { size: s.size, mtimeMs: s.mtimeMs, mtime: s.mtime };
	}

	listFilesSync(dir: string, pattern: string): string[] {
		try {
			return Array.from(new Bun.Glob(pattern).scanSync({ cwd: dir, followSymlinks: true })).map(name =>
				path.join(dir, name),
			);
		} catch {
			return [];
		}
	}

	async exists(fpath: string): Promise<boolean> {
		try {
			await fsp.access(fpath);
			return true;
		} catch (err) {
			if (isEnoent(err)) return false;
			throw err;
		}
	}

	readText(fpath: string): Promise<string> {
		return Bun.file(fpath).text();
	}

	readTextSync(fpath: string): string {
		return fs.readFileSync(fpath, "utf8");
	}

	readTextSlices(fpath: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]> {
		return peekFileEnds(fpath, prefixBytes, suffixBytes, (head, tail) => [
			utf8Decoder.decode(head),
			utf8Decoder.decode(tail),
		]);
	}

	async scanLines(fpath: string, visit: (line: string) => boolean): Promise<void> {
		const fh = await fsp.open(fpath, "r");
		try {
			for await (const line of fh.readLines()) if (visit(line)) return;
		} finally {
			await fh.close();
		}
	}

	async writeText(fpath: string, content: string): Promise<void> {
		await Bun.write(fpath, content, { createPath: true });
	}

	writeTextAtomic(fpath: string, content: string, options?: WriteTextAtomicOptions): Promise<void> {
		return this.#publishAtomic(fpath, tempPath => fsp.writeFile(tempPath, content), options);
	}

	writeLinesAtomic(fpath: string, lines: readonly string[], options?: WriteTextAtomicOptions): Promise<void> {
		if (this.writeTextAtomic !== FileSessionStorage.prototype.writeTextAtomic) {
			return this.writeTextAtomic(fpath, lines.join(""), options);
		}
		return this.#publishAtomic(fpath, tempPath => writeLinesToFile(tempPath, lines), options);
	}

	renameSync(source: string, target: string): void {
		fs.renameSync(source, target);
	}

	#discardTemp(tempPath: string, targetPath: string): void {
		try {
			fs.unlinkSync(tempPath);
		} catch (err) {
			if (!isEnoent(err))
				logger.warn("Failed to remove session rewrite temp file", {
					sessionFile: targetPath,
					tempPath,
					error: toError(err).message,
				});
		}
	}

	// Windows can return EPERM on rename over an open target; move the target aside to a
	// recoverable `.bak`, rename temp in, and roll back if commitGuard fails mid-swap.
	#replaceAfterEpermSync(
		tempPath: string,
		targetPath: string,
		renameError: unknown,
		commitGuard?: () => boolean,
	): void {
		const backupPath = path.join(path.dirname(targetPath), `${path.basename(targetPath)}.${Snowflake.next()}.bak`);
		try {
			this.renameSync(targetPath, backupPath);
		} catch (moveErr) {
			if (!isEnoent(moveErr)) throw toError(renameError);
			if (commitGuard && !commitGuard()) {
				this.#discardTemp(tempPath, targetPath);
				return;
			}
			this.renameSync(tempPath, targetPath);
			return;
		}
		if (commitGuard && !commitGuard()) {
			try {
				this.renameSync(backupPath, targetPath);
			} catch (err) {
				logger.warn("Failed to restore backup after commitGuard rejection", {
					sessionFile: targetPath,
					backupPath,
					error: toError(err).message,
				});
			}
			this.#discardTemp(tempPath, targetPath);
			return;
		}
		try {
			this.renameSync(tempPath, targetPath);
		} catch (replaceErr) {
			try {
				this.renameSync(backupPath, targetPath);
			} catch (rollbackErr) {
				throw new Error(
					`Failed to replace session file after EPERM (original: ${toError(renameError).message}; retry: ${toError(replaceErr).message}; rollback: ${toError(rollbackErr).message})`,
					{ cause: toError(renameError) },
				);
			}
			throw toError(replaceErr);
		}
		try {
			fs.unlinkSync(backupPath);
		} catch (err) {
			if (!isEnoent(err))
				logger.warn("Failed to remove session rewrite backup", {
					sessionFile: targetPath,
					backupPath,
					error: toError(err).message,
				});
		}
	}

	async rename(fpath: string, nextPath: string): Promise<void> {
		try {
			await fsp.rename(fpath, nextPath);
		} catch (err) {
			throw toError(err);
		}
	}

	unlink(fpath: string): Promise<void> {
		return fsp.unlink(fpath);
	}

	drain(): Promise<void> {
		return Promise.resolve();
	}

	openWriter(fpath: string, options?: { flags?: "a" | "w"; onError?: (err: Error) => void }): SessionStorageWriter {
		const lockPath = this.#publishLockPath(fpath);
		return new FileSessionStorageWriter(fpath, {
			...options,
			publishLock: (append, landed) => this.#withAppendLock(fpath, lockPath, `${lockPath}.os`, append, landed),
		});
	}

	withSessionFileLockSync<T>(sessionPath: string, operation: () => T): T {
		return withFileLockSync(sessionPath, operation);
	}

	replaceSessionFileSync(fpath: string, replacement: string, unchanged: () => boolean): boolean {
		let replaced = false;
		this.#withPublishLock(fpath, () => {
			if (!unchanged()) return;
			this.renameSync(replacement, fpath);
			replaced = true;
		});
		return replaced;
	}

	// Take the cross-process project-move lock only while registering a new draft so a
	// directory move cannot race an unmaterialized session's creation; kernel file locks
	// automatically drop claims if the owning process crashes.
	claimSession(
		sessionId: string,
		sessionPath: string,
		options?: { draftCwd?: string; draftDirectories?: readonly string[] },
	): (() => void) | null {
		const onDisk = readSessionHeaderIdSync(sessionPath);
		if (onDisk !== undefined && onDisk !== sessionId) return null;
		let held = sessionLeases.get(sessionId);
		if (!held) {
			const draftCwd = onDisk === undefined ? options?.draftCwd : undefined;
			let moveLock: FileLockHandle | undefined;
			if (draftCwd !== undefined) {
				try {
					moveLock = acquireFileLockSync(projectMoveLockPath(), { retries: 40, retryDelayMs: 25 });
				} catch {
					throw new Error("Cannot start an OMP session during a project move; retry shortly");
				}
			}
			let lease: FileLockHandle | null;
			let draftMarker: string | undefined;
			try {
				lease = tryAcquireSessionLease(sessionId);
				if (lease && draftCwd !== undefined) {
					const marker = `${sessionLeasePath(sessionId, true)}${DRAFT_MARKER_SUFFIX}`;
					fs.mkdirSync(path.dirname(marker), { recursive: true, mode: 0o700 });
					try {
						fs.writeFileSync(
							marker,
							JSON.stringify({ id: sessionId, cwd: draftCwd, directories: options?.draftDirectories }),
							{ mode: 0o600 },
						);
					} catch (error) {
						lease.release();
						throw error;
					}
					draftMarker = marker;
				}
			} catch (err) {
				logger.debug("Session ownership lease unavailable", { sessionId, error: toError(err).message });
				if (draftCwd !== undefined) throw err;
				return () => {};
			} finally {
				moveLock?.release();
			}
			if (!lease) return null;
			held = { lease, holders: 0, draftMarker };
			sessionLeases.set(sessionId, held);
		}
		const claim = held;
		claim.holders++;
		let released = false;
		return () => {
			if (released) return;
			released = true;
			if (--claim.holders > 0) return;
			sessionLeases.delete(sessionId);
			try {
				if (claim.draftMarker) fs.rmSync(claim.draftMarker, { force: true });
			} catch (error) {
				logger.debug("Could not remove session draft marker", { sessionId, error: toError(error).message });
			} finally {
				claim.lease.release();
			}
		};
	}

	isSessionOwnedElsewhere(sessionPath: string): boolean {
		// Purge history/stats only after unlink succeeds (or confirmed already absent) so a
		// failed unlink never deletes rows for a session still on disk.
		const sessionId = readSessionHeaderIdSync(sessionPath);
		return sessionId !== undefined && !sessionLeases.has(sessionId) && isSessionLeaseHeld(sessionId) === true;
	}

	deleteSessionWithArtifactsIf(sessionPath: string, shouldDelete: (content: string) => boolean): Promise<boolean> {
		return Promise.resolve(
			this.withSessionFileLockSync(sessionPath, () => {
				if (!shouldDelete(fs.readFileSync(sessionPath, "utf8"))) return false;
				fs.unlinkSync(sessionPath);
				const artifactsDir = sessionPath.slice(0, -6);
				try {
					fs.rmSync(artifactsDir, { recursive: true, force: true });
				} catch (err) {
					const error = toError(err);
					throw new Error(
						`Session file deleted but failed to remove artifacts directory ${artifactsDir}: ${error.message}`,
						{ cause: error },
					);
				}
				return true;
			}),
		);
	}

	async deleteSessionWithArtifacts(
		sessionPath: string,
		options?: { historyDbPath?: string; statsDbPath?: string },
	): Promise<void> {
		// Purge history/stats only after unlink succeeds (or confirmed already absent) so a
		// failed unlink never deletes rows for a session still on disk.
		const sessionId = readSessionHeaderIdSync(sessionPath);
		let alreadyGone: unknown;
		try {
			await this.unlink(sessionPath);
		} catch (err) {
			if (!isEnoent(err)) throw err;
			alreadyGone = err;
		}
		purgeDeletedSessionRows(sessionPath, { ...options, sessionId });
		if (alreadyGone) throw alreadyGone;
		const artifactsDir = sessionPath.slice(0, -6);
		try {
			await fsp.rm(artifactsDir, { recursive: true, force: true });
		} catch (err) {
			const error = toError(err);
			throw new Error(
				`Session file deleted but failed to remove artifacts directory ${artifactsDir}: ${error.message}`,
				{ cause: error },
			);
		}
		// Remove stale EPERM backup files so picker scans never resurrect deleted sessions (#11499).
		const base = path.basename(sessionPath);
		for (const bak of this.listFilesSync(path.dirname(sessionPath), "*.bak")) {
			if (!path.basename(bak).startsWith(`${base}.`)) continue;
			try {
				await fsp.unlink(bak);
			} catch (err) {
				logger.warn("Failed to remove stale session backup during delete", {
					path: bak,
					error: toError(err).message,
				});
			}
		}
	}
}

export function directChildKeyName(resolvedDir: string, key: string): string | undefined {
	const name = path.basename(key);
	if (!name || name.includes("/") || name.includes("\\")) return undefined;
	return path.resolve(path.dirname(key)) === resolvedDir ? name : undefined;
}

interface MemoryFileEntry {
	chunks: string[];
	cumulativeBytes: number[];
	size: number;
	mtimeMs: number;
}

function createMemoryEntry(content: string, mtimeMs: number): MemoryFileEntry {
	const size = Buffer.byteLength(content, "utf8");
	return { chunks: size === 0 ? [] : [content], cumulativeBytes: size === 0 ? [] : [size], size, mtimeMs };
}

function materializeMemoryEntry(entry: MemoryFileEntry): string {
	if (entry.chunks.length <= 1) return entry.chunks[0] ?? "";
	const content = entry.chunks.join("");
	entry.chunks = [content];
	entry.cumulativeBytes = [entry.size];
	return content;
}

function sliceMemoryEntry(entry: MemoryFileEntry, maxBytes: number, fromTail: boolean): string {
	const limit = maxBytes > 0 && entry.size > 0 ? Math.min(Math.trunc(maxBytes), entry.size) : 0;
	if (limit === 0) return "";
	if (limit >= entry.size) return materializeMemoryEntry(entry);
	const target = fromTail ? entry.size - limit : limit;
	const cum = entry.cumulativeBytes;
	let lo = 0;
	let hi = cum.length;
	while (lo < hi) {
		const mid = (lo + hi) >>> 1;
		if (fromTail ? cum[mid] <= target : cum[mid] < target) lo = mid + 1;
		else hi = mid;
	}
	const chunkStart = lo === 0 ? 0 : cum[lo - 1];
	const chunkSize = cum[lo] - chunkStart;
	const chunk = entry.chunks[lo];
	const sliceBytes = (start: number, end: number) =>
		start >= end
			? ""
			: start === 0 && end === chunkSize
				? chunk
				: chunk.length === chunkSize
					? chunk.slice(start, end)
					: utf8Decoder.decode(Buffer.from(chunk, "utf8").subarray(start, end));
	if (fromTail) {
		const offset = target - chunkStart;
		const head = offset === 0 ? chunk : sliceBytes(offset, chunkSize);
		return head + entry.chunks.slice(lo + 1).join("");
	}
	if (cum[lo] === limit) return entry.chunks.slice(0, lo + 1).join("");
	return entry.chunks.slice(0, lo).join("") + sliceBytes(0, limit - chunkStart);
}

function memoryNotFound(fpath: string): FsError {
	return Object.assign(new Error(`File not found: ${fpath}`), { code: "ENOENT" });
}

class MemorySessionStorageWriter implements SessionStorageWriter {
	#storage: MemorySessionStorage;
	#path: string;
	#closed = false;
	#error: Error | undefined;
	#onError: ((err: Error) => void) | undefined;

	constructor(
		storage: MemorySessionStorage,
		fpath: string,
		options?: { flags?: "a" | "w"; onError?: (err: Error) => void },
	) {
		this.#storage = storage;
		this.#path = fpath;
		this.#onError = options?.onError;
		if ((options?.flags ?? "a") === "w") this.#storage.writeTextSync(fpath, "");
	}

	appendSync(line: string): void {
		if (this.#closed) throw new Error("Writer closed");
		if (this.#error) throw this.#error;
		try {
			this.#storage.appendSync(this.#path, line);
		} catch (err) {
			const error = toError(err);
			if (!this.#error) this.#error = error;
			this.#onError?.(error);
			throw error;
		}
	}

	async append(line: string): Promise<void> {
		this.appendSync(line);
	}

	async flush(): Promise<void> {
		if (this.#error) throw this.#error;
	}

	flushSync(): void {
		if (this.#error) throw this.#error;
	}

	isOpen(): boolean {
		return !this.#closed;
	}

	async close(): Promise<void> {
		this.#closed = true;
	}

	getError(): Error | undefined {
		return this.#error;
	}
}

export class MemorySessionStorage implements SessionStorage {
	// Cumulative UTF-8 byte offsets let prefix/suffix reads binary-search only the
	// requested slice while keeping appends O(1) and full reads memoized.
	#files = new Map<string, MemoryFileEntry>();

	#require(fpath: string): MemoryFileEntry {
		const entry = this.#files.get(fpath);
		if (!entry) throw memoryNotFound(fpath);
		return entry;
	}

	ensureDirSync(_dir: string): void {}

	existsSync(fpath: string): boolean {
		return this.#files.has(fpath);
	}

	writeTextSync(fpath: string, content: string, options?: SessionStorageWriteOptions): void {
		const actual = this.#files.get(fpath)?.size ?? null;
		if (options?.expectedSize !== undefined && actual !== options.expectedSize) {
			throw new SessionWriteConflictError(fpath, options.expectedSize, actual);
		}
		this.#files.set(fpath, createMemoryEntry(content, Date.now()));
	}

	async updateSessionTitle(fpath: string, update: SessionTitleUpdate): Promise<void> {
		const entry = this.#require(fpath);
		this.#files.set(
			fpath,
			createMemoryEntry(overlayTitleSlotContent(materializeMemoryEntry(entry), update), Date.now()),
		);
	}

	appendSync(fpath: string, chunk: string): void {
		const mtimeMs = Date.now();
		let entry = this.#files.get(fpath);
		if (!entry) {
			entry = createMemoryEntry("", mtimeMs);
			this.#files.set(fpath, entry);
		}
		const size = Buffer.byteLength(chunk, "utf8");
		if (size > 0) {
			entry.size += size;
			entry.chunks.push(chunk);
			entry.cumulativeBytes.push(entry.size);
		}
		entry.mtimeMs = mtimeMs;
	}

	statSync(fpath: string): SessionStorageStat {
		const e = this.#require(fpath);
		return { size: e.size, mtimeMs: e.mtimeMs, mtime: new Date(e.mtimeMs) };
	}

	listFilesSync(dir: string, pattern: string): string[] {
		const resolvedDir = path.resolve(dir);
		const out: string[] = [];
		for (const key of this.#files.keys()) {
			const name = directChildKeyName(resolvedDir, key);
			if (
				name !== undefined &&
				(pattern === "*" || (pattern.startsWith("*.") ? name.endsWith(pattern.slice(1)) : name === pattern))
			) {
				out.push(key);
			}
		}
		return out;
	}

	exists(fpath: string): Promise<boolean> {
		return Promise.resolve(this.#files.has(fpath));
	}

	readText(fpath: string): Promise<string> {
		const entry = this.#files.get(fpath);
		return entry ? Promise.resolve(materializeMemoryEntry(entry)) : Promise.reject(memoryNotFound(fpath));
	}

	readTextSync(fpath: string): string {
		return materializeMemoryEntry(this.#require(fpath));
	}

	readTextSlices(fpath: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]> {
		const entry = this.#files.get(fpath);
		return entry
			? Promise.resolve([sliceMemoryEntry(entry, prefixBytes, false), sliceMemoryEntry(entry, suffixBytes, true)])
			: Promise.reject(memoryNotFound(fpath));
	}

	async scanLines(fpath: string, visit: (line: string) => boolean): Promise<void> {
		for (const line of materializeMemoryEntry(this.#require(fpath)).split("\n")) {
			if (visit(line)) return;
		}
	}

	writeText(fpath: string, content: string): Promise<void> {
		this.writeTextSync(fpath, content);
		return Promise.resolve();
	}

	writeTextAtomic(fpath: string, content: string, options?: WriteTextAtomicOptions): Promise<void> {
		if (!options?.commitGuard || options.commitGuard())
			this.writeTextSync(fpath, content, { expectedSize: options?.expectedSize });
		return Promise.resolve();
	}

	rename(fpath: string, nextPath: string): Promise<void> {
		const entry = this.#files.get(fpath);
		if (!entry) return Promise.reject(memoryNotFound(fpath));
		this.#files.set(nextPath, entry);
		this.#files.delete(fpath);
		return Promise.resolve();
	}

	unlink(fpath: string): Promise<void> {
		this.#files.delete(fpath);
		return Promise.resolve();
	}

	deleteSessionWithArtifacts(
		_sessionPath: string,
		_options?: { historyDbPath?: string; statsDbPath?: string },
	): Promise<void> {
		return Promise.resolve();
	}

	drain(): Promise<void> {
		return Promise.resolve();
	}

	openWriter(fpath: string, options?: { flags?: "a" | "w"; onError?: (err: Error) => void }): SessionStorageWriter {
		return new MemorySessionStorageWriter(this, fpath, options);
	}
}
