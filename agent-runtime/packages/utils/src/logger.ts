/** Centralized logger: lazy rotating per-PID file sink with batching and immediate warn/error flush. */
import type * as asyncHooksMod from "node:async_hooks";
import * as fs from "node:fs";
import type * as osMod from "node:os";
import type * as pathMod from "node:path";
import type * as utilTypesMod from "node:util/types";
import type * as dirsMod from "./dirs";
import { localDay, pad2, RotatingFileSink } from "./logger/rotating-file";
import type * as pidMod from "./pid";
import type * as sanitizeTextMod from "./sanitize-text";
import type * as terminalOutputGuardMod from "./terminal-output-guard";
import type * as timingBufferMod from "./timing-buffer";
import type { ModuleLoadEvent } from "./timing-buffer";

const EOL = process.platform === "win32" ? "\r\n" : "\n";

type AsyncLocalStorageCtor = typeof asyncHooksMod.AsyncLocalStorage;
type AsyncLocalStorageLike<T> = asyncHooksMod.AsyncLocalStorage<T>;

export type LogLevel = "error" | "warn" | "info" | "debug";

export interface LogEvent {
	readonly level: LogLevel;
	readonly message: string;
	readonly context: Record<string, unknown> | undefined;
	readonly timestamp: Date;
}

export type LogSink = (event: LogEvent) => void;

export interface LogForwarder {
	emit(event: LogEvent): void;
	flush(): void;
}

const logSinks = new Set<LogSink>();
let logForwarder: LogForwarder | undefined;

export function setLogForwarder(forwarder: LogForwarder | undefined): void {
	logForwarder = forwarder;
}

export function emitForeign(event: LogEvent): void {
	const forwarder = logForwarder;
	if (forwarder) {
		try {
			forwarder.emit(event);
		} catch {}
		return;
	}
	try {
		emitLocally(event.level, event.message, event.context, event.timestamp);
	} catch {}
	dispatchToSinks(event);
}

function forwardRecord(
	forwarder: LogForwarder,
	level: LogLevel,
	message: string,
	context: Record<string, unknown> | undefined,
): void {
	try {
		forwarder.emit({ level, message, context: forwardableContext(context), timestamp: new Date() });
	} catch {}
}

function mergeScopedContext(context: Record<string, unknown> | undefined): Record<string, unknown> | undefined {
	const scoped = contextEntered ? logContextStorage!.getStore() : undefined;
	if (!scoped) return context;
	try {
		return { ...scoped, ...context };
	} catch {
		return context;
	}
}

function forwardableContext(context: Record<string, unknown> | undefined): Record<string, unknown> | undefined {
	const merged = mergeScopedContext(context instanceof Error ? errorToRecord(context) : context);
	if (merged === undefined) return undefined;
	try {
		errorScanLeft = ERROR_SCAN_BUDGET;
		const parsed: unknown = JSON.parse(
			hasErrorValue(merged) ? JSON.stringify(merged, jsonReplacer) : JSON.stringify(merged),
		);
		return parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)
			? (parsed as Record<string, unknown>)
			: undefined;
	} catch {
		return undefined;
	}
}

export function registerLogSink(sink: LogSink): () => void {
	logSinks.add(sink);
	return () => {
		logSinks.delete(sink);
	};
}

function emitToSinks(level: LogLevel, message: string, context: Record<string, unknown> | undefined): void {
	if (logSinks.size === 0) return;
	dispatchToSinks({ level, message, context: mergeScopedContext(context), timestamp: new Date() });
}

function dispatchToSinks(event: LogEvent): void {
	if (logSinks.size === 0) return;
	for (const sink of logSinks) {
		try {
			sink(event);
		} catch {}
	}
}

const PROCESS_LOG_PATTERN = /^omp\.(\d{4}-\d{2}-\d{2})\.(\d+)\.log(?:\.(\d+))?$/;
const PROCESS_AUDIT_PATTERN = /^\.omp\.(\d+)-audit\.json$/;
const LEGACY_LOG_PATTERN = /^omp\.(\d{4}-\d{2}-\d{2})\.log(?:\.\d+)?(?:\.gz)?$/;
const LEGACY_AUDIT_PATTERN = /^\.[0-9a-f]{8,}-audit\.json$/;
const RETAINED_STALE_LOGS_PER_PROCESS_DAY = 1;
const RETAINED_STALE_LOG_DAYS = 5;

async function pruneStaleProcessLogs(dir: string): Promise<void> {
	let entries: fs.Dirent[];
	try {
		entries = await fs.promises.readdir(dir, { withFileTypes: true });
	} catch {
		return;
	}
	const path = require("node:path") as typeof pathMod;
	const { isPidAlive } = require("./pid") as typeof pidMod;
	const current = new Date();
	const currentDate = localDay(current);
	const cutoff = new Date(current);
	cutoff.setDate(cutoff.getDate() - (RETAINED_STALE_LOG_DAYS - 1));
	const cutoffDate = localDay(cutoff);
	cutoff.setHours(0, 0, 0, 0);
	const cutoffMs = cutoff.getTime();

	const logsByProcessDay = new Map<string, string | string[]>();
	for (const entry of entries) {
		if (!entry.isFile()) continue;
		const name = entry.name;
		const log = PROCESS_LOG_PATTERN.exec(name);
		if (log) {
			const day = log[1]!;
			if (day < cutoffDate || day > currentDate) {
				if (!isPidAlive(Number(log[2]))) await removeBestEffort(path.join(dir, name));
				continue;
			}
			const base = log[3] ? name.slice(0, -log[3].length - 1) : name;
			const previous = logsByProcessDay.get(base);
			if (previous === undefined) logsByProcessDay.set(base, name);
			else if (typeof previous === "string") logsByProcessDay.set(base, [previous, name]);
			else previous.push(name);
			continue;
		}
		const audit = PROCESS_AUDIT_PATTERN.exec(name);
		if (audit) {
			if (!isPidAlive(Number(audit[1]))) await removeBestEffort(path.join(dir, name));
			continue;
		}
		const legacy = LEGACY_LOG_PATTERN.exec(name);
		if (legacy) {
			if (legacy[1]! < cutoffDate) await removeBestEffort(path.join(dir, name));
		} else if (LEGACY_AUDIT_PATTERN.test(name)) {
			const file = path.join(dir, name);
			try {
				if ((await fs.promises.stat(file)).mtimeMs < cutoffMs) await removeBestEffort(file);
			} catch {}
		}
	}

	for (const [base, names] of logsByProcessDay) {
		if (typeof names === "string" || names.length <= RETAINED_STALE_LOGS_PER_PROCESS_DAY) continue;
		const pid = Number(PROCESS_LOG_PATTERN.exec(base)![2]);
		if (isPidAlive(pid)) continue;
		const ranked: Array<{ path: string; mtimeMs: number; rollover: number }> = [];
		for (const name of names) {
			const file = path.join(dir, name);
			try {
				const { mtimeMs } = await fs.promises.stat(file);
				ranked.push({ path: file, mtimeMs, rollover: Number(name.slice(base.length + 1)) });
			} catch {}
		}
		ranked.sort(
			(a, b) => b.mtimeMs - a.mtimeMs || b.rollover - a.rollover || (a.path < b.path ? -1 : a.path > b.path ? 1 : 0),
		);
		for (let i = RETAINED_STALE_LOGS_PER_PROCESS_DAY; i < ranked.length; i++) {
			if (isPidAlive(pid)) break;
			await removeBestEffort(ranked[i]!.path);
		}
	}
}

async function removeBestEffort(filePath: string): Promise<void> {
	try {
		await fs.promises.unlink(filePath);
	} catch {}
}

const scheduledPruneDirs = new Set<string>();

function schedulePruneStaleProcessLogs(dir: string): void {
	if (scheduledPruneDirs.has(dir)) return;
	scheduledPruneDirs.add(dir);
	const immediate = setImmediate(async () => {
		try {
			await pruneStaleProcessLogs(dir);
		} finally {
			scheduledPruneDirs.delete(dir);
		}
	});
	immediate.unref();
}

function ensureDir(dir: string): string {
	if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
	return dir;
}

function jsonReplacer(_key: string, value: unknown): unknown {
	return value instanceof Error ? errorToRecord(value) : value;
}

function errorToRecord(value: Error): Record<string, unknown> {
	const out: Record<string, unknown> = { name: value.name, message: value.message, stack: value.stack };
	const errAsRecord = value as unknown as Record<string, unknown>;
	for (const k in errAsRecord) out[k] = errAsRecord[k];
	if (value.cause !== undefined) out.cause = value.cause;
	return out;
}

const ERROR_SCAN_BUDGET = 128;
let errorScanLeft = 0;

/** Recursive Error/toJSON check without `Object.values` or stack array allocations. */
function hasErrorValue(value: unknown): boolean {
	if (value === null || typeof value !== "object") return false;
	if (value instanceof Error || --errorScanLeft < 0) return true;
	if (value instanceof Date) return false;
	if ("toJSON" in value && typeof (value as { toJSON?: unknown }).toJSON === "function") return true;
	if (Array.isArray(value)) {
		for (let i = 0; i < value.length; i++) if (hasErrorValue(value[i])) return true;
		return false;
	}
	const rec = value as Record<string, unknown>;
	for (const key in rec) if (Object.hasOwn(rec, key) && hasErrorValue(rec[key])) return true;
	return false;
}

let msTable: string[] | undefined;

function getMsTable(): string[] {
	return (msTable ??= Array.from({ length: 1000 }, (_, i) => (i < 10 ? `00${i}` : i < 100 ? `0${i}` : `${i}`)));
}

let cachedSec = -1;
let cachedPid = -1;
let cachedEnvTz: string | undefined;
let cachedDay = "";
let cachedPrefix = "";
let cachedTz = "";
const cachedMid = ["", "", "", ""];

function formatDatePrefix(date: Date): { day: string; prefix: string; tz: string } {
	const day = localDay(date);
	const year = date.getFullYear();
	const isoDay =
		year >= 1000 ? day : `${String(year).padStart(4, "0")}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
	const prefix = `${isoDay}T${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}.`;
	const offsetMinutes = -date.getTimezoneOffset();
	const abs = offsetMinutes < 0 ? -offsetMinutes : offsetMinutes;
	const tz = `${offsetMinutes >= 0 ? "+" : "-"}${pad2(Math.floor(abs / 60))}:${pad2(abs % 60)}`;
	return { day, prefix, tz };
}

function refreshClockCache(ms: number, sec: number, pid: number, envTz: string | undefined): void {
	const { day, prefix, tz } = formatDatePrefix(new Date(ms));
	cachedDay = day;
	cachedPrefix = prefix;
	cachedTz = tz;
	const levels: readonly LogLevel[] = ["error", "warn", "info", "debug"];
	for (let i = 0; i < 4; i++) cachedMid[i] = `${tz}","level":"${levels[i]}","pid":${pid},"message":`;
	cachedSec = sec;
	cachedPid = pid;
	cachedEnvTz = envTz;
}

function formatTimestampMs(ms: number): string {
	if (!Number.isFinite(ms)) {
		const date = new Date(ms);
		const { prefix, tz } = formatDatePrefix(date);
		return `${prefix}${String(date.getMilliseconds()).padStart(3, "0")}${tz}`;
	}
	const sec = Math.floor(ms / 1000);
	const msPart = getMsTable()[(ms - sec * 1000) | 0]!;
	if (sec === cachedSec && process.pid === cachedPid && process.env.TZ === cachedEnvTz) {
		return `${cachedPrefix}${msPart}${cachedTz}`;
	}
	const { prefix, tz } = formatDatePrefix(new Date(ms));
	return `${prefix}${msPart}${tz}`;
}

const FORMAT_TOKEN_PATTERN = /%[scdjifoO%]/;

let lazyAsyncLocalStorage: AsyncLocalStorageCtor | undefined;
let logContextStorage: AsyncLocalStorageLike<Readonly<Record<string, unknown>>> | undefined;
// Monotonic latch: async work started inside withContext keeps its ALS store after sync return.
let contextEntered = false;

function getAsyncLocalStorageCtor(): AsyncLocalStorageCtor {
	lazyAsyncLocalStorage ??= (require("node:async_hooks") as typeof asyncHooksMod).AsyncLocalStorage;
	return lazyAsyncLocalStorage;
}

function getLogContextStorage(): AsyncLocalStorageLike<Readonly<Record<string, unknown>>> {
	return (logContextStorage ??= new (getAsyncLocalStorageCtor())());
}

export function withContext<T>(context: Readonly<Record<string, unknown>>, fn: () => T): T {
	contextEntered = true;
	return getLogContextStorage().run(context, fn);
}

export function withoutContext<T>(fn: () => T): T {
	if (!contextEntered) return fn();
	return getLogContextStorage().exit(fn);
}

const FILE_FLUSH_INTERVAL_MS = 1_000;
const FILE_FLUSH_BYTES = 64 * 1024;
let exitFlushInstalled = false;
let exiting = false;

function flushOnExit(): void {
	exiting = true;
	flush();
}

function makeFileTransport(dir?: string): RotatingFileSink {
	const resolvedDir = dir ?? (require("./dirs") as typeof dirsMod).getLogsDir();
	const logsDir = ensureDir(resolvedDir);
	schedulePruneStaleProcessLogs(logsDir);
	if (!exitFlushInstalled) {
		exitFlushInstalled = true;
		process.on("exit", flushOnExit);
	}
	return new RotatingFileSink({
		directory: logsDir,
		filenamePrefix: "omp",
		filenameSuffix: String(process.pid),
		maxBytes: 10 * 1024 * 1024,
		maxFiles: 5,
		batch: { intervalMs: FILE_FLUSH_INTERVAL_MS, maxBytes: FILE_FLUSH_BYTES },
		onRotate: filePath => {
			(require("./terminal-output-guard") as typeof terminalOutputGuardMod).setTerminalOutputRedirectTarget(
				filePath,
			);
		},
	});
}

const LOG_LEVEL_RANK: Record<LogLevel, number> = { error: 0, warn: 1, info: 2, debug: 3 };
const IMMEDIATE_FLUSH_RANK = LOG_LEVEL_RANK.warn;

function resolveLevelRank(): number {
	const requested = process.env.OMP_LOG_LEVEL?.trim().toLowerCase();
	return requested && Object.hasOwn(LOG_LEVEL_RANK, requested)
		? LOG_LEVEL_RANK[requested as LogLevel]
		: LOG_LEVEL_RANK.debug;
}

export function flush(): void {
	try {
		if (logForwarder) logForwarder.flush();
		else activeTransports?.file?.flush();
	} catch {}
}

let transportOpts: { console?: boolean; file?: boolean | string } = { file: true };

interface LocalTransports {
	readonly file: RotatingFileSink | undefined;
	readonly console: boolean;
	readonly levelRank: number;
}

let activeTransports: LocalTransports | undefined;

export function currentLogFile(): string | undefined {
	return activeTransports?.file?.currentPath;
}

function buildTransports(opts: { console?: boolean; file?: boolean | string }): LocalTransports {
	return {
		file: opts.file ? makeFileTransport(typeof opts.file === "string" ? opts.file : undefined) : undefined,
		console: opts.console === true,
		levelRank: resolveLevelRank(),
	};
}

function copyLogFields(
	src: Readonly<Record<string, unknown>>,
	entry: Record<string, unknown>,
	override?: Readonly<Record<string, unknown>>,
): boolean {
	let needsReplacer = false;
	for (const key in src) {
		if (!Object.hasOwn(src, key) || key === "level" || key === "timestamp" || key === "message") continue;
		const v = src[key];
		const overridden = override !== undefined && Object.hasOwn(override, key);
		// Assigning `entry["__proto__"]` runs the prototype setter instead of creating an own property, so skip scanning it.
		if (key === "__proto__") {
			entry[key] = v;
			if (
				!overridden &&
				!needsReplacer &&
				(entry instanceof Error || typeof (entry as { toJSON?: unknown }).toJSON === "function")
			) {
				needsReplacer = true;
			}
			continue;
		}
		if (
			!overridden &&
			!needsReplacer &&
			((typeof v === "object" && v !== null) || (key === "toJSON" && typeof v === "function"))
		) {
			needsReplacer = key === "toJSON" || hasErrorValue(v);
		}
		entry[key] = v;
	}
	return needsReplacer;
}

const PROCESS_PID = process.pid;

function emitLocally(
	level: LogLevel,
	message: string,
	context: Record<string, unknown> | undefined,
	foreignTimestamp?: Date,
): void {
	const transports = (activeTransports ??= buildTransports(transportOpts));
	const rank = LOG_LEVEL_RANK[level];
	if (rank > transports.levelRank || (!transports.file && !transports.console)) return;

	const nowMs = Date.now();
	const nowSec = Math.floor(nowMs / 1000);
	const envTz = process.env.TZ;
	if (nowSec !== cachedSec || PROCESS_PID !== cachedPid || envTz !== cachedEnvTz) {
		refreshClockCache(nowMs, nowSec, PROCESS_PID, envTz);
	}
	const day = cachedDay;
	const msPart = (msTable ?? getMsTable())[(nowMs - nowSec * 1000) | 0]!;

	const scoped = foreignTimestamp === undefined && contextEntered ? logContextStorage!.getStore() : undefined;
	const metadata =
		context !== undefined &&
		context !== null &&
		typeof context === "object" &&
		(message.indexOf("%") === -1 || !FORMAT_TOKEN_PATTERN.test(message))
			? context
			: undefined;

	let line: string;
	if (scoped === undefined && metadata === undefined) {
		const header =
			foreignTimestamp === undefined
				? `{"timestamp":"${cachedPrefix}${msPart}${cachedMid[rank]}`
				: `{"timestamp":"${formatTimestampMs(foreignTimestamp.getTime())}","level":"${level}","pid":${PROCESS_PID},"message":`;
		line = `${header}${JSON.stringify(message)}}`;
	} else {
		const timestamp =
			foreignTimestamp === undefined
				? `${cachedPrefix}${msPart}${cachedTz}`
				: formatTimestampMs(foreignTimestamp.getTime());
		const entry: Record<string, unknown> = {
			timestamp,
			level,
			pid: PROCESS_PID,
			message: metadata?.message ? `${message} ${metadata.message}` : message,
		};
		errorScanLeft = ERROR_SCAN_BUDGET;
		let needsReplacer = scoped ? copyLogFields(scoped, entry, metadata) : false;
		if (metadata) {
			if (copyLogFields(metadata, entry)) needsReplacer = true;
			// Non-enumerable Error fields when an Error is passed directly as metadata.
			if (metadata.stack) {
				if (!needsReplacer && typeof metadata.stack === "object") needsReplacer = hasErrorValue(metadata.stack);
				entry.stack = metadata.stack;
			}
			if (metadata.cause) {
				if (!needsReplacer && typeof metadata.cause === "object") {
					needsReplacer = hasErrorValue(metadata.cause);
				}
				entry.cause = metadata.cause;
			}
		}
		line = needsReplacer ? JSON.stringify(entry, jsonReplacer) : JSON.stringify(entry);
	}

	transports.file?.write(line, rank <= IMMEDIATE_FLUSH_RANK || exiting, day);
	if (transports.console) fs.writeSync(1, `${line}${EOL}`);
}

export function setTransports(opts: { console?: boolean; file?: boolean | string }): void {
	transportOpts = opts;
	if (!activeTransports) return;
	const previousTransports = activeTransports;
	activeTransports = { file: undefined, console: false, levelRank: previousTransports.levelRank };
	previousTransports.file?.close();
	activeTransports = buildTransports(opts);
}

function logRecord(level: LogLevel, message: string, context?: Record<string, unknown>): void {
	if (logForwarder) return forwardRecord(logForwarder, level, message, context);
	try {
		emitLocally(level, message, context);
	} catch {}
	emitToSinks(level, message, context);
}

export function error(message: string, context?: Record<string, unknown>): void {
	logRecord("error", message, context);
}

export function warn(message: string, context?: Record<string, unknown>): void {
	logRecord("warn", message, context);
}

export function info(message: string, context?: Record<string, unknown>): void {
	logRecord("info", message, context);
}

export function debug(message: string, context?: Record<string, unknown>): void {
	logRecord("debug", message, context);
}

export function startupMarker(text: string): void {
	if (!process.env.PI_DEBUG_STARTUP) return;
	try {
		fs.writeSync(2, `[startup] ${text}\n`);
	} catch {}
}

const LOGGED_TIMING_THRESHOLD_MS = 0.5;

interface Span {
	op: string;
	start: number;
	end?: number;
	parent?: Span;
	children: Span[];
	point?: boolean;
}
let spanStorage: AsyncLocalStorageLike<Span> | undefined;
let gRootSpan: Span | undefined;
let gRecordTimings = false;
let observedModules: ModuleLoadEvent[] = [];

function getSpanStorage(): AsyncLocalStorageLike<Span> {
	return (spanStorage ??= new (getAsyncLocalStorageCtor())());
}

function loadTimingBuffer(): typeof timingBufferMod {
	return require("./timing-buffer") as typeof timingBufferMod;
}

export function shouldExitAfterTimings(): boolean {
	const { timingModeIncludes } = loadTimingBuffer();
	return timingModeIncludes("x") || timingModeIncludes("full");
}

export function printTimings(endpoint = "report snapshot"): void {
	const snapshot = performance.now();
	const root = gRootSpan;
	if (!root) {
		console.error("\n--- Startup Timings ---\n(no markers)\n");
		return;
	}
	const { drainModuleLoadEvents, timingModeIncludes } = loadTimingBuffer();
	const lines = [
		"",
		"--- Startup timings (wall clock; overlapping rows are not additive) ---",
		`Before app timing: ${fmtMs(root.start)} (not attributed)`,
	];
	const minimum = timingModeIncludes("full") ? 0 : LOGGED_TIMING_THRESHOLD_MS;
	for (const child of root.children) printSpan(child, snapshot, minimum, 0, lines);

	const window = snapshot - root.start;
	const covered = descendantCoverage(root, snapshot);
	lines.push(`App timing window: ${fmtMs(window)} (${fmtMs(covered)} in spans; ${fmtMs(window - covered)} unmarked)`);
	const events = drainModuleLoadEvents();
	for (const event of events) observedModules.push(event);
	if (observedModules.length > 0) printModuleTimings(observedModules, lines);
	else if (timingModeIncludes("modules") || timingModeIncludes("full"))
		lines.push("Modules: no completed instrumented TS/TSX modules observed");
	lines.push(
		`Total: ${snapshot.toFixed(1)}ms (Bun process clock → ${endpoint})`,
		"--------------------------------------",
		"",
	);
	console.error(lines.join("\n"));
}

export function startTiming(): void {
	if (gRecordTimings) return;
	gRootSpan = { op: "(root)", start: performance.now(), parent: undefined, children: [] };
	gRecordTimings = true;
}

export function timingPath(file: string, cwd = process.cwd()): string {
	const os = require("node:os") as typeof osMod;
	const path = require("node:path") as typeof pathMod;
	const { sanitizeText } = require("./sanitize-text") as typeof sanitizeTextMod;
	const home = os.homedir();
	const label = file.startsWith(`${cwd}${path.sep}`)
		? file.slice(cwd.length + 1)
		: file.startsWith(`${home}${path.sep}`)
			? `~${file.slice(home.length)}`
			: file;
	return JSON.stringify(sanitizeText(label));
}

export function endTiming(): void {
	gRootSpan = undefined;
	gRecordTimings = false;
	observedModules = [];
	loadTimingBuffer().stopModuleLoadTiming();
}

export function openSpanPath(): string[] {
	const ops: string[] = [];
	for (let node = gRootSpan; node;) {
		const next = node.children.findLast(child => child.end === undefined);
		if (!next) break;
		ops.push(next.op);
		node = next;
	}
	return ops;
}

interface Interval {
	start: number;
	end: number;
}

function coveredWall(intervals: Interval[]): number {
	intervals.sort((a, b) => a.start - b.start);
	let covered = 0;
	let until = -Infinity;
	for (const { start, end } of intervals) {
		if (end <= start || end <= until) continue;
		covered += end - Math.max(start, until);
		until = end;
	}
	return covered;
}

function descendantCoverage(span: Span, snapshot: number): number {
	const intervals: Interval[] = [];
	const end = span.end ?? snapshot;
	const collect = (children: readonly Span[]): void => {
		for (const child of children) {
			if (child.point || child.start >= end) continue;
			intervals.push({ start: Math.max(span.start, child.start), end: Math.min(end, child.end ?? snapshot) });
			if (child.children.length) collect(child.children);
		}
	};
	collect(span.children);
	return coveredWall(intervals);
}

function fmtMs(ms: number): string {
	return `${ms.toFixed(ms < 1 ? 2 : ms < 100 ? 1 : 0)}ms`;
}

function printSpan(span: Span, snapshot: number, minimum: number, depth: number, lines: string[]): void {
	const indent = "  ".repeat(depth);
	if (span.point) {
		lines.push(`${indent}• ${span.op} @${fmtMs(span.start)}`);
		return;
	}
	const duration = (span.end ?? snapshot) - span.start;
	if (duration < minimum && span.end !== undefined && span.children.length === 0) return;
	const unmarked = span.children.length
		? ` (${fmtMs(duration - descendantCoverage(span, snapshot))} outside child spans)`
		: "";
	const overlap = isParallel(span, snapshot) ? " [overlaps sibling]" : "";
	const open = span.end === undefined ? " [open at snapshot]" : "";
	lines.push(`${indent}${span.op}: ${fmtMs(duration)}${unmarked}${overlap}${open} @${fmtMs(span.start)}`);
	for (const child of span.children) printSpan(child, snapshot, minimum, depth + 1, lines);
}

const MODULE_TOP = 10;

function printModuleTimings(events: readonly ModuleLoadEvent[], lines: string[]): void {
	const { timingModeIncludes } = loadTimingBuffer();
	const reads = coveredWall(events.map(event => ({ start: event.readStart, end: event.readEnd })));
	const bodies = coveredWall(events.map(event => ({ start: event.bodyStart, end: event.bodyEnd })));
	lines.push(
		`Modules (instrumented; ${events.length} completed TS/TSX evaluations):`,
		`  Source reads: ${fmtMs(reads)} covered; evaluation including top-level await: ${fmtMs(bodies)} covered.`,
		"  Separate wall intervals; may overlap app spans and each other. Linking and dependency waits are not measured.",
	);
	const ranked = [...events].sort((a, b) => b.bodyEnd - b.bodyStart - (a.bodyEnd - a.bodyStart));
	const limit = timingModeIncludes("full") ? ranked.length : Math.min(MODULE_TOP, ranked.length);
	for (let i = 0; i < limit; i++) {
		const event = ranked[i];
		lines.push(
			`  ${timingPath(event.path)}: eval ${fmtMs(event.bodyEnd - event.bodyStart)}, read ${fmtMs(event.readEnd - event.readStart)}`,
		);
	}
	if (limit < ranked.length) lines.push(`  … ${ranked.length - limit} more (PI_TIMING=full to show all)`);
}

function isParallel(span: Span, snapshot: number): boolean {
	const end = span.end ?? snapshot;
	if (!span.parent || span.start >= end) return false;
	return span.parent.children.some(
		sibling =>
			sibling !== span &&
			!sibling.point &&
			sibling.start < (sibling.end ?? snapshot) &&
			sibling.start < end &&
			span.start < (sibling.end ?? snapshot),
	);
}

export function time(op: string): void;
export function time<T, A extends unknown[]>(op: string, fn: (...args: A) => T, ...args: A): T;
export function time<T, A extends unknown[]>(op: string, fn?: (...args: A) => T, ...args: A): T | undefined {
	const recording = gRecordTimings && gRootSpan !== undefined;
	if (fn === undefined) {
		startupMarker(op);
		if (!recording) return undefined as T;
		const parent = getSpanStorage().getStore() ?? gRootSpan!;
		const now = performance.now();
		parent.children.push({ op, start: now, end: now, parent, children: [], point: true });
		return undefined as T;
	}
	if (!recording && !process.env.PI_DEBUG_STARTUP) return fn(...args);

	startupMarker(`${op}:start`);
	let span: Span | undefined;
	if (recording) {
		const parent = getSpanStorage().getStore() ?? gRootSpan!;
		span = { op, start: performance.now(), parent, children: [] };
		parent.children.push(span);
	}
	const finish = (ok: boolean): void => {
		if (span) span.end = performance.now();
		startupMarker(ok ? `${op}:done` : `${op}:fail`);
	};
	try {
		const result = span ? getSpanStorage().run(span, () => fn(...args)) : fn(...args);
		const { isPromise } = require("node:util/types") as typeof utilTypesMod;
		if (isPromise(result)) {
			return result.then(
				value => {
					finish(true);
					return value;
				},
				error => {
					finish(false);
					throw error;
				},
			) as T;
		}
		finish(true);
		return result;
	} catch (error) {
		finish(false);
		throw error;
	}
}
