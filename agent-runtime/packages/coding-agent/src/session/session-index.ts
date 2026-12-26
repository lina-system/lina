import { Database, type Statement } from "bun:sqlite";
import * as fs from "node:fs";
import * as path from "node:path";
import {
	isSqliteBusyError,
	readSalvageableRows,
	sqliteFileIdentity,
	type SqliteFileIdentity,
} from "@lina-agent-runtime/utils";
import { getHistoryDbPath } from "@lina-agent-runtime/utils/dirs";
import { getDbBusyTimeoutMs, isBunTestRuntime } from "@lina-agent-runtime/utils/env";
import * as logger from "@lina-agent-runtime/utils/logger";

const SESSION_INDEX_DDL = `
CREATE TABLE IF NOT EXISTS session_titles (
	session_id TEXT PRIMARY KEY,
	title TEXT NOT NULL,
	updated_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER))
);
CREATE TABLE IF NOT EXISTS session_recaps (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	session_id TEXT NOT NULL,
	cwd TEXT NOT NULL,
	recap TEXT NOT NULL,
	created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER))
);
CREATE INDEX IF NOT EXISTS idx_session_recaps_session ON session_recaps(session_id, created_at);
CREATE TABLE IF NOT EXISTS composer_prediction_offers (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	session_path TEXT NOT NULL,
	session_id TEXT NOT NULL,
	turn_id TEXT NOT NULL,
	text TEXT NOT NULL,
	UNIQUE (session_id, turn_id, text)
);
CREATE INDEX IF NOT EXISTS idx_composer_prediction_offers_path ON composer_prediction_offers(session_path);
CREATE TABLE IF NOT EXISTS composer_prediction_accepts (
	offer_id INTEGER PRIMARY KEY REFERENCES composer_prediction_offers(id) ON DELETE CASCADE
);
`;

const UPSERT_PREDICTION_OFFER = `ON CONFLICT(session_id, turn_id, text) DO UPDATE SET session_path = excluded.session_path RETURNING id`;
const ACCEPT_PREDICTION = `INSERT INTO composer_prediction_accepts (offer_id) VALUES (?) ON CONFLICT(offer_id) DO NOTHING`;

interface SessionIndexHandle {
	dbPath: string;
	identity: SqliteFileIdentity;
	db: Database;
	upsertTitle: Statement;
	selectTitle: Statement;
	insertRecap: Statement;
}

let handle: SessionIndexHandle | undefined;
let failedPath: string | undefined;

function closeHandle(): void {
	if (!handle) return;
	try {
		handle.upsertTitle.finalize();
		handle.selectTitle.finalize();
		handle.insertRecap.finalize();
		handle.db.close();
	} catch {}
	handle = undefined;
}

function openSessionIndex(): SessionIndexHandle | undefined {
	// Never write the real user's history.db under bun test without an isolated agent dir.
	if (isBunTestRuntime() && !process.env.PI_CODING_AGENT_DIR) return undefined;
	const dbPath = getHistoryDbPath();
	// Reopen when a quarantined db was unlinked and replaced at the same path.
	if (handle?.dbPath === dbPath) {
		const id = sqliteFileIdentity(dbPath);
		if (id !== undefined && id === handle.identity) return handle;
	}
	if (failedPath === dbPath) return undefined;
	closeHandle();
	try {
		fs.mkdirSync(path.dirname(dbPath), { recursive: true });
		const db = new Database(dbPath);
		db.run(`PRAGMA busy_timeout = ${getDbBusyTimeoutMs()}`);
		db.run(`PRAGMA journal_mode=WAL;\nPRAGMA synchronous=NORMAL;\nPRAGMA foreign_keys=ON;\n${SESSION_INDEX_DDL}`);
		handle = {
			dbPath,
			identity: sqliteFileIdentity(dbPath),
			db,
			upsertTitle: db.prepare(
				`INSERT INTO session_titles (session_id, title, updated_at) VALUES (?, ?, CAST(strftime('%s','now') AS INTEGER)) ON CONFLICT(session_id) DO UPDATE SET title = excluded.title, updated_at = excluded.updated_at`,
			),
			selectTitle: db.prepare("SELECT title FROM session_titles WHERE session_id = ? AND typeof(title) = 'text'"),
			insertRecap: db.prepare("INSERT INTO session_recaps (session_id, cwd, recap) VALUES (?, ?, ?)"),
		};
		failedPath = undefined;
		return handle;
	} catch (error) {
		if (isSqliteBusyError(error)) return undefined;
		failedPath = dbPath;
		logger.warn("Session index unavailable", { dbPath, error: String(error) });
		return undefined;
	}
}

export function recordSessionTitle(sessionId: string, title: string): void {
	const index = openSessionIndex();
	if (!index) return;
	try {
		index.upsertTitle.run(sessionId, title);
	} catch (error) {
		logger.debug("Session title index write failed", { sessionId, error: String(error) });
	}
}

export function recordSessionTitles(titles: ReadonlyMap<string, string>): void {
	if (titles.size === 0) return;
	const index = openSessionIndex();
	if (!index) return;
	try {
		index.db.transaction(() => {
			for (const [sessionId, title] of titles) index.upsertTitle.run(sessionId, title);
		})();
	} catch (error) {
		logger.debug("Session title index write failed", { count: titles.size, error: String(error) });
	}
}

export function listSessionTitles(): Map<string, string> {
	const titles = new Map<string, string>();
	const index = openSessionIndex();
	if (!index) return titles;
	try {
		using stmt = index.db.prepare<{ session_id: string; title: string }, []>(
			"SELECT session_id, title FROM session_titles WHERE typeof(session_id) = 'text' AND typeof(title) = 'text'",
		);
		for (const row of stmt.iterate()) titles.set(row.session_id, row.title);
	} catch (error) {
		logger.debug("Session title index read failed", { error: String(error) });
	}
	return titles;
}

export function lookupSessionTitle(sessionId: string): string | undefined {
	const index = openSessionIndex();
	if (!index) return undefined;
	try {
		return (index.selectTitle.get(sessionId) as { title: string } | null)?.title ?? undefined;
	} catch (error) {
		logger.debug("Session title index read failed", { sessionId, error: String(error) });
		return undefined;
	}
}

export function recordSessionRecap(sessionId: string, cwd: string, recap: string): void {
	const index = openSessionIndex();
	if (!index) return;
	try {
		index.insertRecap.run(sessionId, cwd, recap);
	} catch (error) {
		logger.debug("Session recap journal write failed", { sessionId, error: String(error) });
	}
}

export function recordPredictionOffers(
	sessionPath: string,
	sessionId: string,
	turnId: string,
	choices: readonly string[],
): number[] | undefined {
	const index = openSessionIndex();
	if (!index) return undefined;
	try {
		const insert = index.db.query<{ id: number }, [string, string, string, string]>(
			`INSERT INTO composer_prediction_offers (session_path, session_id, turn_id, text) VALUES (?, ?, ?, ?) ${UPSERT_PREDICTION_OFFER}`,
		);
		return index.db.transaction(() => choices.map(text => insert.get(sessionPath, sessionId, turnId, text)!.id))();
	} catch (error) {
		logger.debug("Composer prediction offers could not be saved", { sessionId, error: String(error) });
		return undefined;
	}
}

export function recordPredictionAcceptance(offerId: number): void {
	const index = openSessionIndex();
	if (!index) return;
	try {
		index.db.query(ACCEPT_PREDICTION).run(offerId);
	} catch (error) {
		logger.debug("Composer prediction acceptance could not be saved", { offerId, error: String(error) });
	}
}

export function closeSessionIndex(): void {
	closeHandle();
	failedPath = undefined;
}

function readSalvageable<T extends object>(source: Database, table: string, columns: string): T[] {
	try {
		return readSalvageableRows<T>(source, table, columns);
	} catch (error) {
		logger.warn("Session index salvage could not read table", { table, error: String(error) });
		return [];
	}
}

export function salvageSessionIndex(
	source: Database,
	target: Database,
): { titles: number; recaps: number; predictionOffers: number; predictionAccepts: number } {
	target.run(SESSION_INDEX_DDL);
	const titles = readSalvageable<{ session_id: unknown; title: unknown; updated_at: unknown }>(
		source,
		"session_titles",
		"session_id, title, updated_at",
	).filter(r => typeof r.session_id === "string" && typeof r.title === "string" && Number.isSafeInteger(r.updated_at));
	const recaps = readSalvageable<{ session_id: unknown; cwd: unknown; recap: unknown; created_at: unknown }>(
		source,
		"session_recaps",
		"session_id, cwd, recap, created_at",
	).filter(
		r =>
			typeof r.session_id === "string" &&
			typeof r.cwd === "string" &&
			typeof r.recap === "string" &&
			Number.isSafeInteger(r.created_at),
	);
	using upsertTitle = target.prepare(
		"INSERT INTO session_titles (session_id, title, updated_at) VALUES (?, ?, ?) ON CONFLICT(session_id) DO UPDATE SET title = excluded.title, updated_at = excluded.updated_at WHERE excluded.updated_at > session_titles.updated_at",
	);
	for (const r of titles) upsertTitle.run(r.session_id as string, r.title as string, r.updated_at as number);
	using insertRecap = target.prepare(
		"INSERT INTO session_recaps (session_id, cwd, recap, created_at) VALUES (?, ?, ?, ?)",
	);
	for (const r of recaps)
		insertRecap.run(r.session_id as string, r.cwd as string, r.recap as string, r.created_at as number);

	using exists = source.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?");
	let predictionOffers = 0;
	let predictionAccepts = 0;
	if (exists.get("composer_prediction_offers")) {
		const offers = readSalvageable<{
			id: unknown;
			session_path: unknown;
			session_id: unknown;
			turn_id: unknown;
			text: unknown;
		}>(source, "composer_prediction_offers", "id, session_path, session_id, turn_id, text");
		const accepts = new Set(
			exists.get("composer_prediction_accepts")
				? readSalvageable<{ offer_id: unknown }>(source, "composer_prediction_accepts", "offer_id").map(
						r => r.offer_id,
					)
				: [],
		);
		using insert = target.prepare<{ id: number }, [number, string, string, string, string]>(
			`INSERT INTO composer_prediction_offers (id, session_path, session_id, turn_id, text) VALUES (CASE WHEN EXISTS (SELECT 1 FROM composer_prediction_offers WHERE id = ?1) THEN NULL ELSE ?1 END, ?2, ?3, ?4, ?5) ${UPSERT_PREDICTION_OFFER}`,
		);
		using accept = target.prepare(ACCEPT_PREDICTION);
		for (const o of offers) {
			if (
				!Number.isSafeInteger(o.id) ||
				typeof o.session_path !== "string" ||
				typeof o.session_id !== "string" ||
				typeof o.turn_id !== "string" ||
				typeof o.text !== "string"
			) {
				continue;
			}
			const row = insert.get(o.id as number, o.session_path, o.session_id, o.turn_id, o.text)!;
			predictionOffers++;
			if (accepts.has(o.id)) {
				accept.run(row.id);
				predictionAccepts++;
			}
		}
	}
	return { titles: titles.length, recaps: recaps.length, predictionOffers, predictionAccepts };
}
