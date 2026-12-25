import {
	IndexedSessionStorage,
	normalizeTitleSource,
	type SessionStorageBackend,
	type SessionStorageIndexEntry,
} from "./indexed-session-storage";
import { SessionWriteConflictError } from "./session-storage";
import { enoent } from "./session-storage-errors";
import type { SessionTitleUpdate } from "./session-title-slot";

export type SqlSessionStorageAdapter = "postgres" | "mysql" | "sqlite";

// Uses `unsafe(query, values)` because the validated table identifier is inlined while
// values remain bound parameters.
export interface SqlSessionStorageTransaction {
	unsafe(query: string, values?: unknown[]): Promise<SqlSessionStorageResult>;
}

export interface SqlSessionStorageClient extends SqlSessionStorageTransaction {
	transaction(callback: (transaction: SqlSessionStorageTransaction) => Promise<void>): Promise<void>;
	options: { adapter?: string; [key: string]: unknown };
	end?(): Promise<void>;
}

export interface SqlSessionStorageResult extends Array<unknown> {
	affectedRows?: number;
}

interface SqlSessionStorageOptions {
	client: SqlSessionStorageClient;
	adapter?: SqlSessionStorageAdapter;
	table?: string;
	createTable?: boolean;
}

interface DialectQueries {
	createTable: string;
	addTitleColumns: readonly string[];
	upsertReplace: string;
	insertIfMissing: string;
	replaceIfSize: string;
	upsertAppend: string;
	updateTitle: string;
	delete: string;
	rename: string;
	loadIndex: string;
	readFull: string;
	readSlices: string;
}

const DEFAULT_TABLE = "omp_session_files";
const IDENT_RE = /^[A-Za-z_][A-Za-z0-9_]{0,62}$/;
const utf8Decoder = new TextDecoder("utf-8");

function detectAdapter(client: SqlSessionStorageClient): SqlSessionStorageAdapter {
	const reported = String(client.options?.adapter ?? "").toLowerCase();
	if (reported === "postgres" || reported === "postgresql" || reported === "pg") return "postgres";
	if (reported === "mysql" || reported === "mariadb") return "mysql";
	if (reported === "sqlite" || reported === "sqlite3") return "sqlite";
	throw new Error(
		`SqlSessionStorage: unable to infer adapter from client.options.adapter=${JSON.stringify(reported)}. Pass an explicit \`adapter\` option ("postgres" | "mysql" | "sqlite").`,
	);
}

function buildQueries(adapter: SqlSessionStorageAdapter, table: string): DialectQueries {
	const p = adapter === "postgres" ? (n: number) => `$${n}` : () => "?";
	if (adapter === "mysql") {
		return {
			createTable:
				`CREATE TABLE IF NOT EXISTS ${table} (` +
				`path VARCHAR(512) NOT NULL PRIMARY KEY, content LONGTEXT NOT NULL, mtime_ms BIGINT NOT NULL, ` +
				`title TEXT NULL, title_source VARCHAR(16) NULL, title_updated_at VARCHAR(64) NULL` +
				`) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin`,
			addTitleColumns: [
				`ALTER TABLE ${table} ADD COLUMN title TEXT NULL`,
				`ALTER TABLE ${table} ADD COLUMN title_source VARCHAR(16) NULL`,
				`ALTER TABLE ${table} ADD COLUMN title_updated_at VARCHAR(64) NULL`,
			],
			upsertReplace:
				`INSERT INTO ${table} (path, content, mtime_ms, title, title_source, title_updated_at) ` +
				`VALUES (?, ?, ?, ?, ?, ?) ON DUPLICATE KEY UPDATE ` +
				`content = ?, mtime_ms = ?, title = ?, title_source = ?, title_updated_at = ?`,
			insertIfMissing:
				`INSERT IGNORE INTO ${table} (path, content, mtime_ms, title, title_source, title_updated_at) ` +
				`VALUES (?, ?, ?, ?, ?, ?)`,
			replaceIfSize:
				`UPDATE ${table} SET content = ?, mtime_ms = ?, title = ?, title_source = ?, title_updated_at = ? ` +
				`WHERE path = ? AND length(content) = ?`,
			upsertAppend:
				`INSERT INTO ${table} (path, content, mtime_ms) VALUES (?, ?, ?) ` +
				`ON DUPLICATE KEY UPDATE content = CONCAT(content, ?), mtime_ms = ?`,
			updateTitle:
				`UPDATE ${table} SET title = ?, title_source = ?, title_updated_at = ?, mtime_ms = ? ` + `WHERE path = ?`,
			delete: `DELETE FROM ${table} WHERE path = ?`,
			rename: `UPDATE ${table} SET path = ?, mtime_ms = ? WHERE path = ?`,
			loadIndex:
				`SELECT path, mtime_ms, length(content) AS byte_len, title, title_source, title_updated_at ` +
				`FROM ${table}`,
			readFull: `SELECT content AS content FROM ${table} WHERE path = ?`,
			readSlices:
				`SELECT substring(cast(content AS binary), 1, ?) AS head, ` +
				`CASE WHEN ? <= 0 THEN cast('' AS binary) ` +
				`ELSE substring(cast(content AS binary), greatest(1, length(content) - ? + 1)) END AS tail ` +
				`FROM ${table} WHERE path = ?`,
		};
	}
	const byteLen = adapter === "postgres" ? "octet_length(content)" : "length(cast(content AS blob))";
	const mtimeType = adapter === "postgres" ? "BIGINT" : "INTEGER";
	return {
		createTable:
			`CREATE TABLE IF NOT EXISTS ${table} (` +
			`path TEXT PRIMARY KEY, content TEXT NOT NULL, mtime_ms ${mtimeType} NOT NULL, ` +
			`title TEXT, title_source TEXT, title_updated_at TEXT)`,
		addTitleColumns: [
			`ALTER TABLE ${table} ADD COLUMN title TEXT`,
			`ALTER TABLE ${table} ADD COLUMN title_source TEXT`,
			`ALTER TABLE ${table} ADD COLUMN title_updated_at TEXT`,
		],
		upsertReplace:
			`INSERT INTO ${table} (path, content, mtime_ms, title, title_source, title_updated_at) ` +
			`VALUES (${p(1)}, ${p(2)}, ${p(3)}, ${p(4)}, ${p(5)}, ${p(6)}) ` +
			`ON CONFLICT (path) DO UPDATE SET content = excluded.content, mtime_ms = excluded.mtime_ms, ` +
			`title = excluded.title, title_source = excluded.title_source, title_updated_at = excluded.title_updated_at`,
		insertIfMissing:
			`INSERT INTO ${table} (path, content, mtime_ms, title, title_source, title_updated_at) ` +
			`VALUES (${p(1)}, ${p(2)}, ${p(3)}, ${p(4)}, ${p(5)}, ${p(6)}) ` +
			`ON CONFLICT (path) DO NOTHING RETURNING path`,
		replaceIfSize:
			`UPDATE ${table} SET content = ${p(1)}, mtime_ms = ${p(2)}, title = ${p(3)}, ` +
			`title_source = ${p(4)}, title_updated_at = ${p(5)} ` +
			`WHERE path = ${p(6)} AND ${byteLen} = ${p(7)} RETURNING path`,
		upsertAppend:
			`INSERT INTO ${table} (path, content, mtime_ms) VALUES (${p(1)}, ${p(2)}, ${p(3)}) ` +
			`ON CONFLICT (path) DO UPDATE SET content = ${table}.content || excluded.content, ` +
			`mtime_ms = excluded.mtime_ms`,
		updateTitle:
			`UPDATE ${table} SET title = ${p(1)}, title_source = ${p(2)}, ` +
			`title_updated_at = ${p(3)}, mtime_ms = ${p(4)} WHERE path = ${p(5)}`,
		delete: `DELETE FROM ${table} WHERE path = ${p(1)}`,
		rename: `UPDATE ${table} SET path = ${p(1)}, mtime_ms = ${p(2)} WHERE path = ${p(3)} RETURNING path`,
		loadIndex: `SELECT path, mtime_ms, ${byteLen} AS byte_len, title, title_source, title_updated_at FROM ${table}`,
		readFull: `SELECT content AS content FROM ${table} WHERE path = ${p(1)}`,
		readSlices:
			adapter === "postgres"
				? `SELECT substring(convert_to(content, 'UTF8') from 1 for ${p(1)}) AS head, ` +
					`CASE WHEN ${p(2)} <= 0 THEN ''::bytea ` +
					`ELSE substring(convert_to(content, 'UTF8') from greatest(1, octet_length(content) - ${p(2)} + 1)) ` +
					`END AS tail FROM ${table} WHERE path = ${p(3)}`
				: `SELECT substr(cast(content AS blob), 1, ?) AS head, ` +
					`CASE WHEN ? <= 0 THEN x'' ELSE substr(cast(content AS blob), -?) END AS tail ` +
					`FROM ${table} WHERE path = ?`,
	};
}

function rowNumber(value: number | bigint | string): number {
	return typeof value === "number" ? value : typeof value === "bigint" ? Number(value) : Number.parseInt(value, 10);
}

function decodeSqlBytes(value: unknown): string {
	if (value === null || value === undefined) return "";
	if (typeof value === "string") return value;
	if (value instanceof Uint8Array) return utf8Decoder.decode(value);
	if (value instanceof ArrayBuffer) return utf8Decoder.decode(new Uint8Array(value));
	return String(value);
}

export class SqlSessionStorage extends IndexedSessionStorage {
	readonly #adapter: SqlSessionStorageAdapter;
	readonly #table: string;

	constructor(backend: SessionStorageBackend, adapter: SqlSessionStorageAdapter, table: string) {
		super(backend);
		this.#adapter = adapter;
		this.#table = table;
	}

	static async create(options: SqlSessionStorageOptions): Promise<SqlSessionStorage> {
		const backend = new SqlSessionStorageBackend(options);
		const storage = new SqlSessionStorage(backend, backend.adapter, backend.table);
		await storage.initialize();
		return storage;
	}

	get adapter(): SqlSessionStorageAdapter {
		return this.#adapter;
	}

	get table(): string {
		return this.#table;
	}
}

class SqlSessionStorageBackend implements SessionStorageBackend {
	readonly #client: SqlSessionStorageClient;
	readonly #adapter: SqlSessionStorageAdapter;
	readonly #table: string;
	readonly #q: DialectQueries;
	readonly #createTable: boolean;

	constructor(options: SqlSessionStorageOptions) {
		this.#client = options.client;
		this.#adapter = options.adapter ?? detectAdapter(options.client);
		const table = options.table ?? DEFAULT_TABLE;
		// Identifier-safe names only: `table` is inlined into prepared statements at startup.
		if (!IDENT_RE.test(table)) {
			throw new Error(`SqlSessionStorage: table name must match ${IDENT_RE.source} (got ${JSON.stringify(table)})`);
		}
		this.#table = table;
		this.#q = buildQueries(this.#adapter, table);
		this.#createTable = options.createTable !== false;
	}

	get adapter(): SqlSessionStorageAdapter {
		return this.#adapter;
	}

	get table(): string {
		return this.#table;
	}

	async init(): Promise<void> {
		if (!this.#createTable) return;
		await this.#client.unsafe(this.#q.createTable);
		for (const query of this.#q.addTitleColumns) {
			try {
				await this.#client.unsafe(query);
			} catch (err) {
				const msg = (err instanceof Error ? err.message : String(err)).toLowerCase();
				if (!msg.includes("duplicate column") && !msg.includes("already exists")) throw err;
			}
		}
	}

	async loadIndex(): Promise<SessionStorageIndexEntry[]> {
		const rows = (await this.#client.unsafe(this.#q.loadIndex)) as Array<{
			path: string;
			byte_len: number | bigint | string;
			mtime_ms: number | bigint | string;
			title?: string | null;
			title_source?: string | null;
			title_updated_at?: string | null;
		}>;
		return rows.map(r => ({
			path: r.path,
			size: rowNumber(r.byte_len),
			mtimeMs: rowNumber(r.mtime_ms),
			title: r.title ?? undefined,
			titleSource: normalizeTitleSource(r.title_source),
			titleUpdatedAt: r.title_updated_at ?? undefined,
		}));
	}

	async readFull(fpath: string): Promise<string | null> {
		const rows = (await this.#client.unsafe(this.#q.readFull, [fpath])) as Array<{ content: string }>;
		return rows[0]?.content ?? null;
	}

	async readSlices(fpath: string, prefixBytes: number, suffixBytes: number): Promise<[string, string]> {
		const values =
			this.#adapter === "postgres"
				? [prefixBytes, suffixBytes, fpath]
				: [prefixBytes, suffixBytes, suffixBytes, fpath];
		const row = (
			(await this.#client.unsafe(this.#q.readSlices, values)) as Array<{ head: unknown; tail: unknown }>
		)[0];
		if (!row) throw enoent(fpath);
		return [decodeSqlBytes(row.head), decodeSqlBytes(row.tail)];
	}

	async writeFull(
		fpath: string,
		content: string,
		mtimeMs: number,
		title?: SessionTitleUpdate,
		expectedSize?: number | null,
	): Promise<void> {
		const tv = [title?.title ?? null, title?.source ?? null, title?.updatedAt ?? null];
		if (expectedSize === undefined) {
			const values = [fpath, content, mtimeMs, ...tv];
			if (this.#adapter === "mysql") values.push(content, mtimeMs, ...tv);
			await this.#client.unsafe(this.#q.upsertReplace, values);
			return;
		}
		const result =
			expectedSize === null
				? await this.#client.unsafe(this.#q.insertIfMissing, [fpath, content, mtimeMs, ...tv])
				: await this.#client.unsafe(this.#q.replaceIfSize, [content, mtimeMs, ...tv, fpath, expectedSize]);
		if (this.#adapter === "mysql" ? result.affectedRows === 1 : result.length === 1) return;
		const current = await this.readFull(fpath);
		const actualSize = current === null ? null : Buffer.byteLength(current, "utf8");
		// MySQL reports affectedRows=0 on a byte-identical replace; verify actual UTF-8 size
		// before raising a conflict (same-length different content is undetectable on any dialect).
		if (actualSize === expectedSize) return;
		throw new SessionWriteConflictError(fpath, expectedSize, actualSize);
	}

	async updateSessionTitle(fpath: string, title: SessionTitleUpdate, mtimeMs: number): Promise<void> {
		await this.#client.unsafe(this.#q.updateTitle, [
			title.title ?? null,
			title.source ?? null,
			title.updatedAt,
			mtimeMs,
			fpath,
		]);
	}

	async append(fpath: string, line: string, mtimeMs: number): Promise<void> {
		await this.#client.unsafe(
			this.#q.upsertAppend,
			this.#adapter === "mysql" ? [fpath, line, mtimeMs, line, mtimeMs] : [fpath, line, mtimeMs],
		);
	}

	async truncate(fpath: string, mtimeMs: number): Promise<void> {
		await this.writeFull(fpath, "", mtimeMs);
	}

	async remove(paths: string[]): Promise<void> {
		for (const p of paths) await this.#client.unsafe(this.#q.delete, [p]);
	}

	async move(src: string, dst: string, mtimeMs: number): Promise<void> {
		if (src === dst) {
			if ((await this.readFull(src)) === null) throw enoent(src);
			return;
		}
		await this.#client.transaction(async tx => {
			await tx.unsafe(this.#q.delete, [dst]);
			const result = await tx.unsafe(this.#q.rename, [dst, mtimeMs, src]);
			if (!(this.#adapter === "mysql" ? result.affectedRows === 1 : result.length === 1)) throw enoent(src);
		});
	}
}
