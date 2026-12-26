import { Database } from "bun:sqlite";
import * as fs from "node:fs";
import * as path from "node:path";
import { getHistoryDbPath, getStatsDbPath } from "@lina-agent-runtime/utils/dirs";
import { isBunTestRuntime } from "@lina-agent-runtime/utils/env";
import { readSessionHeaderIdSync, sessionIdFromContent } from "./session-header-id";

const STATS_SESSION_TABLES = [
	"messages",
	"user_messages",
	"tool_calls",
	"tool_approvals",
	"file_offsets",
	"session_rollup",
	"session_dirty",
	"spotlight_sessions",
	"spotlight_results",
	"spotlight_calls",
	"spotlight_requests",
	"spotlight_needs",
] as const;

const HISTORY_ID_TABLES = ["session_recaps", "session_titles", "composer_prediction_offers"] as const;

// Statements use `using`: unfinalized statements keep SQLite open on Windows.
function tableExists(db: Database, table: string): boolean {
	using stmt = db.prepare("SELECT 1 AS present FROM sqlite_master WHERE type IN ('table','view') AND name = ?");
	return (stmt.get(table) as { present?: number } | null)?.present === 1;
}

function tableHasColumn(db: Database, table: string, column: string): boolean {
	using stmt = db.prepare(`PRAGMA table_info(${table})`);
	return (stmt.all() as Array<{ name?: string | null }>).some(row => row.name === column);
}

function deleteHistoryRows(db: Database, sessionIds: string[]): void {
	const hasHistory = tableExists(db, "history") && tableHasColumn(db, "history", "session_id");
	const sideTables = HISTORY_ID_TABLES.filter(t => tableExists(db, t));
	if (!hasHistory && sideTables.length === 0) return;
	const hasFts = hasHistory && tableExists(db, "history_fts");
	using stack = new DisposableStack();
	const deleteHistory = hasHistory ? stack.use(db.prepare("DELETE FROM history WHERE session_id = ?")) : undefined;
	const deleteSides = sideTables.map(t => stack.use(db.prepare(`DELETE FROM ${t} WHERE session_id = ?`)));
	let deleted = 0;
	db.transaction((ids: string[]) => {
		for (const id of ids) {
			for (const stmt of deleteSides) stmt.run(id);
			if (deleteHistory) deleted += Number(deleteHistory.run(id).changes ?? 0);
		}
		if (deleted > 0 && hasFts) db.run("INSERT INTO history_fts(history_fts) VALUES('rebuild')");
	})(sessionIds);
}

/**
 * Half-open `session_file` range matches nested subagent files while keeping
 * the index usable (unlike `instr(session_file, ?) = 1`).
 */
function deleteStatsRowsForSession(db: Database, sessionPath: string): void {
	const tables = STATS_SESSION_TABLES.filter(t => tableExists(db, t) && tableHasColumn(db, t, "session_file"));
	if (tables.length === 0) return;
	using stack = new DisposableStack();
	const stmts = tables.map(t =>
		stack.use(db.prepare(`DELETE FROM ${t} WHERE session_file = ? OR (session_file >= ? AND session_file < ?)`)),
	);
	const suffix = sessionPath.endsWith(".jsonl.gz") ? 9 : 6;
	const prefix = `${sessionPath.slice(0, -suffix)}${path.sep}`;
	const end = `${prefix.slice(0, -1)}${String.fromCharCode(prefix.charCodeAt(prefix.length - 1) + 1)}`;
	db.transaction(() => {
		for (const stmt of stmts) stmt.run(sessionPath, prefix, end);
	})();
}

/**
 * Best-effort purge of `history.db` / `stats.db` rows for a deleted session.
 * Skips default user paths under bun test unless isolated via env or overrides.
 */
export function purgeDeletedSessionRows(
	sessionPath: string,
	options?: { sessionId?: string; content?: string; historyDbPath?: string; statsDbPath?: string },
): void {
	if (isBunTestRuntime() && !process.env.PI_CODING_AGENT_DIR && !options?.historyDbPath && !options?.statsDbPath) {
		return;
	}
	const resolvedId =
		options?.sessionId ??
		(options?.content ? sessionIdFromContent(options.content) : undefined) ??
		readSessionHeaderIdSync(sessionPath);
	const historyDbPath = options?.historyDbPath ?? getHistoryDbPath();
	try {
		if (resolvedId !== undefined && fs.existsSync(historyDbPath)) {
			const db = new Database(historyDbPath);
			try {
				db.run("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys=ON");
				deleteHistoryRows(db, [resolvedId]);
			} finally {
				db.close();
			}
		}
	} catch {}
	const statsDbPath = options?.statsDbPath ?? getStatsDbPath();
	try {
		if (fs.existsSync(statsDbPath)) {
			const db = new Database(statsDbPath);
			try {
				db.run("PRAGMA busy_timeout = 5000");
				deleteStatsRowsForSession(db, sessionPath);
			} finally {
				db.close();
			}
		}
	} catch {}
}
