import { Database, type Statement } from "bun:sqlite";
import * as fs from "node:fs";
import * as path from "node:path";
import {
	parseServiceTier,
	SqliteAuthCredentialStore,
	type ServiceTier,
	type StoredAuthCredential,
} from "@lina-agent-runtime/ai";
import {
	AsyncDrain,
	checkpointWal,
	getAgentDbPath,
	getDbBusyTimeoutMs,
	getStatsDbPath,
	initializeSqliteConnection,
	initializeSqliteSchema,
	isRecord,
	logger,
	openSqliteDatabase,
	openSqliteDatabaseSync,
	postmortem,
	registerSqliteQuarantineRelease,
	type SqliteFileIdentity,
	sqliteFileIdentity,
} from "@lina-agent-runtime/utils";
import type { RawSettings as Settings } from "../config/settings";

type SettingsRow = { key: string; value: string };
type ModelPerfRow = {
	model_key: string;
	samples: number;
	output_tokens: number;
	gen_ms: number;
	ttft_samples: number;
	ttft_ms: number;
};
type StatsMessageRow = {
	rowid: number;
	timestamp: number;
	provider: string;
	model: string;
	output_tokens: number;
	duration: number;
	ttft: number | null;
	service_tier?: string | null;
};
type PerfAccum = { samples: number; outputTokens: number; genMs: number; ttftSamples: number; ttftMs: number };

export interface ModelPerfSample {
	outputTokens: number;
	durationMs: number;
	ttftMs?: number;
}

type ModelPerfInsert = {
	modelKey: string;
	outputTokens: number;
	durationMs: number;
	ttftSamples: 0 | 1;
	ttftMs: number;
};

interface ModelPerfStats {
	samples: number;
	tps: number;
	ttftMs: number | null;
}

export type UsageKind = (typeof USAGE_KINDS)[number];
const USAGE_KINDS = ["command", "hint"] as const;
type UsageStatements = { record: (name: string, nowSec: number) => void; list: Statement };
type UsageRow = { count: number; last_used_at: number; frecency: number; frecency_at: number; frecency_count: number };

export interface UsageStat {
	count: number;
	frecency: number;
	frecencyAt: number;
}

// Once a model reaches this sample count, each new sample halves running sums so
// averages track drifting provider speeds instead of freezing on stale history.
const MODEL_PERF_DECAY_AT = 256;
const MODEL_PERF_BACKFILL_KEY = "model_perf_backfill_v2";
// Presence of v1 means tierless stats history is already blended in; skip re-import.
const MODEL_PERF_BACKFILL_V1_KEY = "model_perf_backfill";
// Batch advisory perf writes off the turn hot path; flushed on close() and getModelPerf().
const MODEL_PERF_FLUSH_DELAY_MS = 60_000;
const MODEL_PERF_BACKFILL_MAX_AGE_MS = 90 * 86_400_000;
// Bounded chunk size keeps synchronous bun:sqlite scans from freezing the TUI.
const MODEL_PERF_BACKFILL_CHUNK = 2048;
const MODEL_PERF_BACKFILL_MAX_ROWS = 250_000;
const FRECENCY_HALF_LIFE_SEC = 7 * 24 * 60 * 60;
const SQLITE_NOW_EPOCH = "CAST(strftime('%s','now') AS INTEGER)";
const FRECENCY_COLUMNS = [
	["frecency", "REAL NOT NULL DEFAULT 0"],
	["frecency_at", "INTEGER NOT NULL DEFAULT 0"],
	["frecency_count", "INTEGER NOT NULL DEFAULT 0"],
] as const;

export const SCHEMA_VERSION = 8;

const SETTINGS_DDL = `CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}));`;
const MODEL_USAGE_DDL = `CREATE TABLE model_usage (model_key TEXT PRIMARY KEY, last_used_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}));`;
const BASE_SCHEMA_DDL = `
CREATE TABLE IF NOT EXISTS cache (key TEXT PRIMARY KEY, value TEXT NOT NULL, expires_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS idx_cache_expires ON cache(expires_at);
CREATE TABLE IF NOT EXISTS model_usage (model_key TEXT PRIMARY KEY, last_used_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}));
CREATE TABLE IF NOT EXISTS model_perf (
	model_key TEXT PRIMARY KEY,
	samples REAL NOT NULL DEFAULT 0,
	output_tokens REAL NOT NULL DEFAULT 0,
	gen_ms REAL NOT NULL DEFAULT 0,
	ttft_samples REAL NOT NULL DEFAULT 0,
	ttft_ms REAL NOT NULL DEFAULT 0,
	updated_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH})
);
CREATE TABLE IF NOT EXISTS command_usage (name TEXT PRIMARY KEY, count INTEGER NOT NULL DEFAULT 0, last_used_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}));
CREATE TABLE IF NOT EXISTS hint_usage (name TEXT PRIMARY KEY, count INTEGER NOT NULL DEFAULT 0, last_used_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}));
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notice_claims (key TEXT PRIMARY KEY, expires_at_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS schema_version (version INTEGER PRIMARY KEY);
`;

// Separate non-default tiers (`provider/model@tier`) so fast paths do not skew standard TPS.
function modelPerfKey(modelKey: string, serviceTier?: ServiceTier | null): string {
	return serviceTier && serviceTier !== "auto" && serviceTier !== "default" ? `${modelKey}@${serviceTier}` : modelKey;
}

function normalizeModelPerfSample(modelKey: string, sample: ModelPerfSample): ModelPerfInsert | null {
	const { outputTokens, durationMs } = sample;
	if (!Number.isFinite(outputTokens) || outputTokens <= 0 || !Number.isFinite(durationMs) || durationMs <= 0) {
		return null;
	}
	const ttftMs =
		sample.ttftMs !== undefined && Number.isFinite(sample.ttftMs) && sample.ttftMs > 0 && sample.ttftMs < durationMs
			? sample.ttftMs
			: undefined;
	return { modelKey, outputTokens, durationMs, ttftSamples: ttftMs !== undefined ? 1 : 0, ttftMs: ttftMs ?? 0 };
}

export function decayFrecency(score: number, fromSec: number, toSec: number): number {
	return toSec > fromSec ? score * 2 ** ((fromSec - toSec) / FRECENCY_HALF_LIFE_SEC) : score;
}

function rowFrecency(row: UsageRow, nowSec: number): number {
	const uncounted = row.count - row.frecency_count;
	return (
		decayFrecency(row.frecency, row.frecency_at, nowSec) +
		(uncounted > 0 ? decayFrecency(uncounted, row.last_used_at, nowSec) : 0)
	);
}

type AgentConnection = {
	db: Database;
	identity: SqliteFileIdentity;
	releaseRegistration: () => void;
	statements: Statement[];
	settings: Statement;
	getCache: Statement;
	setCache: Statement;
	upsertModelUsage: Statement;
	listModelUsage: Statement;
	upsertModelPerf: Statement;
	listModelPerf: Statement;
	usage: Record<UsageKind, UsageStatements>;
	authStore?: SqliteAuthCredentialStore;
};

const instances = new Map<string, AgentStorage>();
let cancelExitCleanup: (() => void) | undefined;

export interface AgentStorageApi {
	getCache(key: string): string | null;
	setCache(key: string, value: string, expiresAtSec: number): void;
	listAuthCredentials(provider?: string, includeDisabled?: boolean): Promise<StoredAuthCredential[]>;
	recordModelUsage(modelKey: string): void;
	getModelUsageOrder(): string[];
	recordModelPerf(modelKey: string, sample: ModelPerfSample, serviceTier?: ServiceTier | null): Promise<void>;
	getModelPerf(): Map<string, ModelPerfStats>;
	claimNotice(key: string, expiresAtMs: number): boolean;
}

export class AgentStorage implements AgentStorageApi {
	readonly #dbPath: string;
	#active?: AgentConnection;
	#attached = false;
	#opening?: Promise<AgentConnection>;
	#authOpening?: Promise<AgentConnection>;
	#authReady?: AgentConnection;
	#preservedPath?: string;
	#modelUsageCache: string[] | null = null;
	#autoPerfBackfill: boolean;
	#perfBackfillChecked = false;
	#perfDrain = new AsyncDrain<ModelPerfInsert>(MODEL_PERF_FLUSH_DELAY_MS, { unref: true });
	#closing = false;

	private constructor(dbPath: string) {
		this.#dbPath = dbPath;
		this.#autoPerfBackfill = dbPath === getAgentDbPath();
	}

	get #db(): Database {
		return this.#connection.db;
	}

	get #connection(): AgentConnection {
		if (this.#active) return this.#active;
		if (this.#closing) throw new Error("AgentStorage is closed");
		return openSqliteDatabaseSync(this.#dbPath, this.#attach);
	}

	readonly #recovery = {
		recoverCorruption: true,
		onCorruptionPreserved: (preservedPath: string) => {
			this.#preservedPath = preservedPath;
		},
	};

	readonly #attach = (db: Database): AgentConnection => {
		if (this.#closing) throw new Error("AgentStorage is closed");
		if (this.#active) {
			db.close();
			return this.#active;
		}
		db.run("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
		initializeSqliteSchema(db, () => this.#applySchema(db));
		this.#hardenPermissions(this.#dbPath);

		const statements: Statement[] = [];
		const prepare = (sql: string) => {
			const stmt = db.prepare(sql);
			statements.push(stmt);
			return stmt;
		};
		let authStore: SqliteAuthCredentialStore | undefined;
		try {
			const preserved = this.#preservedPath;
			if (preserved) {
				authStore = new SqliteAuthCredentialStore(db, { borrowConnection: true });
				authStore.salvageQuarantinedCredentials(preserved);
			}
			const connection: AgentConnection = {
				db,
				identity: sqliteFileIdentity(this.#dbPath),
				statements,
				authStore,
				settings: prepare("SELECT key, value FROM settings"),
				getCache: prepare(`SELECT value FROM cache WHERE key = ? AND expires_at > ${SQLITE_NOW_EPOCH}`),
				setCache: prepare(
					"INSERT INTO cache (key, value, expires_at) VALUES (?, ?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
				),
				upsertModelUsage: prepare(
					`INSERT INTO model_usage (model_key, last_used_at) VALUES (?, ${SQLITE_NOW_EPOCH}) ON CONFLICT(model_key) DO UPDATE SET last_used_at = ${SQLITE_NOW_EPOCH}`,
				),
				listModelUsage: prepare("SELECT model_key FROM model_usage ORDER BY last_used_at DESC"),
				upsertModelPerf: prepare(`
INSERT INTO model_perf (model_key, samples, output_tokens, gen_ms, ttft_samples, ttft_ms, updated_at)
VALUES (?1, 1, ?2, ?3, ?4, ?5, ${SQLITE_NOW_EPOCH})
ON CONFLICT(model_key) DO UPDATE SET
	samples = (CASE WHEN model_perf.samples >= ${MODEL_PERF_DECAY_AT} THEN model_perf.samples / 2 ELSE model_perf.samples END) + 1,
	output_tokens = (CASE WHEN model_perf.samples >= ${MODEL_PERF_DECAY_AT} THEN model_perf.output_tokens * 0.5 ELSE model_perf.output_tokens END) + excluded.output_tokens,
	gen_ms = (CASE WHEN model_perf.samples >= ${MODEL_PERF_DECAY_AT} THEN model_perf.gen_ms * 0.5 ELSE model_perf.gen_ms END) + excluded.gen_ms,
	ttft_samples = (CASE WHEN model_perf.samples >= ${MODEL_PERF_DECAY_AT} THEN model_perf.ttft_samples * 0.5 ELSE model_perf.ttft_samples END) + excluded.ttft_samples,
	ttft_ms = (CASE WHEN model_perf.samples >= ${MODEL_PERF_DECAY_AT} THEN model_perf.ttft_ms * 0.5 ELSE model_perf.ttft_ms END) + excluded.ttft_ms,
	updated_at = ${SQLITE_NOW_EPOCH}`),
				listModelPerf: prepare(
					"SELECT model_key, samples, output_tokens, gen_ms, ttft_samples, ttft_ms FROM model_perf WHERE model_key IS NOT NULL",
				),
				usage: {
					command: this.#prepareUsageStatements(db, prepare, "command"),
					hint: this.#prepareUsageStatements(db, prepare, "hint"),
				},
				releaseRegistration: registerSqliteQuarantineRelease(this.#dbPath, () => this.#detach(false)),
			};
			if (preserved) this.#preservedPath = undefined;
			this.#active = connection;
			this.#attached = true;
			return connection;
		} catch (error) {
			for (const stmt of statements) stmt.finalize();
			authStore?.close();
			throw error;
		}
	};

	#prepareUsageStatements(db: Database, prepare: (sql: string) => Statement, kind: UsageKind): UsageStatements {
		const table = `${kind}_usage`;
		const columns = "count, last_used_at, frecency, frecency_at, frecency_count";
		const select = prepare(`SELECT ${columns} FROM ${table} WHERE name = ?`);
		const upsert = prepare(
			`INSERT INTO ${table} (name, count, last_used_at, frecency, frecency_at, frecency_count) VALUES (?1, 1, ?2, ?3, ?2, 1)
ON CONFLICT(name) DO UPDATE SET count = ${table}.count + 1, last_used_at = excluded.last_used_at, frecency = excluded.frecency, frecency_at = excluded.frecency_at, frecency_count = ${table}.count + 1`,
		);
		const record = db.transaction((name: string, nowSec: number) => {
			const row = select.get(name) as UsageRow | null;
			upsert.run(name, nowSec, (row ? rowFrecency(row, nowSec) : 0) + 1);
		});
		return {
			record: (name, nowSec) => record.immediate(name, nowSec),
			list: prepare(`SELECT name, ${columns} FROM ${table}`),
		};
	}

	#applySchema(db: Database): void {
		db.run(BASE_SCHEMA_DDL);
		using infoStmt = db.prepare("PRAGMA table_info(settings)");
		const cols = infoStmt.all() as Array<{ name?: string }>;
		if (cols.length === 0) {
			db.run(SETTINGS_DDL);
		} else if (!cols.some(c => c.name === "key") || !cols.some(c => c.name === "value")) {
			let legacy: Record<string, unknown> | null = null;
			using legacyStmt = db.prepare("SELECT data FROM settings WHERE id = 1");
			const row = legacyStmt.get() as { data?: string } | undefined;
			if (row?.data) {
				try {
					const parsed = JSON.parse(row.data);
					if (isRecord(parsed)) legacy = parsed;
					else logger.warn("AgentStorage legacy settings invalid shape");
				} catch (error) {
					logger.warn("AgentStorage failed to parse legacy settings", { error: String(error) });
				}
			}
			db.transaction(() => {
				db.run("DROP TABLE settings");
				db.run(SETTINGS_DDL);
				if (!legacy) return;
				using insert = db.prepare(
					`INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ${SQLITE_NOW_EPOCH})`,
				);
				for (const [k, v] of Object.entries(legacy)) {
					if (v === undefined) continue;
					const serialized = JSON.stringify(v);
					if (serialized !== undefined) insert.run(k, serialized);
				}
			})();
		}

		using versionStmt = db.prepare("SELECT version FROM schema_version ORDER BY version DESC LIMIT 1");
		const versionRow = versionStmt.get() as { version?: number } | undefined;
		const fromVersion = typeof versionRow?.version === "number" ? versionRow.version : 0;
		if (versionRow?.version !== undefined && versionRow.version !== SCHEMA_VERSION) {
			logger.warn("AgentStorage schema version mismatch", { current: versionRow.version, expected: SCHEMA_VERSION });
		}
		if (fromVersion < SCHEMA_VERSION) {
			this.#migrateSchema(db, fromVersion);
			using recordVersion = db.prepare("INSERT OR REPLACE INTO schema_version(version) VALUES (?)");
			recordVersion.run(SCHEMA_VERSION);
		}
	}

	#migrateSchema(db: Database, fromVersion: number): void {
		if (fromVersion < 5) {
			db.transaction(() => {
				db.run("ALTER TABLE settings RENAME TO settings_legacy");
				db.run(SETTINGS_DDL);
				db.run("INSERT INTO settings (key, value, updated_at) SELECT key, value, updated_at FROM settings_legacy");
				db.run("DROP TABLE settings_legacy");
				db.run("ALTER TABLE model_usage RENAME TO model_usage_legacy");
				db.run(MODEL_USAGE_DDL);
				db.run(
					"INSERT INTO model_usage (model_key, last_used_at) SELECT model_key, last_used_at FROM model_usage_legacy",
				);
				db.run("DROP TABLE model_usage_legacy");
			})();
		}
		if (fromVersion < 6) {
			// v5->v6 switched TPS to total duration; purge old aggregates and re-arm backfill.
			db.run("DELETE FROM model_perf");
			using clearBackfill = db.prepare("DELETE FROM meta WHERE key = ?");
			clearBackfill.run(MODEL_PERF_BACKFILL_KEY);
		}
		if (fromVersion < 8) {
			// Shared v6->v7 and partial-v7->v8 repair: add whichever frecency columns are missing.
			db.transaction(() => {
				for (const kind of USAGE_KINDS) {
					const table = `${kind}_usage`;
					using info = db.prepare(`PRAGMA table_info(${table})`);
					const present = new Set((info.all() as { name: string }[]).map(c => c.name));
					const missing = FRECENCY_COLUMNS.filter(([name]) => !present.has(name));
					if (missing.length === 0) continue;
					for (const [name, ddl] of missing) db.run(`ALTER TABLE ${table} ADD COLUMN ${name} ${ddl}`);
					db.run(`UPDATE ${table} SET frecency = count, frecency_at = last_used_at, frecency_count = count`);
				}
			})();
		}
	}

	static async open(dbPath: string = getAgentDbPath()): Promise<AgentStorage> {
		let storage = instances.get(dbPath);
		if (!storage) {
			fs.mkdirSync(path.dirname(dbPath), { recursive: true, mode: 0o700 });
			storage = new AgentStorage(dbPath);
			instances.set(dbPath, storage);
			cancelExitCleanup ??= postmortem.register("agent-storage", () => AgentStorage.close(), { exitOnly: true });
		}
		try {
			await storage.#openMetadata();
			if (storage.#closing) throw new Error("AgentStorage is closed");
			return storage;
		} catch (error) {
			if (!storage.#attached && instances.get(dbPath) === storage) {
				instances.delete(dbPath);
				storage.#close();
			}
			throw error;
		}
	}

	async #openMetadata(): Promise<void> {
		if (this.#opening) {
			await this.#opening;
			return;
		}
		if (this.#active) {
			const id = sqliteFileIdentity(this.#dbPath);
			if (id === undefined || id === this.#active.identity) return;
			this.#detach(false);
		}
		const opening = openSqliteDatabase(this.#dbPath, this.#attach, this.#attached ? undefined : this.#recovery);
		this.#opening = opening;
		try {
			await opening;
		} finally {
			this.#opening = undefined;
		}
	}

	static close(): void {
		for (const storage of instances.values()) {
			try {
				storage.#close();
			} catch (error) {
				logger.warn("AgentStorage failed to close", { error: String(error) });
			}
		}
		instances.clear();
		cancelExitCleanup?.();
		cancelExitCleanup = undefined;
	}

	#close(): void {
		this.#closing = true;
		if (!this.#active) return;
		if (sqliteFileIdentity(this.#dbPath) === this.#active.identity) void this.#perfDrain.flush();
		this.#detach(true);
	}

	#detach(checkpoint: boolean): void {
		const connection = this.#active;
		if (!connection) return;
		this.#active = undefined;
		this.#authReady = undefined;
		this.#modelUsageCache = null;
		connection.releaseRegistration();
		if (checkpoint && sqliteFileIdentity(this.#dbPath) === connection.identity) {
			try {
				checkpointWal(connection.db);
			} catch (error) {
				logger.debug("AgentStorage: WAL checkpoint on close failed", { error: String(error) });
			}
		}
		try {
			for (const stmt of connection.statements) stmt.finalize();
			connection.authStore?.close();
		} finally {
			connection.db.close();
		}
	}

	getSettings(): Settings | null {
		const rows = (this.#connection.settings.all() as SettingsRow[]) ?? [];
		if (rows.length === 0) return null;
		const settings: Record<string, unknown> = {};
		for (const row of rows) {
			try {
				settings[row.key] = JSON.parse(row.value) as unknown;
			} catch (error) {
				logger.warn("AgentStorage failed to parse setting", { key: row.key, error: String(error) });
			}
		}
		return settings as Settings;
	}

	clearMigratedSettings(): void {
		this.#db.run("DELETE FROM settings");
	}

	recordModelUsage(modelKey: string): void {
		try {
			this.#connection.upsertModelUsage.run(modelKey);
			this.#modelUsageCache = null;
		} catch (error) {
			logger.warn("AgentStorage failed to record model usage", { modelKey, error: String(error) });
		}
	}

	getModelUsageOrder(): string[] {
		if (this.#modelUsageCache) return this.#modelUsageCache;
		try {
			const rows = this.#connection.listModelUsage.all() as { model_key: string }[];
			this.#modelUsageCache = rows.map(r => r.model_key);
			return this.#modelUsageCache;
		} catch (error) {
			logger.warn("AgentStorage failed to get model usage order", { error: String(error) });
			return [];
		}
	}

	recordUsage(kind: UsageKind, name: string): void {
		try {
			this.#connection.usage[kind].record(name, Math.floor(Date.now() / 1000));
		} catch (error) {
			logger.warn("AgentStorage failed to record usage", { kind, name, error: String(error) });
		}
	}

	claimNotice(key: string, expiresAtMs: number): boolean {
		try {
			using prune = this.#db.prepare("DELETE FROM notice_claims WHERE expires_at_ms <= ?");
			prune.run(Date.now());
			using claim = this.#db.prepare("INSERT OR IGNORE INTO notice_claims (key, expires_at_ms) VALUES (?, ?)");
			return claim.run(key, expiresAtMs).changes > 0;
		} catch (error) {
			logger.warn("AgentStorage failed to claim notice", { key, error: String(error) });
			return false;
		}
	}

	listUsage(kind: UsageKind): Map<string, UsageStat> {
		const stats = new Map<string, UsageStat>();
		try {
			const rows = this.#connection.usage[kind].list.all() as Array<{ name: string } & UsageRow>;
			const nowSec = Math.floor(Date.now() / 1000);
			for (const row of rows) {
				stats.set(row.name, { count: row.count, frecency: rowFrecency(row, nowSec), frecencyAt: nowSec });
			}
		} catch (error) {
			logger.warn("AgentStorage failed to list usage", { kind, error: String(error) });
		}
		return stats;
	}

	recordModelPerf(modelKey: string, sample: ModelPerfSample, serviceTier?: ServiceTier | null): Promise<void> {
		const row = normalizeModelPerfSample(modelPerfKey(modelKey, serviceTier), sample);
		if (!row) return Promise.resolve();
		// A close-triggered flush persists only queued live samples; kicking async backfill
		// here could commit aggregates without recording the completion marker.
		return this.#perfDrain.push(row, rows => {
			if (!this.#closing) this.#kickModelPerfBackfill();
			try {
				this.#db.transaction((batch: ModelPerfInsert[]) => {
					for (const item of batch) {
						this.#connection.upsertModelPerf.run(
							item.modelKey,
							item.outputTokens,
							item.durationMs,
							item.ttftSamples,
							item.ttftMs,
						);
					}
				})(rows);
			} catch (error) {
				logger.warn("AgentStorage failed to record model perf", { error: String(error) });
			}
		});
	}

	getModelPerf(): Map<string, ModelPerfStats> {
		// The drain handler runs synchronously so reads see every sample recorded in-process.
		void this.#perfDrain.flush();
		this.#kickModelPerfBackfill();
		const stats = new Map<string, ModelPerfStats>();
		try {
			for (const row of this.#connection.listModelPerf.all() as ModelPerfRow[]) {
				if (row.gen_ms <= 0 || row.output_tokens <= 0) continue;
				stats.set(row.model_key, {
					samples: row.samples,
					tps: (row.output_tokens * 1000) / row.gen_ms,
					ttftMs: row.ttft_samples > 0 ? row.ttft_ms / row.ttft_samples : null,
				});
			}
		} catch (error) {
			logger.warn("AgentStorage failed to read model perf", { error: String(error) });
		}
		return stats;
	}

	#kickModelPerfBackfill(): void {
		if (!this.#autoPerfBackfill || this.#perfBackfillChecked) return;
		this.#perfBackfillChecked = true;
		try {
			using markerStmt = this.#db.prepare("SELECT value FROM meta WHERE key = ?");
			if (markerStmt.get(MODEL_PERF_BACKFILL_KEY)) return;
			if (markerStmt.get(MODEL_PERF_BACKFILL_V1_KEY)) {
				using mark = this.#db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)");
				mark.run(MODEL_PERF_BACKFILL_KEY, "complete");
				return;
			}
			const statsDbPath = getStatsDbPath();
			if (!fs.existsSync(statsDbPath)) return;
			void this.backfillModelPerfFromStats(statsDbPath)
				.then(imported => {
					using mark = this.#db.prepare("INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)");
					mark.run(MODEL_PERF_BACKFILL_KEY, "complete");
					logger.info("AgentStorage imported model perf history from stats.db", { imported });
				})
				.catch(error => logger.warn("AgentStorage model perf backfill failed", { error: String(error) }));
		} catch (error) {
			logger.warn("AgentStorage model perf backfill failed", { error: String(error) });
		}
	}

	async backfillModelPerfFromStats(statsDbPath: string): Promise<number> {
		const statsDb = new Database(statsDbPath, { readonly: true });
		try {
			statsDb.run(`PRAGMA busy_timeout = ${getDbBusyTimeoutMs()}`);
			const hasTier = (statsDb.prepare("PRAGMA table_info(messages)").all() as { name: string }[]).some(
				c => c.name === "service_tier",
			);
			using select = statsDb.prepare(
				`SELECT rowid, timestamp, provider, model, output_tokens, duration, ttft${hasTier ? ", service_tier" : ""}
FROM messages
WHERE (timestamp < ?1 OR (timestamp = ?1 AND rowid < ?2))
	AND timestamp >= ?3 AND duration > 0 AND output_tokens > 0 AND stop_reason != 'error'
ORDER BY timestamp DESC, rowid DESC LIMIT ?4`,
			);
			const cutoff = Date.now() - MODEL_PERF_BACKFILL_MAX_AGE_MS;
			const sums = new Map<string, PerfAccum>();
			let cursorTs = Number.MAX_SAFE_INTEGER;
			let cursorRowid = Number.MAX_SAFE_INTEGER;
			let scanned = 0;
			let imported = 0;
			while (scanned < MODEL_PERF_BACKFILL_MAX_ROWS) {
				const chunk = Math.min(MODEL_PERF_BACKFILL_CHUNK, MODEL_PERF_BACKFILL_MAX_ROWS - scanned);
				const rows = select.all(cursorTs, cursorRowid, cutoff, chunk) as StatsMessageRow[];
				if (rows.length === 0) break;
				scanned += rows.length;
				const last = rows[rows.length - 1];
				cursorTs = last.timestamp;
				cursorRowid = last.rowid;
				for (const row of rows) {
					const key = modelPerfKey(`${row.provider}/${row.model}`, parseServiceTier(row.service_tier));
					let accum = sums.get(key);
					if (accum && accum.samples >= MODEL_PERF_DECAY_AT) continue;
					const norm = normalizeModelPerfSample(key, {
						outputTokens: row.output_tokens,
						durationMs: row.duration,
						ttftMs: row.ttft ?? undefined,
					});
					if (!norm) continue;
					accum ??= { samples: 0, outputTokens: 0, genMs: 0, ttftSamples: 0, ttftMs: 0 };
					sums.set(key, accum);
					accum.samples += 1;
					accum.outputTokens += norm.outputTokens;
					accum.genMs += norm.durationMs;
					accum.ttftSamples += norm.ttftSamples;
					accum.ttftMs += norm.ttftMs;
					imported++;
				}
				if (rows.length < chunk) break;
				await Bun.sleep(0);
			}
			if (sums.size > 0) {
				using upsert = this.#db.prepare(`
INSERT INTO model_perf (model_key, samples, output_tokens, gen_ms, ttft_samples, ttft_ms, updated_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ${SQLITE_NOW_EPOCH})
ON CONFLICT(model_key) DO UPDATE SET
	samples = model_perf.samples + excluded.samples,
	output_tokens = model_perf.output_tokens + excluded.output_tokens,
	gen_ms = model_perf.gen_ms + excluded.gen_ms,
	ttft_samples = model_perf.ttft_samples + excluded.ttft_samples,
	ttft_ms = model_perf.ttft_ms + excluded.ttft_ms,
	updated_at = ${SQLITE_NOW_EPOCH}`);
				this.#db.transaction(() => {
					for (const [k, a] of sums) upsert.run(k, a.samples, a.outputTokens, a.genMs, a.ttftSamples, a.ttftMs);
				})();
			}
			return imported;
		} finally {
			statsDb.close();
		}
	}

	async #getAuthConnection(): Promise<AgentConnection> {
		if (this.#closing) throw new Error("AgentStorage is closed");
		if (this.#authOpening) return this.#authOpening;
		if (this.#authReady) {
			const id = sqliteFileIdentity(this.#dbPath);
			if (id === undefined || id === this.#authReady.identity) return this.#authReady;
		}
		const opening = this.#openAuthConnection();
		this.#authOpening = opening;
		try {
			return await opening;
		} finally {
			this.#authOpening = undefined;
		}
	}

	async #openAuthConnection(): Promise<AgentConnection> {
		await this.#openMetadata();
		for (let attempt = 0; attempt < 2; attempt++) {
			const connection = this.#connection;
			if (this.#authReady === connection) return connection;
			let opened: AgentConnection | undefined;
			try {
				opened = await initializeSqliteConnection(this.#dbPath, connection, async db => {
					if (this.#active !== connection) return;
					const store = (connection.authStore ??= new SqliteAuthCredentialStore(db, { borrowConnection: true }));
					await store.unlock();
					return connection;
				});
			} catch (error) {
				if (this.#active === connection) {
					connection.authStore?.close();
					connection.authStore = undefined;
				}
				throw error;
			}
			if (this.#closing) throw new Error("AgentStorage is closed");
			if (opened === connection && this.#active === connection) {
				this.#authReady = connection;
				return connection;
			}
			if (this.#active === connection) this.#detach(false);
			await this.#openMetadata();
		}
		throw new Error(`Credential database changed during initialization: ${this.#dbPath}`);
	}

	async listAuthCredentials(provider?: string, includeDisabled = false): Promise<StoredAuthCredential[]> {
		const connection = await this.#getAuthConnection();
		if (this.#closing) throw new Error("AgentStorage is closed");
		const store = connection.authStore;
		if (this.#active !== connection || !store) {
			throw new Error(`Credential database changed during initialization: ${this.#dbPath}`);
		}
		return includeDisabled ? store.listAllAuthCredentials(provider) : store.listAuthCredentials(provider);
	}

	getCache(key: string): string | null {
		try {
			return (this.#connection.getCache.get(key) as { value: string } | null)?.value ?? null;
		} catch {
			return null;
		}
	}

	setCache(key: string, value: string, expiresAtSec: number): void {
		try {
			this.#connection.setCache.run(key, value, expiresAtSec);
		} catch {}
	}

	#hardenPermissions(dbPath: string): void {
		if (process.platform === "win32") return;
		for (const [target, mode, msg] of [
			[path.dirname(dbPath), 0o700, "AgentStorage failed to chmod agent dir"],
			[dbPath, 0o600, "AgentStorage failed to chmod db file"],
		] as const) {
			let current: number;
			try {
				current = fs.statSync(target).mode & 0o777;
			} catch {
				continue;
			}
			if (current === mode) continue;
			try {
				fs.chmodSync(target, mode);
			} catch (error) {
				logger.warn(msg, { path: target, error: String(error) });
			}
		}
	}
}
