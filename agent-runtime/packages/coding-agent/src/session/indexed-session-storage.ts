import * as path from "node:path";
import { toError } from "@lina-agent-runtime/utils";
import { purgeDeletedSessionRows } from "./session-db-purge";
import {
	directChildKeyName,
	SessionWriteConflictError,
	type SessionStorage,
	type SessionStorageStat,
	type SessionStorageWriter,
	type SessionStorageWriteOptions,
	type WriteTextAtomicOptions,
} from "./session-storage";
import { enoent } from "./session-storage-errors";
import {
	overlayTitleSlotContent,
	overlayTitleSlotPrefix,
	parseTitleSlotFromContent,
	type SessionTitleUpdate,
	titleUpdateFromSlot,
} from "./session-title-slot";

export interface SessionStorageIndexEntry {
	path: string;
	size: number;
	mtimeMs: number;
	title?: string;
	titleSource?: SessionTitleUpdate["source"];
	titleUpdatedAt?: string;
}

export interface SessionStorageBackend {
	init(): Promise<void>;
	loadIndex(): Promise<Iterable<SessionStorageIndexEntry>>;
	readFull(path: string): Promise<string | null>;
	readSlices(path: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]>;
	writeFull(
		path: string,
		content: string,
		mtimeMs: number,
		title?: SessionTitleUpdate,
		expectedSize?: number | null,
	): Promise<void>;
	append(path: string, line: string, mtimeMs: number): Promise<void>;
	updateSessionTitle(path: string, title: SessionTitleUpdate, mtimeMs: number): Promise<void>;
	truncate(path: string, mtimeMs: number): Promise<void>;
	remove(paths: string[]): Promise<void>;
	move(src: string, dst: string, mtimeMs: number): Promise<void>;
}

interface IndexEntry {
	size: number;
	mtimeMs: number;
	title?: string;
	titleSource?: SessionTitleUpdate["source"];
	titleUpdatedAt?: string;
	/** Restored after a failed removal: content may be partially deleted until next full write. */
	unconfirmed?: true;
}

interface IndexAppend {
	mtimeMs: number;
	previous: IndexEntry | undefined;
	removal?: true;
}

const RESOLVED = Promise.resolve();

export function normalizeTitleSource(value: unknown): SessionTitleUpdate["source"] | undefined {
	return value === "auto" || value === "user" ? value : undefined;
}

function byteLength(text: string): number {
	return Buffer.byteLength(text, "utf8");
}

function matchesGlob(name: string, pattern: string): boolean {
	return pattern === "*" || (pattern.startsWith("*.") ? name.endsWith(pattern.slice(1)) : name === pattern);
}

function titleUpdateForIndex(entry: IndexEntry): SessionTitleUpdate | undefined {
	return entry.titleUpdatedAt
		? { title: entry.title, source: entry.titleSource, updatedAt: entry.titleUpdatedAt }
		: undefined;
}

export class IndexedSessionStorage implements SessionStorage {
	readonly defersSyncPublish = true;
	readonly #backend: SessionStorageBackend;
	readonly #index = new Map<string, IndexEntry>();
	readonly #writers = new Set<IndexedSessionStorageWriter>();
	readonly #pathTails = new Map<string, Promise<void>>();
	readonly #pathPending = new Map<string, Promise<void>>();
	readonly #drainPending = new Set<Promise<void>>();
	// Per-path optimistic frames oldest first; failures rebase subsequent frames onto
	// the last durable entry so recovery rewrites never inherit a dead CAS token (rJDg).
	readonly #pendingFrames = new Map<string, IndexAppend[]>();
	#nextMtimeMs = 0;
	#firstDrainError: Error | undefined;

	constructor(backend: SessionStorageBackend) {
		this.#backend = backend;
	}

	#assertExpectedSize(fpath: string, expectedSize: number | null | undefined): void {
		if (expectedSize === undefined) return;
		const actualSize = this.#index.get(fpath)?.size ?? null;
		if (actualSize !== expectedSize) throw new SessionWriteConflictError(fpath, expectedSize, actualSize);
	}

	async initialize(): Promise<void> {
		await this.#backend.init();
		await this.refresh();
	}

	async refresh(): Promise<void> {
		await this.drain();
		const rows = await this.#backend.loadIndex();
		this.#index.clear();
		for (const row of rows) {
			const title = row.titleUpdatedAt
				? { title: row.title, source: row.titleSource, updatedAt: row.titleUpdatedAt }
				: null;
			this.#setIndex(row.path, row.size, row.mtimeMs, title);
		}
	}

	async drain(): Promise<void> {
		// Quiesce both drain-tracked publishes and atomic writes (`trackDrain: false`).
		while (this.#drainPending.size > 0 || this.#pathPending.size > 0) {
			await Promise.allSettled([...this.#drainPending, ...this.#pathPending.values()]);
		}
		const error = this.#firstDrainError;
		this.#firstDrainError = undefined;
		if (error) throw error;
	}

	ensureDirSync(_dir: string): void {}

	existsSync(fpath: string): boolean {
		return this.#index.has(fpath);
	}

	existsConfirmedSync(fpath: string): boolean {
		const frames = this.#pendingFrames.get(fpath);
		if (!frames) {
			const entry = this.#index.get(fpath);
			return entry !== undefined && !entry.unconfirmed;
		}
		if (frames.some(frame => frame.removal)) return false;
		const confirmed = frames[0]?.previous;
		return confirmed !== undefined && !confirmed.unconfirmed;
	}

	confirmWrites(fpath: string): Promise<void> {
		return this.#awaitPath(fpath);
	}

	writeTextSync(fpath: string, content: string, options?: SessionStorageWriteOptions): void {
		this.#assertExpectedSize(fpath, options?.expectedSize);
		const { mtimeMs, title } = this.#indexWrite(fpath, content);
		const write = this.#enqueuePaths(
			[fpath],
			() => this.#backend.writeFull(fpath, content, mtimeMs, title, options?.expectedSize),
			{ trackDrain: true },
		);
		this.#trackFrame(fpath, mtimeMs, write);
	}

	async updateSessionTitle(fpath: string, title: SessionTitleUpdate): Promise<void> {
		await this.#awaitPath(fpath);
		const previous = this.#index.get(fpath);
		if (!previous) throw enoent(fpath);
		const mtimeMs = this.#allocMtimeMs();
		this.#index.set(fpath, {
			...previous,
			title: title.title,
			titleSource: title.source,
			titleUpdatedAt: title.updatedAt,
			mtimeMs,
		});
		this.#pushFrame(fpath, { mtimeMs, previous });
		const pending = this.#enqueuePaths([fpath], () => this.#backend.updateSessionTitle(fpath, title, mtimeMs), {
			trackDrain: false,
		});
		this.#trackFrame(fpath, mtimeMs, pending);
		try {
			await pending;
		} catch (err) {
			throw toError(err);
		}
	}

	statSync(fpath: string): SessionStorageStat {
		const entry = this.#index.get(fpath);
		if (!entry) throw enoent(fpath);
		return { size: entry.size, mtimeMs: entry.mtimeMs, mtime: new Date(entry.mtimeMs) };
	}

	listFilesSync(dir: string, pattern: string): string[] {
		const resolvedDir = path.resolve(dir);
		const out: string[] = [];
		for (const key of this.#index.keys()) {
			const name = directChildKeyName(resolvedDir, key);
			if (name !== undefined && matchesGlob(name, pattern)) out.push(key);
		}
		return out;
	}

	exists(fpath: string): Promise<boolean> {
		return Promise.resolve(this.existsSync(fpath));
	}

	async readText(fpath: string): Promise<string> {
		const entry = this.#index.get(fpath);
		if (!entry) throw enoent(fpath);
		await this.#awaitPath(fpath);
		const content = await this.#backend.readFull(fpath);
		if (content === null) throw enoent(fpath);
		const title = titleUpdateForIndex(entry);
		return title ? overlayTitleSlotContent(content, title) : content;
	}

	async readTextSlices(fpath: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]> {
		const entry = this.#index.get(fpath);
		if (!entry) throw enoent(fpath);
		const prefixLimit = prefixBytes > 0 ? Math.trunc(prefixBytes) : 0;
		const suffixLimit = suffixBytes > 0 ? Math.trunc(suffixBytes) : 0;
		if (prefixLimit === 0 && suffixLimit === 0) return ["", ""];
		await this.#awaitPath(fpath);
		const [prefix, suffix] = await this.#backend.readSlices(fpath, prefixLimit, suffixLimit);
		const title = titleUpdateForIndex(entry);
		return [title ? overlayTitleSlotPrefix(prefix, prefixLimit, title) : prefix, suffix];
	}

	async scanLines(fpath: string, visit: (line: string) => boolean): Promise<void> {
		for (const line of (await this.readText(fpath)).split("\n")) {
			if (visit(line)) return;
		}
	}

	async writeText(fpath: string, content: string): Promise<void> {
		await this.#awaitPath(fpath);
		const { mtimeMs, title } = this.#indexWrite(fpath, content);
		const pending = this.#enqueuePaths([fpath], () => this.#backend.writeFull(fpath, content, mtimeMs, title), {
			trackDrain: false,
		});
		this.#trackFrame(fpath, mtimeMs, pending);
		await pending;
	}

	async writeTextAtomic(fpath: string, content: string, options?: WriteTextAtomicOptions): Promise<void> {
		const commitGuard = options?.commitGuard;
		if (commitGuard && !commitGuard()) return;
		await this.#awaitPath(fpath);
		if (commitGuard && !commitGuard()) return;
		this.#assertExpectedSize(fpath, options?.expectedSize);
		const { previous, mtimeMs, title } = this.#indexWrite(fpath, content);
		try {
			await this.#enqueuePaths(
				[fpath],
				async () => {
					// Re-check commitGuard after `#awaitPath` yields in case a concurrent sync flush bumped epoch.
					if (commitGuard && !commitGuard()) {
						if (this.#index.get(fpath)?.mtimeMs === mtimeMs) this.#restoreIndex(fpath, previous);
						const dropped = this.#dropFrame(fpath, mtimeMs);
						if (dropped?.next) dropped.next.previous = dropped.frame.previous;
						return;
					}
					await this.#backend.writeFull(fpath, content, mtimeMs, title, options?.expectedSize);
				},
				{ trackDrain: false },
			);
			this.#dropFrame(fpath, mtimeMs);
		} catch (err) {
			const error = toError(err);
			// Verify backend readback before rolling back in case the write actually landed.
			try {
				if ((await this.#backend.readFull(fpath)) === content) {
					this.#dropFrame(fpath, mtimeMs);
					return;
				}
			} catch {}
			this.#failFrame(fpath, mtimeMs);
			throw error;
		}
	}

	async rename(src: string, dst: string): Promise<void> {
		await this.#awaitPath(src);
		await this.#awaitPath(dst);
		const entry = this.#index.get(src);
		if (!entry) throw enoent(src);
		if (src === dst) {
			await this.#enqueuePaths([src], () => this.#backend.move(src, dst, entry.mtimeMs), { trackDrain: false });
			return;
		}
		const dstPrevious = this.#index.get(dst);
		this.#index.delete(src);
		this.#index.set(dst, { ...entry });
		this.#pushFrame(src, { mtimeMs: entry.mtimeMs, previous: entry, removal: true });
		this.#pushFrame(dst, { mtimeMs: entry.mtimeMs, previous: dstPrevious });
		try {
			await this.#enqueuePaths([src, dst], () => this.#backend.move(src, dst, entry.mtimeMs), { trackDrain: false });
			this.#dropFrame(src, entry.mtimeMs);
			this.#dropFrame(dst, entry.mtimeMs);
		} catch (err) {
			this.#failFrame(src, entry.mtimeMs);
			this.#failFrame(dst, entry.mtimeMs);
			throw toError(err);
		}
	}

	async unlink(fpath: string): Promise<void> {
		await this.#awaitPath(fpath);
		const previous = this.#index.get(fpath);
		if (!previous) throw enoent(fpath);
		this.#index.delete(fpath);
		this.#pushFrame(fpath, { mtimeMs: previous.mtimeMs, previous, removal: true });
		try {
			await this.#enqueuePaths([fpath], () => this.#backend.remove([fpath]), { trackDrain: false });
			this.#dropFrame(fpath, previous.mtimeMs);
		} catch (err) {
			this.#failFrame(fpath, previous.mtimeMs);
			throw toError(err);
		}
	}

	async deleteSessionWithArtifacts(
		sessionPath: string,
		options?: { historyDbPath?: string; statsDbPath?: string },
	): Promise<void> {
		await this.#awaitPath(sessionPath);
		const sessionEntry = this.#index.get(sessionPath);
		if (!sessionEntry) throw enoent(sessionPath);
		// Capture the transcript before removal so history/stats rows are purged only after
		// backend removal succeeds; a failed delete must not drop rows for a live session.
		let content: string | undefined;
		try {
			content = await this.readText(sessionPath);
		} catch {}
		const artifactsDir = sessionPath.slice(0, -6);
		const prefix = artifactsDir.endsWith("/") ? artifactsDir : `${artifactsDir}/`;
		const paths = [sessionPath];
		for (const key of this.#index.keys()) {
			if (key.startsWith(prefix)) paths.push(key);
		}
		for (const p of paths) await this.#awaitPath(p);
		const previous = new Map<string, IndexEntry>();
		for (const p of paths) {
			const entry = this.#index.get(p);
			if (entry) previous.set(p, entry);
			this.#index.delete(p);
		}
		for (const [p, entry] of previous) {
			this.#pushFrame(p, { mtimeMs: sessionEntry.mtimeMs, previous: entry, removal: true });
		}
		try {
			await this.#enqueuePaths(paths, () => this.#backend.remove(paths), { trackDrain: false });
			for (const [p] of previous) this.#dropFrame(p, sessionEntry.mtimeMs);
		} catch (err) {
			for (const [p] of previous) this.#failFrame(p, sessionEntry.mtimeMs);
			throw toError(err);
		}
		try {
			purgeDeletedSessionRows(sessionPath, {
				content,
				historyDbPath: options?.historyDbPath,
				statsDbPath: options?.statsDbPath,
			});
		} catch {}
	}

	openWriter(fpath: string, options?: { flags?: "a" | "w"; onError?: (err: Error) => void }): SessionStorageWriter {
		const writer = new IndexedSessionStorageWriter(this, fpath, options);
		this.#writers.add(writer);
		return writer;
	}

	_writerClosed(writer: IndexedSessionStorageWriter): void {
		this.#writers.delete(writer);
	}

	_truncateForWriter(fpath: string): number {
		const mtimeMs = this.#allocMtimeMs();
		this.#pushFrame(fpath, { mtimeMs, previous: this.#index.get(fpath) });
		this.#setIndex(fpath, 0, mtimeMs, null);
		return mtimeMs;
	}

	_queueTruncate(fpath: string, mtimeMs: number, getError?: () => Error | undefined): Promise<void> {
		const tracked = this.#enqueuePaths(
			[fpath],
			async () => {
				const error = getError?.();
				if (error) throw error;
				await this.#backend.truncate(fpath, mtimeMs);
			},
			{ trackDrain: true },
		);
		this.#trackFrame(fpath, mtimeMs, tracked);
		return tracked;
	}

	_appendForWriter(fpath: string, line: string): IndexAppend {
		const mtimeMs = this.#allocMtimeMs();
		const previous = this.#index.get(fpath);
		this.#setIndex(fpath, (previous?.size ?? 0) + byteLength(line), mtimeMs);
		return { mtimeMs, previous };
	}

	_queueAppend(fpath: string, line: string, append: IndexAppend, getError?: () => Error | undefined): Promise<void> {
		this.#pushFrame(fpath, append);
		const tracked = this.#enqueuePaths(
			[fpath],
			async () => {
				const error = getError?.();
				if (error) throw error;
				await this.#backend.append(fpath, line, append.mtimeMs);
			},
			{ trackDrain: true, abortOnPredecessorFailure: true },
		);
		this.#trackFrame(fpath, append.mtimeMs, tracked);
		return tracked;
	}

	#restoreIndex(fpath: string, entry: IndexEntry | undefined): void {
		if (entry) this.#index.set(fpath, entry);
		else this.#index.delete(fpath);
	}

	#setIndex(
		fpath: string,
		size: number,
		mtimeMs: number,
		title: SessionTitleUpdate | null | undefined = undefined,
	): void {
		const current = title === undefined ? this.#index.get(fpath) : undefined;
		this.#index.set(fpath, {
			size,
			mtimeMs,
			title: title === undefined ? current?.title : (title?.title ?? undefined),
			titleSource: title === undefined ? current?.titleSource : (title?.source ?? undefined),
			titleUpdatedAt: title === undefined ? current?.titleUpdatedAt : (title?.updatedAt ?? undefined),
			...(current?.unconfirmed ? { unconfirmed: true } : {}),
		});
		if (mtimeMs > this.#nextMtimeMs) this.#nextMtimeMs = mtimeMs;
	}

	#allocMtimeMs(): number {
		const now = Date.now();
		this.#nextMtimeMs = now > this.#nextMtimeMs ? now : this.#nextMtimeMs + 1;
		return this.#nextMtimeMs;
	}

	#indexWrite(
		fpath: string,
		content: string,
	): { previous: IndexEntry | undefined; mtimeMs: number; title: SessionTitleUpdate | undefined } {
		const previous = this.#index.get(fpath);
		const mtimeMs = this.#allocMtimeMs();
		const title = titleUpdateFromSlot(parseTitleSlotFromContent(content));
		this.#setIndex(fpath, byteLength(content), mtimeMs, title ?? null);
		this.#pushFrame(fpath, { mtimeMs, previous });
		return { previous, mtimeMs, title };
	}

	#pushFrame(fpath: string, frame: IndexAppend): void {
		const frames = this.#pendingFrames.get(fpath);
		if (frames) frames.push(frame);
		else this.#pendingFrames.set(fpath, [frame]);
	}

	#dropFrame(fpath: string, mtimeMs: number): { frame: IndexAppend; next: IndexAppend | undefined } | undefined {
		const frames = this.#pendingFrames.get(fpath);
		if (!frames) return undefined;
		const idx = frames.findIndex(f => f.mtimeMs === mtimeMs);
		if (idx < 0) return undefined;
		const [frame] = frames.splice(idx, 1);
		const next = frames[idx];
		if (frames.length === 0) this.#pendingFrames.delete(fpath);
		return frame ? { frame, next } : undefined;
	}

	#failFrame(fpath: string, mtimeMs: number): void {
		const dropped = this.#dropFrame(fpath, mtimeMs);
		if (!dropped) return;
		const { frame: failed, next } = dropped;
		// A failed removal may have deleted part of the path (e.g. Redis file key before metadata).
		const previous =
			failed.removal && failed.previous ? { ...failed.previous, unconfirmed: true as const } : failed.previous;
		if (next === undefined) {
			// Only restore when no newer mutation committed since; unique mtimes distinguish commits (F1).
			const current = this.#index.get(fpath);
			if (current === undefined || current.mtimeMs === mtimeMs) this.#restoreIndex(fpath, previous);
		} else {
			// Newer live frames will converge past this failure, so rebase onto durable `previous`.
			next.previous = previous;
		}
	}

	#trackFrame(fpath: string, mtimeMs: number, tracked: Promise<void>): void {
		void tracked.then(
			() => this.#dropFrame(fpath, mtimeMs),
			() => this.#failFrame(fpath, mtimeMs),
		);
	}

	#enqueuePaths(
		paths: readonly string[],
		task: () => Promise<void>,
		options: { trackDrain: boolean; abortOnPredecessorFailure?: boolean },
	): Promise<void> {
		const unique = [...new Set(paths)];
		// Positional appends (no CAS token) chain on the uncaught tail to fail-fast behind a failure;
		// absolute publishes chain on the caught tail so recovery writes still converge (rJDg).
		const previous = unique.map(
			p => (options.abortOnPredecessorFailure ? this.#pathPending.get(p) : this.#pathTails.get(p)) ?? RESOLVED,
		);
		const tracked = Promise.all(previous)
			.then(task)
			.catch(err => {
				const error = toError(err);
				if (options.trackDrain && !this.#firstDrainError) this.#firstDrainError = error;
				throw error;
			});
		const tail = tracked.catch(() => {});
		for (const p of unique) {
			this.#pathTails.set(p, tail);
			this.#pathPending.set(p, tracked);
		}
		tail.finally(() => {
			for (const p of unique) if (this.#pathTails.get(p) === tail) this.#pathTails.delete(p);
		});
		tracked
			.finally(() => {
				for (const p of unique) if (this.#pathPending.get(p) === tracked) this.#pathPending.delete(p);
			})
			.catch(() => {});
		tracked.catch(() => {});
		if (options.trackDrain) {
			this.#drainPending.add(tracked);
			tracked.finally(() => this.#drainPending.delete(tracked)).catch(() => {});
		}
		return tracked;
	}

	#awaitPath(fpath: string): Promise<void> {
		return this.#pathPending.get(fpath) ?? RESOLVED;
	}
}

class IndexedSessionStorageWriter implements SessionStorageWriter {
	#storage: IndexedSessionStorage;
	#path: string;
	#closed = false;
	#error: Error | undefined;
	#onError: ((err: Error) => void) | undefined;
	#pendingChain: Promise<void> = Promise.resolve();

	constructor(
		storage: IndexedSessionStorage,
		fpath: string,
		options?: { flags?: "a" | "w"; onError?: (err: Error) => void },
	) {
		this.#storage = storage;
		this.#path = fpath;
		this.#onError = options?.onError;
		if ((options?.flags ?? "a") === "w") {
			const mtimeMs = storage._truncateForWriter(fpath);
			this.#trackPromise(storage._queueTruncate(fpath, mtimeMs, () => this.#error));
		}
	}

	#trackPromise(promise: Promise<void>): Promise<void> {
		const next = this.#pendingChain.then(async () => {
			if (this.#error) throw this.#error;
			try {
				await promise;
			} catch (err) {
				const error = toError(err);
				if (!this.#error) this.#error = error;
				this.#onError?.(error);
				throw error;
			}
		});
		this.#pendingChain = next.catch(() => {});
		return next;
	}

	appendSync(line: string): void {
		if (this.#closed) throw new Error("Writer closed");
		if (this.#error) throw this.#error;
		const append = this.#storage._appendForWriter(this.#path, line);
		void this.#trackPromise(this.#storage._queueAppend(this.#path, line, append, () => this.#error));
	}

	async append(line: string): Promise<void> {
		if (this.#closed) throw new Error("Writer closed");
		if (this.#error) throw this.#error;
		const append = this.#storage._appendForWriter(this.#path, line);
		await this.#trackPromise(this.#storage._queueAppend(this.#path, line, append, () => this.#error));
	}

	async flush(): Promise<void> {
		if (this.#error) throw this.#error;
		await this.#pendingChain;
		if (this.#error) throw this.#error;
	}

	isOpen(): boolean {
		return !this.#closed;
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		try {
			await this.flush();
		} finally {
			this.#storage._writerClosed(this);
		}
	}

	getError(): Error | undefined {
		return this.#error;
	}
}
