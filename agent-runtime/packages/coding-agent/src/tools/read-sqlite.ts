import type { Database } from "bun:sqlite";
import type { AgentToolResult } from "@lina-agent-runtime/agent-core";
import { errorMessage } from "@lina-agent-runtime/utils";
import type { ToolSession } from "../sdk";
import type { ReadToolDetails } from "./details/read";
import { applyListLimit } from "./list-limit";
import type { LimitsInput } from "./output-meta";
import { resolveReadPath } from "./path-utils";
import { prependSuffixResolutionNotice, toReadTruncationStats } from "./read-format";
import {
	findSuffixMatchCached,
	isNotFoundError,
	isRemoteMountPath,
	type SuffixMatchCache,
} from "./read-path-resolution";
import * as sqlite from "./sqlite-reader";
import {
	DEFAULT_MAX_LINES,
	marginStart,
	MASK_MARGIN_BYTES,
	maskedParts,
	maskedWhole,
	NOT_SHOWN,
	truncateHead,
	truncateHeadBytes,
} from "./streaming-output";
import { ToolError, throwIfAborted } from "./tool-errors";
import { toolResult } from "./tool-result";

interface ResolvedSqliteReadPath {
	absolutePath: string;
	sqliteSubPath: string;
	queryString: string;
	suffixResolution?: { from: string; to: string };
}

/** Throws when the path cannot be stat'ed; a FIFO or device is never sniffed, since that can block. */
async function isSqliteRegularFile(absolutePath: string): Promise<boolean> {
	const stat = await Bun.file(absolutePath).stat();
	return stat.isFile() && (await sqlite.isSqliteFile(absolutePath));
}

export async function resolveSqliteReadPath(
	session: ToolSession,
	readPath: string,
	suffixCache: SuffixMatchCache,
	signal?: AbortSignal,
): Promise<ResolvedSqliteReadPath | null> {
	for (const { sqlitePath, subPath, queryString } of sqlite.parseSqlitePathCandidates(readPath)) {
		const absolutePath = await resolveReadPath(sqlitePath, session.cwd);
		try {
			if (await isSqliteRegularFile(absolutePath)) return { absolutePath, sqliteSubPath: subPath, queryString };
			continue;
		} catch (error) {
			if (!isNotFoundError(error) || isRemoteMountPath(absolutePath)) continue;
		}
		const suffixMatch = await findSuffixMatchCached(session, suffixCache, sqlitePath, signal);
		if (!suffixMatch) continue;
		try {
			if (await isSqliteRegularFile(suffixMatch.absolutePath)) {
				return {
					absolutePath: suffixMatch.absolutePath,
					sqliteSubPath: subPath,
					queryString,
					suffixResolution: { from: sqlitePath, to: suffixMatch.displayPath },
				};
			}
		} catch (retryError) {
			if (!isNotFoundError(retryError)) throw retryError;
		}
	}

	// A SQLite file without a database extension is recognized by its header alone.
	for (const candidate of sqlite.parseSqliteSelectorBoundaryCandidates(readPath)) {
		const absolutePath = await resolveReadPath(candidate.sqlitePath, session.cwd);
		if (!(await isSqliteRegularFile(absolutePath).catch(() => false))) continue;
		return { absolutePath, sqliteSubPath: candidate.subPath, queryString: candidate.queryString };
	}
	return null;
}

/**
 * `rows` with every text cell, and the names of the `columns`, as the host masks them whole: a table shows only their
 * start. The rows keep the real names as keys, since two names can be masked to the same text.
 */
async function maskedTable(
	session: ToolSession,
	columns: readonly string[],
	rows: Record<string, unknown>[],
	dbPath: string,
): Promise<{ names: string[]; rows: Record<string, unknown>[] }> {
	const cells = rows.flatMap(row => Object.values(row).filter(value => typeof value === "string"));
	const parts = [...columns, ...cells].map(cell => {
		const text = truncateHeadBytes(cell, 2 * MASK_MARGIN_BYTES).text;
		return { text, to: text.length < cell.length ? marginStart(text) : undefined };
	});
	const masked = await maskedParts(session, parts, [dbPath]);
	let next = 0;
	const shown = (value: unknown) => (typeof value === "string" ? (masked[next++]?.text ?? NOT_SHOWN) : value);
	return {
		names: columns.map(column => shown(column) as string),
		rows: rows.map(row => Object.fromEntries(Object.entries(row).map(([column, value]) => [column, shown(value)]))),
	};
}

/** The table list of a database with its names as the host masks them whole. */
export async function maskedTableList(
	session: ToolSession,
	tables: readonly sqlite.SqliteTableSummary[],
	files?: readonly string[],
): Promise<string> {
	const names = await maskedParts(
		session,
		tables.map(table => ({ text: table.name })),
		files,
	);
	return sqlite.renderTableList(tables.map((table, index) => ({ ...table, name: names[index]?.text ?? NOT_SHOWN })));
}

/** Renders every selector but the table listing, which is truncated and limit-flagged separately. */
async function renderSelection(
	session: ToolSession,
	db: Database,
	selector: Exclude<sqlite.SqliteSelector, { kind: "list" }>,
	dbPath: string,
): Promise<string> {
	switch (selector.kind) {
		case "schema": {
			const { table, sampleLimit } = selector;
			const sample = sqlite.queryRows(db, table, { limit: sampleLimit, offset: 0 });
			const schema = await maskedWhole(session, sqlite.getTableSchema(db, table), [dbPath]);
			const output = sqlite.renderSchema(schema, {
				columns: sample.columns,
				...(await maskedTable(session, sample.columns, sample.rows, dbPath)),
			});
			const remaining = sqlite.formatRemainingRows(sample.totalCount, sample.rows.length);
			if (remaining === null) return output;
			return `${output}\n[${remaining}; append :${table}?limit=20&offset=${sample.rows.length} to the database path to continue]`;
		}
		case "row": {
			const { table, key } = selector;
			const lookup = sqlite.resolveTableRowLookup(db, table);
			const row =
				lookup.kind === "pk" ? sqlite.getRowByKey(db, table, lookup, key) : sqlite.getRowByRowId(db, table, key);
			if (row) {
				const { names, rows } = await maskedTable(session, Object.keys(row), [row], dbPath);
				return sqlite.renderRow(rows[0]!, names);
			}
			return `No row found in table '${table}' for key '${key}'.`;
		}
		case "query": {
			const { table, offset, limit, where, order } = selector;
			const { columns, rows, totalCount } = sqlite.queryRows(db, table, selector);
			const masked = await maskedTable(session, columns, rows, dbPath);
			return sqlite.renderTable(columns, masked.rows, {
				names: masked.names,
				totalCount,
				offset,
				limit,
				table,
				dbPath,
				where,
				order,
			});
		}
		case "raw": {
			const { sql, page } = selector;
			const result = sqlite.executeReadQuery(db, sql, page);
			const masked = await maskedTable(session, result.columns, result.rows, dbPath);
			const output = sqlite.renderTable(result.columns, masked.rows, {
				names: masked.names,
				totalCount: { kind: "exact", rows: result.rows.length },
				offset: 0,
				limit: result.rows.length || DEFAULT_MAX_LINES,
				table: "query",
				dbPath,
			});
			if (!result.truncated) return output;
			if (!page) {
				return `${output}\n[Output capped at ${sqlite.MAX_RAW_QUERY_ROWS} rows; add a LIMIT/OFFSET clause to the query to page through more]`;
			}
			const offset = String(page.offset + result.rows.length);
			const next = new URLSearchParams({ q: sql, limit: String(page.limit), offset });
			return `${output}\n[More rows; append ?${next} to the database path to continue]`;
		}
	}
}

/** Head-truncates a listing to the output budget, recording the truncation on `details`. */
export function headTruncatedResult(
	details: ReadToolDetails,
	text: string,
	sourcePath: string,
	limits?: LimitsInput,
): AgentToolResult<ReadToolDetails> {
	const truncation = truncateHead(text, { maxLines: Number.MAX_SAFE_INTEGER });
	const resultBuilder = toolResult<ReadToolDetails>(details).text(truncation.content).sourcePath(sourcePath);
	if (limits) resultBuilder.limits(limits);
	if (truncation.truncated) {
		details.truncation = toReadTruncationStats(truncation);
		resultBuilder.truncation(truncation, { direction: "head" });
	}
	return resultBuilder.done();
}

export async function readSqlite(
	session: ToolSession,
	resolvedSqlitePath: ResolvedSqliteReadPath,
	signal?: AbortSignal,
): Promise<AgentToolResult<ReadToolDetails>> {
	throwIfAborted(signal);
	const { absolutePath, suffixResolution } = resolvedSqlitePath;
	const selector = sqlite.parseSqliteSelector(resolvedSqlitePath.sqliteSubPath, resolvedSqlitePath.queryString);
	const details: ReadToolDetails = { resolvedPath: absolutePath, suffixResolution };

	let db: Database | null = null;
	try {
		db = await sqlite.openSqliteReadConnection(absolutePath);
		throwIfAborted(signal);
		if (selector.kind !== "list") {
			const output = await renderSelection(session, db, selector, absolutePath);
			return toolResult<ReadToolDetails>(details)
				.text(prependSuffixResolutionNotice(output, suffixResolution))
				.sourcePath(absolutePath)
				.done();
		}
		const listLimit = applyListLimit(sqlite.listTables(db), { limit: 500 });
		const tables = await maskedTableList(session, listLimit.items, [absolutePath]);
		const output = prependSuffixResolutionNotice(tables, suffixResolution);
		return headTruncatedResult(details, output, absolutePath, { resultLimit: listLimit.meta.resultLimit?.reached });
	} catch (error) {
		if (error instanceof ToolError) throw error;
		throw new ToolError(errorMessage(error));
	} finally {
		db?.close();
	}
}
