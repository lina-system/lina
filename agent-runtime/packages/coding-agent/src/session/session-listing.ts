import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import type { Message } from "@lina-agent-runtime/ai";
import { getSessionsDir } from "@lina-agent-runtime/utils/dirs";
import { hasFsCode, isEacces, isEnoent, isEnotdir } from "@lina-agent-runtime/utils/fs-error";
import * as logger from "@lina-agent-runtime/utils/logger";
import { LRUCache } from "@lina-agent-runtime/utils/lru";
import { parseJsonlLenient } from "@lina-agent-runtime/utils/stream";
import { singleLine, stripControl } from "@lina-agent-runtime/utils/text-helpers";
import { toError } from "@lina-agent-runtime/utils/type-guards";
import { recordText } from "./conversation-tree";
import {
	parseSessionForkTrigger,
	parseSessionOrigin,
	type SessionForkTrigger,
	type SessionOrigin,
} from "./session-entries";
import { listSessionTitles, recordSessionTitles } from "./session-index";
import { visitEntriesFromFile } from "./session-loader";
import { computeDefaultSessionDirAsync } from "./session-paths";
import {
	FileSessionStorage,
	isSessionLeaseHeld,
	type SessionStorage,
	type SessionStorageStat,
} from "./session-storage";
import { titleTextFromSkillPrompt } from "./transcript/skill-title-input";

const EVAL_STATE_CONTEXT_TYPE = "eval-state-context";
const SESSION_LIST_PREFIX_BYTES = 4096;
const SESSION_LIST_SUFFIX_BYTES = 32_768;
const SESSION_LIST_PARALLEL_THRESHOLD = 64;
const SESSION_LIST_MAX_WORKERS = 16;
// Memoize scan results keyed on `(mtimeMs, size)` so picker refreshes skip reparsing
// unchanged files; title-slot rewrites bump `mtimeMs` at constant size, appends bump both.
const SESSION_SCAN_CACHE_BYTES = 96 * 1024 * 1024;
const LAST_EXCHANGE_CHARS = 240;
const ACTIVITY_TAIL_BYTES = 65_536;
const SESSION_ID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const CONVERSATION_ENTRY_TYPES: Record<string, true> = {
	message: true,
	custom_message: true,
	branch_summary: true,
	reset_boundary: true,
};

type SessionStatus = "complete" | "interrupted" | "aborted" | "error" | "pending" | "unknown";

export interface SessionInfo {
	path: string;
	id: string;
	cwd: string;
	title?: string;
	origin?: SessionOrigin;
	parentSessionPath?: string;
	forkTrigger?: SessionForkTrigger;
	branchOf?: string;
	lastPrompt?: string;
	lastReply?: string;
	continuationOf?: string;
	created: Date;
	modified: Date;
	messageCount: number;
	assistantTurns?: number;
	size: number;
	firstMessage: string;
	allMessagesText: string;
	status?: SessionStatus;
	model?: string;
}

export interface PickerListing {
	sessions: SessionInfo[];
	complete: Promise<SessionInfo[]>;
}

export interface SessionContinuation {
	session: SessionInfo;
	from: string;
	relation?: "earlier" | "other";
	copies: number;
}

interface SessionScanCacheEntry {
	mtimeMs: number;
	size: number;
	info: SessionInfo | undefined;
}

type SessionScanCache = LRUCache<string, SessionScanCacheEntry>;

function createSessionScanCache(): SessionScanCache {
	return new LRUCache({
		maxSize: SESSION_SCAN_CACHE_BYTES,
		sizeCalculation: ({ info }, key) => {
			let chars = key.length;
			if (info) {
				chars += info.path.length + info.id.length + info.cwd.length + (info.title?.length ?? 0);
				chars += (info.parentSessionPath?.length ?? 0) + (info.continuationOf?.length ?? 0);
				chars += info.firstMessage.length + (info.lastPrompt?.length ?? 0) + (info.lastReply?.length ?? 0);
				if (info.allMessagesText !== info.firstMessage) chars += info.allMessagesText.length;
			}
			return 512 + 2 * chars;
		},
	});
}

// All FileSessionStorage instances share the real filesystem, so they share one cache;
// test/in-memory storages keep isolated caches to avoid path collisions.
const fileSessionScanCache = createSessionScanCache();
const kScanCache = Symbol("session-listing.scanCache");

function getSessionScanCache(storage: SessionStorage): SessionScanCache {
	if (storage instanceof FileSessionStorage) return fileSessionScanCache;
	const holder = storage as SessionStorage & { [kScanCache]?: SessionScanCache };
	return (holder[kScanCache] ??= createSessionScanCache());
}

function validScanEntry(
	cache: SessionScanCache,
	key: string,
	stat: SessionStorageStat,
): SessionScanCacheEntry | undefined {
	const cached = cache.get(key);
	return cached && cached.mtimeMs === stat.mtimeMs && cached.size === stat.size ? cached : undefined;
}

function sanitizeSessionName(value: string | undefined): string | undefined {
	if (!value) return undefined;
	const nl = value.indexOf("\n");
	const trimmed = (nl < 0 ? value : value.slice(0, nl)).replace(/[\x00-\x1F\x7F]/g, "").trim();
	return trimmed.length > 0 ? trimmed : undefined;
}

function statusFromTailMessage(message: { role?: string; stopReason?: string; content?: unknown }): SessionStatus {
	if (message.role === "assistant") {
		if (message.stopReason === "error") return "error";
		if (message.stopReason === "aborted") return "aborted";
		if (message.stopReason === "length") return "interrupted";
		if (
			Array.isArray(message.content) &&
			message.content.some(b => typeof b === "object" && b !== null && (b as { type?: unknown }).type === "toolCall")
		) {
			return "interrupted";
		}
		return "complete";
	}
	if (message.role === "toolResult") return "interrupted";
	return message.role === "user" ? "pending" : "unknown";
}

function deriveSessionTail(suffix: string): {
	status: SessionStatus;
	model?: string;
	lastPrompt?: string;
	lastReply?: string;
} {
	const tail: { status: SessionStatus; model?: string; lastPrompt?: string; lastReply?: string } = {
		status: "unknown",
	};
	if (!suffix) return tail;
	let statusFound = false;
	let modelFound = false;
	const excerpt = (content: unknown): string | undefined => {
		const text = singleLine(stripControl(recordText(content))).trim();
		return text ? text.slice(0, LAST_EXCHANGE_CHARS) : undefined;
	};
	const lines = suffix.split("\n");
	for (let i = lines.length - 1; i >= 0; i--) {
		const line = lines[i];
		if (line.charCodeAt(0) !== 123) continue;
		if (
			modelFound &&
			!line.includes('"role":"user"') &&
			(tail.lastReply !== undefined || !line.includes('"role":"assistant"'))
		)
			continue;
		let entry: {
			type?: string;
			message?: { role?: string; stopReason?: string; provider?: string; model?: string; content?: unknown };
		};
		try {
			entry = JSON.parse(line);
		} catch {
			continue;
		}
		const message = entry.type === "message" ? entry.message : undefined;
		if (!message) continue;
		if (!statusFound) {
			tail.status = statusFromTailMessage(message);
			statusFound = true;
		}
		if (message.role === "user") {
			tail.lastPrompt ??= excerpt(message.content);
			if (tail.lastPrompt && modelFound) break;
			continue;
		}
		if (message.role !== "assistant") continue;
		if (!tail.lastPrompt) tail.lastReply ??= excerpt(message.content);
		if (modelFound) continue;
		modelFound = true;
		if (
			typeof message.provider === "string" &&
			message.provider &&
			typeof message.model === "string" &&
			message.model
		) {
			const label = singleLine(stripControl(`${message.provider}/${message.model}`)).trim();
			if (label) tail.model = label;
		}
		if (tail.lastPrompt) break;
	}
	return tail;
}

function decodeJsonStringFragment(value: string): string {
	const safe = value.endsWith("\\") ? value.slice(0, -1) : value;
	try {
		return JSON.parse(`"${safe}"`) as string;
	} catch {
		return safe
			.replace(/\\n/g, "\n")
			.replace(/\\r/g, "\r")
			.replace(/\\t/g, "\t")
			.replace(/\\"/g, '"')
			.replace(/\\\\/g, "\\");
	}
}

function extractStringProperty(source: string, name: string, startIndex = 0): string | undefined {
	const propIdx = source.indexOf(`"${name}"`, startIndex);
	if (propIdx === -1) return undefined;
	const colonIdx = source.indexOf(":", propIdx + name.length + 2);
	if (colonIdx === -1) return undefined;
	let i = colonIdx + 1;
	while (i < source.length) {
		const c = source.charCodeAt(i);
		if (c !== 32 && c !== 9 && c !== 10 && c !== 13) break;
		i++;
	}
	if (source.charCodeAt(i) !== 34) return undefined;
	const start = i + 1;
	let escaped = false;
	for (let j = start; j < source.length; j++) {
		const c = source.charCodeAt(j);
		if (escaped) escaped = false;
		else if (c === 92) escaped = true;
		else if (c === 34) return decodeJsonStringFragment(source.slice(start, j));
	}
	return decodeJsonStringFragment(source.slice(start));
}

function countRoleMarkers(content: string, role: "assistant" | "message"): number {
	const key = role === "message" ? '"type"' : '"role"';
	let count = 0;
	let idx = 0;
	while (idx < content.length) {
		const keyIdx = content.indexOf(key, idx);
		if (keyIdx === -1) break;
		const colon = content.indexOf(":", keyIdx + key.length);
		if (colon === -1) break;
		if (extractStringProperty(content, role === "message" ? "type" : "role", keyIdx) === role) count++;
		idx = colon + 1;
	}
	return count;
}

function parseTurnLine(line: string): Message | undefined {
	if (!line.includes('"user"') && !line.includes('"assistant"')) return undefined;
	try {
		const rec = JSON.parse(line) as { type?: unknown; message?: Message };
		return rec.type === "message" && (rec.message?.role === "user" || rec.message?.role === "assistant")
			? rec.message
			: undefined;
	} catch {
		return undefined;
	}
}

function skillInvocation(entry: {
	type?: unknown;
	customType?: string;
	attribution?: string;
	details?: unknown;
}): string | undefined {
	return entry.type === "custom_message" ? titleTextFromSkillPrompt({ ...entry, role: "custom" }) : undefined;
}

function skillInvocationLine(line: string): string | undefined {
	if (!line.includes('"skill-prompt"')) return undefined;
	try {
		return skillInvocation(JSON.parse(line));
	} catch {
		return undefined;
	}
}

interface SessionListHeader {
	id: string;
	cwd?: string;
	title?: string;
	origin?: SessionOrigin;
	parentSession?: string;
	forkTrigger?: SessionForkTrigger;
	branchOf?: string;
	continuationOf?: string;
	timestamp?: string;
}

function parseSessionListHeader(
	content: string,
	entries: Array<Record<string, unknown>>,
): SessionListHeader | undefined {
	const first = entries[0];
	const titleSlot =
		first?.type === "title" && typeof first.title === "string"
			? first.title.trim()
				? first.title
				: null
			: undefined;
	const rec = entries[first?.type === "title" ? 1 : 0];
	if (rec?.type === "session" && typeof rec.id === "string") {
		return {
			id: rec.id,
			cwd: typeof rec.cwd === "string" ? rec.cwd : undefined,
			origin: parseSessionOrigin(rec.origin),
			title: titleSlot === null ? undefined : (titleSlot ?? (typeof rec.title === "string" ? rec.title : undefined)),
			parentSession: typeof rec.parentSession === "string" ? rec.parentSession : undefined,
			forkTrigger: parseSessionForkTrigger(rec.forkTrigger),
			branchOf: typeof rec.branchOf === "string" ? rec.branchOf : undefined,
			continuationOf: typeof rec.continuationOf === "string" ? rec.continuationOf : undefined,
			timestamp: typeof rec.timestamp === "string" ? rec.timestamp : undefined,
		};
	}
	let slotTitle: string | null | undefined;
	let firstNonEmpty = true;
	for (const rawLine of content.split(/\r?\n/)) {
		const line = rawLine.trim();
		if (!line) continue;
		if (firstNonEmpty && extractStringProperty(line, "type") === "title") {
			const t = extractStringProperty(line, "title");
			slotTitle = t === undefined ? undefined : t.trim() ? t : null;
			firstNonEmpty = false;
			continue;
		}
		if (extractStringProperty(line, "type") !== "session") return undefined;
		const id = extractStringProperty(line, "id");
		if (!id) return undefined;
		return {
			id,
			cwd: extractStringProperty(line, "cwd"),
			origin: parseSessionOrigin(extractStringProperty(line, "origin")),
			title: slotTitle === null ? undefined : (slotTitle ?? extractStringProperty(line, "title")),
			parentSession: extractStringProperty(line, "parentSession"),
			forkTrigger: parseSessionForkTrigger(extractStringProperty(line, "forkTrigger")),
			branchOf: extractStringProperty(line, "branchOf"),
			continuationOf: extractStringProperty(line, "continuationOf"),
			timestamp: extractStringProperty(line, "timestamp"),
		};
	}
	return undefined;
}

async function scanSessionFile(
	file: string,
	storage: SessionStorage,
	withStatus: boolean,
	knownStat?: SessionStorageStat,
): Promise<SessionInfo | undefined> {
	let stat: SessionStorageStat;
	try {
		stat = knownStat ?? storage.statSync(file);
	} catch {
		return undefined;
	}
	const cache = getSessionScanCache(storage);
	const cacheKey = `${withStatus ? "s" : "h"}\0${file}`;
	const cached = validScanEntry(cache, cacheKey, stat);
	if (cached) return cached.info ? { ...cached.info } : undefined;
	try {
		const [content, suffix] = await storage.readTextSlices(
			file,
			SESSION_LIST_PREFIX_BYTES,
			withStatus ? SESSION_LIST_SUFFIX_BYTES : 0,
		);
		const entries = parseJsonlLenient<Record<string, unknown>>(content);
		const header = parseSessionListHeader(content, entries);
		if (!header) {
			cache.set(cacheKey, { mtimeMs: stat.mtimeMs, size: stat.size, info: undefined });
			return undefined;
		}
		let parsedMessageCount = 0;
		let assistantTurns = 0;
		let firstMessage = "";
		const allMessages: string[] = [];
		let shortSummary: string | undefined;
		for (let i = 1; i < entries.length; i++) {
			const entry = entries[i] as {
				type?: string;
				message?: Message;
				shortSummary?: string;
				customType?: string;
				attribution?: string;
				details?: unknown;
			};
			if (entry.type === "compaction" && typeof entry.shortSummary === "string") shortSummary = entry.shortSummary;
			const invocation = firstMessage ? undefined : skillInvocation(entry);
			if (invocation) {
				firstMessage = invocation;
				allMessages.push(invocation);
			}
			if (entry.type === "message" && entry.message) {
				parsedMessageCount++;
				if (entry.message.role === "assistant") assistantTurns++;
				if (entry.message.role === "user" || entry.message.role === "assistant") {
					const text = recordText(entry.message.content);
					if (text) {
						allMessages.push(text);
						if (!firstMessage && entry.message.role === "user") firstMessage = text;
					}
				}
			}
		}
		assistantTurns = Math.max(
			assistantTurns,
			countRoleMarkers(content, "assistant"),
			countRoleMarkers(suffix, "assistant"),
		);
		let needPrompt = !firstMessage;
		let needTurn = assistantTurns === 0;
		if ((needPrompt || needTurn) && stat.size > SESSION_LIST_PREFIX_BYTES) {
			const recover = (line: string): boolean => {
				const invocation = needPrompt ? skillInvocationLine(line) : undefined;
				if (invocation) {
					firstMessage = invocation;
					allMessages.unshift(invocation);
					needPrompt = false;
					return !needTurn;
				}
				const message = parseTurnLine(line);
				if (message?.role === "assistant" && needTurn) {
					assistantTurns = 1;
					needTurn = false;
				} else if (message?.role === "user" && needPrompt) {
					const prompt = recordText(message.content);
					const text =
						prompt.length <= SESSION_LIST_PREFIX_BYTES
							? prompt
							: Buffer.from(prompt.slice(0, SESSION_LIST_PREFIX_BYTES), "utf16le").toString("utf16le");
					if (text) {
						firstMessage = text;
						allMessages.unshift(text);
						needPrompt = false;
					}
				}
				return !needPrompt && !needTurn;
			};
			if (withStatus && stat.size <= SESSION_LIST_SUFFIX_BYTES) {
				if ((needPrompt && suffix.includes('"user"')) || (needTurn && suffix.includes('"assistant"'))) {
					for (let start = 0; start < suffix.length;) {
						const nl = suffix.indexOf("\n", start);
						if (recover(nl < 0 ? suffix.slice(start) : suffix.slice(start, nl)) || nl < 0) break;
						start = nl + 1;
					}
				}
			} else if (storage.scanLines) {
				try {
					await storage.scanLines(file, recover);
				} catch {}
			}
		}
		if (!firstMessage) {
			let fallback: string | undefined;
			for (let idx = content.indexOf('"role"'); idx !== -1; idx = content.indexOf('"role"', idx + 6)) {
				const role = extractStringProperty(content, "role", idx);
				const text = extractStringProperty(content, "content", idx) ?? extractStringProperty(content, "text", idx);
				if (!text) continue;
				if (role === "user") {
					firstMessage = text;
					break;
				}
				if (!fallback && (role === "developer" || role === "assistant")) fallback = text;
			}
			firstMessage ||= fallback ?? "";
		}
		const info: SessionInfo = {
			path: file,
			id: header.id,
			cwd: header.cwd ?? "",
			origin: header.origin,
			title: header.title ?? shortSummary,
			parentSessionPath: header.parentSession,
			forkTrigger: header.forkTrigger,
			branchOf: header.branchOf,
			continuationOf: header.continuationOf,
			created: new Date(header.timestamp ?? ""),
			modified: stat.mtime,
			messageCount: Math.max(parsedMessageCount, countRoleMarkers(content, "message")),
			assistantTurns,
			size: stat.size,
			firstMessage: firstMessage || "(no messages)",
			allMessagesText: allMessages.length > 0 ? allMessages.join(" ") : firstMessage,
			...(withStatus ? deriveSessionTail(suffix) : { status: undefined }),
		};
		cache.set(cacheKey, { mtimeMs: stat.mtimeMs, size: stat.size, info: { ...info } });
		return info;
	} catch {
		return undefined;
	}
}

async function mapSessionFiles<F, T>(
	files: readonly F[],
	visit: (file: F) => Promise<T>,
	start = 0,
	end = files.length,
): Promise<T[]> {
	const count =
		files.length <= SESSION_LIST_PARALLEL_THRESHOLD
			? 1
			: Math.min(
					SESSION_LIST_MAX_WORKERS,
					os.availableParallelism(),
					Math.ceil(files.length / SESSION_LIST_PARALLEL_THRESHOLD),
				);
	const workerCount = Math.min(end - start, count);
	const results: T[] = [];
	await Promise.all(
		Array.from({ length: workerCount }, async (_, worker) => {
			for (let i = start + worker; i < end; i += workerCount) results[i - start] = await visit(files[i]);
		}),
	);
	return results;
}

// Newest modified first, then created, then descending path so every listing orders alike.
function compareNewestFirst(a: SessionInfo, b: SessionInfo): number {
	return (
		b.modified.getTime() - a.modified.getTime() ||
		b.created.getTime() - a.created.getTime() ||
		b.path.localeCompare(a.path)
	);
}

async function collectSessionsFromFiles(
	files: string[],
	storage: SessionStorage,
	withStatus: boolean,
): Promise<SessionInfo[]> {
	return (await mapSessionFiles(files, file => scanSessionFile(file, storage, withStatus)))
		.filter((s): s is SessionInfo => s !== undefined)
		.sort(compareNewestFirst);
}

/** Promote orphaned EPERM-rewrite `<name>.jsonl.<snowflake>.bak` files when the primary is absent. */
export async function recoverOrphanedBackups(sessionDir: string, storage: SessionStorage): Promise<void> {
	let backups: string[];
	try {
		backups = storage.listFilesSync(sessionDir, "*.bak");
	} catch {
		return;
	}
	const candidates = new Map<string, { backup: string; mtimeMs: number }>();
	for (const backup of backups) {
		const name = path.basename(backup);
		if (!name.endsWith(".bak")) continue;
		const trimmed = name.slice(0, -4);
		const dotIdx = trimmed.lastIndexOf(".");
		if (dotIdx <= 0) continue;
		const primaryName = trimmed.slice(0, dotIdx);
		if (!primaryName.endsWith(".jsonl")) continue;
		const primaryPath = backup.slice(0, backup.length - (name.length - primaryName.length));
		let mtimeMs = 0;
		try {
			mtimeMs = storage.statSync(backup).mtimeMs;
		} catch {
			continue;
		}
		const prev = candidates.get(primaryPath);
		if (!prev || mtimeMs > prev.mtimeMs) candidates.set(primaryPath, { backup, mtimeMs });
	}
	for (const [primaryPath, { backup }] of candidates) {
		if (storage.existsSync(primaryPath)) continue;
		try {
			await storage.rename(backup, primaryPath);
			logger.warn("Recovered orphaned session backup", { sessionFile: primaryPath, backupPath: backup });
		} catch (err) {
			logger.warn("Failed to recover orphaned session backup", {
				sessionFile: primaryPath,
				backupPath: backup,
				error: toError(err).message,
			});
		}
	}
}

async function listSessionDirFiles(
	sessionDir: string,
	storage: SessionStorage,
	siblingDirs: readonly string[] = [],
): Promise<string[]> {
	await recoverOrphanedBackups(sessionDir, storage);
	return [sessionDir, ...siblingDirs].flatMap(dir => storage.listFilesSync(dir, "*.jsonl"));
}

async function scanSessionDir(
	sessionDir: string,
	storage: SessionStorage,
	withStatus: boolean,
): Promise<SessionInfo[]> {
	try {
		return await collectSessionsFromFiles(await listSessionDirFiles(sessionDir, storage), storage, withStatus);
	} catch {
		return [];
	}
}

function isForeignSession(session: SessionInfo): boolean {
	return session.origin !== undefined;
}

export function isEmptySession(session: SessionInfo): boolean {
	if (session.status !== undefined && session.status !== "pending" && session.status !== "unknown") return false;
	if ((session.assistantTurns ?? 1) > 0) return false;
	if (sanitizeSessionName(session.title)) return false;
	return !sanitizeSessionName(session.firstMessage === "(no messages)" ? undefined : session.firstMessage);
}

function visibleInPicker(session: SessionInfo, pinnedIds: ReadonlySet<string>): boolean {
	return !isForeignSession(session) && (pinnedIds.has(session.id) || !isEmptySession(session));
}

export async function listSessions(sessionDir: string, storage: SessionStorage): Promise<SessionInfo[]> {
	return (await scanSessionDir(sessionDir, storage, true)).filter(s => !isForeignSession(s));
}

export async function listAllSessions(
	storage: SessionStorage = new FileSessionStorage(),
	sessionsRoot: string = getSessionsDir(),
): Promise<SessionInfo[]> {
	try {
		const files = await dedupeRealPaths(await scanBucketFiles(sessionsRoot, "*.jsonl"));
		return (await collectSessionsFromFiles(files, storage, true)).filter(s => !isForeignSession(s));
	} catch {
		return [];
	}
}

function settledListing(sessions: SessionInfo[]): PickerListing {
	return { sessions, complete: Promise.resolve(sessions) };
}

export async function listSessionsForPicker(
	sessionDir: string,
	storage: SessionStorage,
	pinnedIds: ReadonlySet<string>,
	siblingDirs: readonly string[] = [],
): Promise<PickerListing> {
	let files: string[];
	try {
		files = await listSessionDirFiles(sessionDir, storage, siblingDirs);
	} catch {
		return settledListing([]);
	}
	return pickerListing(files, storage, pinnedIds);
}

export async function listAllSessionsForPicker(
	storage: SessionStorage,
	pinnedIds: ReadonlySet<string>,
	sessionsRoot: string = getSessionsDir(),
): Promise<PickerListing> {
	let files: string[];
	try {
		files = await scanBucketFiles(sessionsRoot, "*.jsonl");
	} catch {
		return settledListing([]);
	}
	return pickerListing(files, storage, pinnedIds, true);
}

async function pickerListing(
	files: readonly string[],
	storage: SessionStorage,
	pinnedIds: ReadonlySet<string>,
	dedupeAliases = false,
): Promise<PickerListing> {
	const useIndex = storage instanceof FileSessionStorage;
	const titles = useIndex ? listSessionTitles() : new Map<string, string>();
	const cache = getSessionScanCache(storage);
	const visible: SessionInfo[] = [];
	const missing: Array<{ file: string; stat: SessionStorageStat }> = [];
	for (const entry of await statNewestFirst(files, storage, dedupeAliases)) {
		const cached = validScanEntry(cache, `s\0${entry.file}`, entry.stat);
		if (!cached) missing.push(entry);
		else if (cached.info && visibleInPicker(cached.info, pinnedIds)) visible.push({ ...cached.info });
	}
	const finish = (): SessionInfo[] => {
		visible.sort(compareNewestFirst);
		if (useIndex) {
			const changed = new Map<string, string>();
			for (const s of visible) {
				if (isForeignSession(s)) continue;
				const t = sanitizeSessionName(s.title);
				if (t && titles.get(s.id) !== t) changed.set(s.id, t);
			}
			recordSessionTitles(changed);
		}
		return visible;
	};
	const scan = async (start: number, end: number): Promise<void> => {
		for (const row of await mapSessionFiles(
			missing,
			({ file, stat }) => scanSessionFile(file, storage, true, stat),
			start,
			end,
		)) {
			if (row && visibleInPicker(row, pinnedIds)) visible.push(row);
		}
	};
	const indexed: SessionInfo[] = [];
	if (titles.size > 0) {
		const seen = new Set<string>();
		for (const { file, stat } of missing) {
			const id = sessionIdFromSessionPath(file);
			if (!id || seen.has(id)) continue;
			const title = sanitizeSessionName(titles.get(id));
			if (!title) continue;
			seen.add(id);
			const parsed = parseSessionFileName(file);
			indexed.push({
				path: file,
				id,
				cwd: "",
				title,
				created: parsed ? new Date(parsed.createdAt) : stat.mtime,
				modified: stat.mtime,
				messageCount: 0,
				size: stat.size,
				firstMessage: "",
				allMessagesText: "",
			});
		}
	}
	const initialIndexed = dedupeAliases ? indexed.filter(r => r.cwd) : indexed;
	// Empty initial viewport looks empty in standalone picker; scan just enough recent files
	// to populate the first screen instead of reading the entire directory synchronously.
	let start = 0;
	while (!visible.length && !initialIndexed.length && start < missing.length) {
		const end = Math.min(start + SESSION_LIST_MAX_WORKERS, missing.length);
		await scan(start, end);
		start = end;
	}
	if (start === missing.length) {
		const done = finish();
		return { sessions: done, complete: Promise.resolve(done) };
	}
	for (const row of visible) initialIndexed.push(row);
	return { sessions: initialIndexed.sort(compareNewestFirst), complete: scan(start, missing.length).then(finish) };
}

export async function findMostRecentNonEmptySession(
	sessionDir: string,
	storage: SessionStorage = new FileSessionStorage(),
): Promise<string | null> {
	return (
		(await scanSessionDir(sessionDir, storage, true)).find(s => !isForeignSession(s) && !isEmptySession(s))?.path ??
		null
	);
}

export async function findMostRecentSession(
	sessionDir: string,
	storage: SessionStorage = new FileSessionStorage(),
): Promise<string | null> {
	return (await scanSessionDir(sessionDir, storage, false)).find(s => !isForeignSession(s))?.path ?? null;
}

export function movesConversation(entry: { type?: unknown; customType?: unknown; message?: object }): boolean {
	if (typeof entry.type !== "string" || !Object.hasOwn(CONVERSATION_ENTRY_TYPES, entry.type)) return false;
	const customType =
		entry.type === "custom_message"
			? entry.customType
			: entry.message && "customType" in entry.message
				? entry.message.customType
				: undefined;
	return customType !== EVAL_STATE_CONTEXT_TYPE;
}

interface SessionActivity {
	time: number;
	id: string | undefined;
}

async function lastActivity(session: SessionInfo, storage: SessionStorage): Promise<SessionActivity> {
	for (let window = ACTIVITY_TAIL_BYTES; ; window *= 4) {
		let suffix: string;
		try {
			[, suffix] = await storage.readTextSlices(session.path, 0, window);
		} catch {
			return { time: Number.NEGATIVE_INFINITY, id: undefined };
		}
		const lines = suffix.split("\n");
		let reachedHeader = false;
		for (let i = lines.length - 1; i >= 0 && !reachedHeader; i--) {
			const line = lines[i];
			if (line.charCodeAt(0) !== 123) continue;
			let entry: {
				type?: unknown;
				timestamp?: unknown;
				id?: unknown;
				customType?: unknown;
				message?: { role?: unknown; customType?: unknown };
			};
			try {
				entry = JSON.parse(line);
			} catch {
				continue;
			}
			reachedHeader = entry.type === "session";
			if (!movesConversation(entry)) continue;
			const time = typeof entry.timestamp === "string" ? Date.parse(entry.timestamp) : Number.NaN;
			if (Number.isFinite(time)) return { time, id: typeof entry.id === "string" ? entry.id : undefined };
		}
		if (reachedHeader || window >= session.size) {
			const created = session.created.getTime();
			return { time: Number.isFinite(created) ? created : Number.NEGATIVE_INFINITY, id: undefined };
		}
	}
}

async function holdsEntry(file: string, id: string, storage: SessionStorage): Promise<boolean> {
	let found = false;
	try {
		await visitEntriesFromFile(
			file,
			entry => {
				if (entry.type === "session" || entry.id !== id) return;
				found = true;
				return false;
			},
			storage,
		);
	} catch {
		return false;
	}
	return found;
}

export function parseSessionFileName(file: string): { createdAt: number; id: string } | undefined {
	const match = /^(\d{4}-\d{2}-\d{2}T\d{2})-(\d{2})-(\d{2})-(\d{3})Z_(.+)\.jsonl$/.exec(path.basename(file));
	if (!match) return undefined;
	const createdAt = Date.parse(`${match[1]}:${match[2]}:${match[3]}.${match[4]}Z`);
	return Number.isFinite(createdAt) ? { createdAt, id: match[5] } : undefined;
}

function sessionIdFromSessionPath(file: string): string | undefined {
	const base = path.basename(file);
	if (!base.endsWith(".jsonl")) return undefined;
	const sep = base.lastIndexOf("_");
	return sep <= 0 ? undefined : base.slice(sep + 1, -6) || undefined;
}

function activityReader(storage: SessionStorage): (copy: SessionInfo) => Promise<SessionActivity> {
	const memo = new Map<string, SessionActivity>();
	return async copy => {
		let activity = memo.get(copy.path);
		if (!activity) {
			activity = await lastActivity(copy, storage);
			memo.set(copy.path, activity);
		}
		return activity;
	};
}

async function continuationsAfter(
	sessionFile: string,
	since: number,
	storage: SessionStorage,
): Promise<Map<string, SessionInfo[]>> {
	const after = Number.isFinite(since) ? since : Number.NEGATIVE_INFINITY;
	const self = path.resolve(sessionFile);
	const later = storage.listFilesSync(path.dirname(self), "*.jsonl").filter(file => {
		const name = parseSessionFileName(file);
		return name !== undefined && name.createdAt >= after && path.resolve(file) !== self;
	});
	const cache = getSessionScanCache(storage);
	const keep = await mapSessionFiles(later, async file => {
		let stat: SessionStorageStat;
		try {
			stat = storage.statSync(file);
		} catch {
			return false;
		}
		for (const key of [`h\0${file}`, `s\0${file}`, `c\0${file}`]) {
			const cached = validScanEntry(cache, key, stat);
			if (cached) return cached.info?.continuationOf !== undefined;
		}
		try {
			const [content] = await storage.readTextSlices(file, SESSION_LIST_PREFIX_BYTES, 0);
			if (
				parseSessionListHeader(content, parseJsonlLenient<Record<string, unknown>>(content))?.continuationOf !==
				undefined
			)
				return true;
			cache.set(`c\0${file}`, { mtimeMs: stat.mtimeMs, size: stat.size, info: undefined });
		} catch {}
		return false;
	});
	const continuations = new Map<string, SessionInfo[]>();
	for (const session of await collectSessionsFromFiles(
		later.filter((_, i) => keep[i]),
		storage,
		false,
	)) {
		if (!session.continuationOf) continue;
		const siblings = continuations.get(session.continuationOf);
		if (siblings) siblings.push(session);
		else continuations.set(session.continuationOf, [session]);
	}
	return continuations;
}

export async function findSessionContinuation(
	sessionPath: string,
	storage: SessionStorage = new FileSessionStorage(),
	options: { matchedByFileName?: boolean } = {},
): Promise<SessionContinuation | undefined> {
	// Wait for the whole family's newest turn rather than jumping blindly to a sibling
	// that forked before an earlier copy kept running.
	const target = path.resolve(sessionPath);
	const start = await scanSessionFile(target, storage, false);
	const named = parseSessionFileName(target);
	const replaced =
		named !== undefined &&
		(start ? options.matchedByFileName === true && start.id !== named.id : storage.existsSync(target));
	let rootId: string;
	let since: number;
	if (replaced) {
		rootId = named.id;
		since = named.createdAt;
	} else if (start) {
		rootId = start.id;
		since = start.created.getTime();
	} else {
		return undefined;
	}
	const continuations = await continuationsAfter(target, since, storage);
	const children = continuations.get(rootId);
	if (!children) return undefined;
	const activityOf = activityReader(storage);
	const copies = replaced || !start ? [...children] : [start];
	const seen = new Set([target, ...copies.map(c => c.path)]);
	for (let i = 0; i < copies.length; i++) {
		const next = continuations.get(copies[i].id);
		if (!next) continue;
		const { id: newestTurn } = await activityOf(copies[i]);
		for (const copy of next) {
			if (seen.has(copy.path)) continue;
			seen.add(copy.path);
			if (newestTurn !== undefined && !(await holdsEntry(copy.path, newestTurn, storage))) continue;
			copies.push(copy);
		}
	}
	let newest = replaced ? undefined : start;
	let newestTime = newest ? (await activityOf(newest)).time : Number.NEGATIVE_INFINITY;
	for (const copy of copies) {
		const { time } = await activityOf(copy);
		if (time < newestTime) continue;
		newest = copy;
		newestTime = time;
	}
	if (!newest || newest.path === target) return undefined;
	const count = replaced ? copies.length + 1 : copies.length;
	logger.info("Resuming the newest copy of a session that continued in another file", {
		from: target,
		to: newest.path,
		copies: count,
		replaced,
	});
	return { session: newest, from: target, copies: count };
}

async function findSessionInDirectory(
	dir: string,
	id: string,
	storage: SessionStorage,
): Promise<SessionInfo | undefined> {
	const [namedFile] = storage.listFilesSync(dir, `*_${id}.jsonl`);
	const named = namedFile ? await scanSessionFile(path.resolve(namedFile), storage, false) : undefined;
	if (named?.id === id) return named;
	const others = storage.listFilesSync(dir, "*.jsonl").filter(f => !parseSessionFileName(f));
	return (await collectSessionsFromFiles(others, storage, false)).find(s => s.id === id);
}

export async function findRecentSessionContinuation(
	sessionPath: string,
	storage: SessionStorage = new FileSessionStorage(),
): Promise<SessionContinuation | undefined> {
	// Wait for the whole family's newest turn rather than jumping blindly to a sibling
	// that forked before an earlier copy kept running.
	const target = path.resolve(sessionPath);
	const picked = await scanSessionFile(target, storage, false);
	if (!picked) return undefined;
	let root = picked;
	const ancestors = new Set([root.path]);
	while (root.continuationOf) {
		const parent = await findSessionInDirectory(path.dirname(target), root.continuationOf, storage);
		if (!parent || ancestors.has(parent.path)) break;
		ancestors.add(parent.path);
		root = parent;
	}
	const continuations = await continuationsAfter(root.path, root.created.getTime(), storage);
	if (root === picked && !continuations.has(root.id)) return undefined;
	const activityOf = activityReader(storage);
	const copies = [root];
	const seen = new Set([root.path]);
	const parentOf = new Map<string, SessionInfo>();
	const remaining: SessionInfo[] = [];
	for (let i = 0; i < copies.length; i++) {
		const copy = copies[i];
		const children = (continuations.get(copy.id) ?? []).filter(c => !seen.has(c.path));
		for (const child of children) {
			seen.add(child.path);
			parentOf.set(child.path, copy);
			copies.push(child);
		}
		const { id: newestTurn } = await activityOf(copy);
		let superseded = false;
		for (const child of children) {
			if (newestTurn === undefined || (await holdsEntry(child.path, newestTurn, storage))) {
				superseded = true;
				break;
			}
		}
		if (!superseded) remaining.push(copy);
	}
	let newest = remaining.find(c => c.path === picked.path);
	let newestTime = newest ? (await activityOf(newest)).time : Number.NEGATIVE_INFINITY;
	for (const copy of remaining) {
		const { time } = await activityOf(copy);
		if (time <= newestTime) continue;
		newest = copy;
		newestTime = time;
	}
	if (!newest || newest.path === picked.path) return undefined;
	let wentOnIn = 0;
	let step: SessionInfo | undefined = newest;
	while (step && step.path !== picked.path) {
		wentOnIn++;
		step = parentOf.get(step.path);
	}
	const relation = step ? undefined : ancestors.has(newest.path) ? "earlier" : "other";
	logger.info("Continuing the copy of a session with the newest turn", {
		from: picked.path,
		to: newest.path,
		relation: relation ?? "continuation",
	});
	return { session: newest, from: picked.path, copies: relation ? 2 : wentOnIn + 1, relation };
}

async function resolveStableRealPath(file: string, realDirs: Map<string, Promise<string>>): Promise<string> {
	try {
		if ((await fs.promises.lstat(file)).isSymbolicLink()) return await fs.promises.realpath(file);
		// Resolve parent dir rather than file so macOS F_GETPATH keeps distinct hardlinks separate.
		const dir = path.dirname(file);
		let realDir = realDirs.get(dir);
		if (!realDir) {
			realDir = fs.promises.realpath(dir).catch(() => path.resolve(dir));
			realDirs.set(dir, realDir);
		}
		return path.join(await realDir, path.basename(file));
	} catch {
		return path.resolve(file);
	}
}

async function dedupeRealPaths(files: readonly string[]): Promise<string[]> {
	const realDirs = new Map<string, Promise<string>>();
	const keys = await Promise.all(files.map(f => resolveStableRealPath(f, realDirs)));
	const seen = new Set<string>();
	return files.filter((_, i) => {
		if (seen.has(keys[i])) return false;
		seen.add(keys[i]);
		return true;
	});
}

async function scanBucketFiles(root: string, pattern: string): Promise<string[]> {
	let entries: fs.Dirent[];
	try {
		entries = await fs.promises.readdir(root, { withFileTypes: true });
	} catch (err) {
		if (isEnoent(err) || isEnotdir(err)) return [];
		throw err;
	}
	const glob = new Bun.Glob(pattern);
	// Skip symlinked buckets so scans cannot escape sessionsRoot or double-list aliases (#5385).
	const buckets = await Promise.all(
		entries.map(async entry => {
			if (entry.isSymbolicLink() || !entry.isDirectory()) return [];
			const dir = path.join(root, entry.name);
			try {
				return await Array.fromAsync(glob.scan({ cwd: dir, followSymlinks: true }), name => path.join(dir, name));
			} catch (err) {
				if (isEnoent(err) || isEacces(err) || hasFsCode(err, "EPERM") || isEnotdir(err)) return [];
				throw err;
			}
		}),
	);
	return buckets.flat();
}

async function statNewestFirst(
	files: readonly string[],
	storage?: SessionStorage,
	dedupeAliases = false,
): Promise<Array<{ file: string; stat: SessionStorageStat }>> {
	if (storage && !(storage instanceof FileSessionStorage)) {
		const stated: Array<{ file: string; stat: SessionStorageStat }> = [];
		for (const file of dedupeAliases ? await dedupeRealPaths(files) : files) {
			try {
				stated.push({ file, stat: storage.statSync(file) });
			} catch {}
		}
		return stated.sort((a, b) => b.stat.mtimeMs - a.stat.mtimeMs);
	}
	let found = (
		await mapSessionFiles(files, file =>
			fs.promises.stat(file).then(
				stat => ({ file, stat }),
				() => undefined,
			),
		)
	).filter((e): e is { file: string; stat: fs.Stats } => e !== undefined);
	if (dedupeAliases) {
		const firstByInode = new Map<number, string>();
		const candidates = new Set<string>();
		for (const { file, stat } of found) {
			const first = firstByInode.get(stat.ino);
			if (first === undefined) firstByInode.set(stat.ino, file);
			else {
				candidates.add(first);
				candidates.add(file);
			}
		}
		if (candidates.size > 0) {
			for (const retained of await dedupeRealPaths([...candidates])) candidates.delete(retained);
			found = found.filter(({ file }) => !candidates.has(file));
		}
	}
	return found.sort((a, b) => b.stat.mtimeMs - a.stat.mtimeMs);
}

export function readSessionInfo(file: string): Promise<SessionInfo | undefined> {
	return scanSessionFile(file, new FileSessionStorage(), true);
}

async function findSessionFiles(idPrefix: string, sessionsRoot: string = getSessionsDir()): Promise<string[]> {
	if (!/^[\w-]+$/.test(idPrefix)) return [];
	const files = await dedupeRealPaths(await scanBucketFiles(sessionsRoot, `*_${idPrefix}*.jsonl`));
	return files.filter(f => sessionIdFromSessionPath(f)?.startsWith(idPrefix));
}

export class SessionIdError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "SessionIdError";
	}
}

export async function resolveExplicitSessionId(
	sessionId: string,
	options: { sessionDir?: string; resume: "never" | "local" | "global" },
	storage: SessionStorage = new FileSessionStorage(),
): Promise<"resume" | "create"> {
	if (!SESSION_ID_RE.test(sessionId)) {
		throw new SessionIdError(`Session id ${JSON.stringify(sessionId)} is not a lowercase UUID.`);
	}
	const { sessionDir, resume } = options;
	if (sessionDir !== undefined && storage.listFilesSync(sessionDir, `*_${sessionId}.jsonl`).length > 0) {
		if (resume !== "never") return "resume";
	} else if ((await findSessionFiles(sessionId)).some(f => sessionIdFromSessionPath(f) === sessionId)) {
		if (resume === "global") return "resume";
	} else if (isSessionLeaseHeld(sessionId) !== true) {
		return "create";
	}
	throw new SessionIdError(`Session id ${sessionId} is already in use.`);
}

function sessionMatchesResumeArg(session: SessionInfo, sessionArg: string): boolean {
	const arg = sessionArg.toLowerCase();
	if (session.id.toLowerCase().startsWith(arg)) return true;
	const fileName = path.basename(session.path, ".jsonl").toLowerCase();
	if (fileName.startsWith(arg)) return true;
	const sep = fileName.lastIndexOf("_");
	return sep >= 0 && fileName.slice(sep + 1).startsWith(arg);
}

export async function resolveResumableSession(
	sessionArg: string,
	cwd: string,
	sessionDir?: string,
	storageOrOptions: SessionStorage | { allowGlobalFallback?: boolean } = new FileSessionStorage(),
	options: { allowGlobalFallback?: boolean } = {},
): Promise<{ session: SessionInfo; scope: "local" | "global" } | undefined> {
	const isStorage = "listFilesSync" in storageOrOptions;
	const storage = isStorage ? storageOrOptions : new FileSessionStorage();
	const opts = isStorage ? options : storageOrOptions;
	const localDir = sessionDir ?? (await computeDefaultSessionDirAsync(cwd, storage));
	const localMatch = (await scanSessionDir(localDir, storage, true)).find(s => sessionMatchesResumeArg(s, sessionArg));
	if (localMatch) return { session: localMatch, scope: "local" };
	if (sessionDir && opts.allowGlobalFallback !== true) return undefined;
	const globalMatch = (await listAllSessions(storage)).find(s => sessionMatchesResumeArg(s, sessionArg));
	return globalMatch ? { session: globalMatch, scope: "global" } : undefined;
}
