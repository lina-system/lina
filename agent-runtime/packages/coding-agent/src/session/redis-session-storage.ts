import { logger, toError } from "@lina-agent-runtime/utils";
import {
	IndexedSessionStorage,
	normalizeTitleSource,
	type SessionStorageBackend,
	type SessionStorageIndexEntry,
} from "./indexed-session-storage";
import { SessionWriteConflictError } from "./session-storage";
import type { SessionTitleUpdate } from "./session-title-slot";

export interface RedisSessionStorageClient {
	send(command: string, args: string[]): Promise<unknown>;
	get(key: string): Promise<string | null>;
	getrange(key: string, start: number, end: number): Promise<string>;
	strlen(key: string): Promise<number>;
	set(key: string, value: string): Promise<unknown>;
	append(key: string, value: string): Promise<number>;
	del(...keys: string[]): Promise<number>;
	rename(src: string, dst: string): Promise<unknown>;
	scan(cursor: string, ...args: string[]): Promise<[string, string[]]>;
	hset(key: string, field: string, value: string): Promise<unknown>;
	hgetall(key: string): Promise<Record<string, string>>;
	hdel(key: string, ...fields: string[]): Promise<unknown>;
}

interface RedisSessionStorageOptions {
	client: RedisSessionStorageClient;
	prefix?: string;
	scanCount?: number;
}

const WRITE_FULL_SCRIPT = `-- OMP_WRITE_FULL
local expected = ARGV[6]
if expected ~= "" then
	local actual = -1
	if redis.call("EXISTS", KEYS[1]) == 1 then actual = redis.call("STRLEN", KEYS[1]) end
	if actual ~= tonumber(expected) then return {0, actual} end
end
redis.call("SET", KEYS[1], ARGV[1])
redis.call("HSET", KEYS[2], ARGV[2], ARGV[3])
if ARGV[4] == "1" then redis.call("HSET", KEYS[3], ARGV[2], ARGV[5]) else redis.call("HDEL", KEYS[3], ARGV[2]) end
return {1, string.len(ARGV[1])}`;

const APPEND_SCRIPT = `-- OMP_APPEND
local size = redis.call("APPEND", KEYS[1], ARGV[1])
redis.call("HSET", KEYS[2], ARGV[2], ARGV[3])
return size`;

const UPDATE_TITLE_SCRIPT = `-- OMP_UPDATE_TITLE
redis.call("HSET", KEYS[1], ARGV[1], ARGV[2])
redis.call("HSET", KEYS[2], ARGV[1], ARGV[3])
return 1`;

function decodeTitleMeta(raw: string | undefined): SessionTitleUpdate | undefined {
	if (!raw) return undefined;
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (typeof parsed !== "object" || parsed === null) return undefined;
		const rec = parsed as Record<string, unknown>;
		if (typeof rec.updatedAt !== "string") return undefined;
		return {
			title: typeof rec.title === "string" ? rec.title : undefined,
			source: normalizeTitleSource(rec.source),
			updatedAt: rec.updatedAt,
		};
	} catch {
		return undefined;
	}
}

/**
 * Redis-backed {@link SessionStorage} keeping only a metadata index in memory
 * (`size`, `mtimeMs`) so sync lookups work without mirroring full transcripts.
 * Await `create()` before handing the storage to `SessionManager.create()`.
 */
export class RedisSessionStorage extends IndexedSessionStorage {
	static async create(options: RedisSessionStorageOptions): Promise<RedisSessionStorage> {
		const storage = new RedisSessionStorage(new RedisSessionStorageBackend(options));
		await storage.initialize();
		return storage;
	}
}

class RedisSessionStorageBackend implements SessionStorageBackend {
	readonly #client: RedisSessionStorageClient;
	readonly #prefix: string;
	readonly #scanCount: number;

	constructor(options: RedisSessionStorageOptions) {
		this.#client = options.client;
		this.#prefix = options.prefix ?? "omp:sessions:";
		this.#scanCount = options.scanCount ?? 500;
	}

	init(): Promise<void> {
		return Promise.resolve();
	}

	async loadIndex(): Promise<SessionStorageIndexEntry[]> {
		const filePrefix = `${this.#prefix}file:`;
		const [meta, titles] = await Promise.all([
			this.#client.hgetall(`${this.#prefix}meta`).then(m => m ?? {}),
			this.#client.hgetall(`${this.#prefix}title`).then(t => t ?? {}),
		]);
		const seen = new Set<string>();
		let cursor = "0";
		do {
			const [next, batch] = await this.#client.scan(
				cursor,
				"MATCH",
				`${filePrefix}*`,
				"COUNT",
				String(this.#scanCount),
			);
			cursor = next;
			for (const key of batch) seen.add(key);
		} while (cursor !== "0");
		const fallbackMtimeMs = Date.now();
		return Promise.all(
			Array.from(seen, async key => {
				const fpath = key.slice(filePrefix.length);
				const size = await this.#client.strlen(key);
				const parsedMtime = meta[fpath] === undefined ? Number.NaN : Number(meta[fpath]);
				const title = decodeTitleMeta(titles[fpath]);
				return {
					path: fpath,
					size,
					mtimeMs: Number.isFinite(parsedMtime) ? parsedMtime : fallbackMtimeMs,
					title: title?.title,
					titleSource: title?.source,
					titleUpdatedAt: title?.updatedAt,
				};
			}),
		);
	}

	readFull(fpath: string): Promise<string | null> {
		return this.#client.get(`${this.#prefix}file:${fpath}`);
	}

	async readSlices(fpath: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]> {
		const key = `${this.#prefix}file:${fpath}`;
		return Promise.all([
			prefixBytes > 0 ? this.#client.getrange(key, 0, prefixBytes - 1) : Promise.resolve(""),
			suffixBytes > 0 ? this.#client.getrange(key, -suffixBytes, -1) : Promise.resolve(""),
		]);
	}

	async writeFull(
		fpath: string,
		content: string,
		mtimeMs: number,
		title?: SessionTitleUpdate,
		expectedSize?: number | null,
	): Promise<void> {
		const result = await this.#client.send("EVAL", [
			WRITE_FULL_SCRIPT,
			"3",
			`${this.#prefix}file:${fpath}`,
			`${this.#prefix}meta`,
			`${this.#prefix}title`,
			content,
			fpath,
			String(mtimeMs),
			title ? "1" : "0",
			title ? JSON.stringify(title) : "",
			expectedSize === undefined ? "" : String(expectedSize ?? -1),
		]);
		if (expectedSize === undefined || (Array.isArray(result) && Number(result[0]) === 1)) return;
		const actual = Array.isArray(result) ? Number(result[1]) : Number.NaN;
		throw new SessionWriteConflictError(
			fpath,
			expectedSize,
			actual === -1 || !Number.isFinite(actual) ? null : actual,
		);
	}

	async append(fpath: string, line: string, mtimeMs: number): Promise<void> {
		await this.#client.send("EVAL", [
			APPEND_SCRIPT,
			"2",
			`${this.#prefix}file:${fpath}`,
			`${this.#prefix}meta`,
			line,
			fpath,
			String(mtimeMs),
		]);
	}

	async updateSessionTitle(fpath: string, title: SessionTitleUpdate, mtimeMs: number): Promise<void> {
		await this.#client.send("EVAL", [
			UPDATE_TITLE_SCRIPT,
			"2",
			`${this.#prefix}meta`,
			`${this.#prefix}title`,
			fpath,
			String(mtimeMs),
			JSON.stringify(title),
		]);
	}

	async truncate(fpath: string, mtimeMs: number): Promise<void> {
		await this.writeFull(fpath, "", mtimeMs);
	}

	async remove(paths: string[]): Promise<void> {
		if (paths.length === 0) return;
		await this.#client.del(...paths.map(p => `${this.#prefix}file:${p}`));
		await this.#client.hdel(`${this.#prefix}meta`, ...paths);
		await this.#client.hdel(`${this.#prefix}title`, ...paths);
	}

	async move(src: string, dst: string, mtimeMs: number): Promise<void> {
		await this.#client.rename(`${this.#prefix}file:${src}`, `${this.#prefix}file:${dst}`);
		try {
			const titleMeta = await this.#client.hgetall(`${this.#prefix}title`);
			await this.#client.hdel(`${this.#prefix}meta`, src);
			await this.#client.hset(`${this.#prefix}meta`, dst, String(mtimeMs));
			await this.#client.hdel(`${this.#prefix}title`, src);
			if (titleMeta[src] !== undefined) await this.#client.hset(`${this.#prefix}title`, dst, titleMeta[src]);
		} catch (err) {
			logger.warn("Redis session storage meta rename failed", { src, dst, error: toError(err).message });
		}
	}
}
