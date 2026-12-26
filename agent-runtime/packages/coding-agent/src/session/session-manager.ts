import * as fs from "node:fs";
import * as path from "node:path";
import type {
	ImageContent,
	Message,
	MessageAttribution,
	ServiceTierByFamily,
	TextContent,
	Usage,
} from "@lina-agent-runtime/ai";
import {
	$env,
	directoryIsEnterable,
	directoryIsMissing,
	getBlobsDir,
	getProjectDir,
	getSessionsDir,
	isEexist,
	isEnoent,
	isEnotdir,
	isEnotempty,
	isFsError,
	logger,
	pathIsWithin,
	spillIdOfFileName,
	stringifyJson,
	toError,
	withLoopPhase,
} from "@lina-agent-runtime/utils";
import type { Settings } from "../config/settings";
import { resolveLocalRoot } from "../internal-urls/local-root";
import { isTaskToolDetails } from "../task/task-details";
import { moveFileAcrossDevices } from "../utils/atomic-file";
import { type AiuCall, callAiu, sessionAiu } from "./aiu-billing";
import { ArtifactManager, type ArtifactManagerApi, type KeepText, type WriteLock } from "./artifacts";
import { type BlobPutOptions, type BlobPutResult, BlobStore, lazyImageDataSync } from "./blob-store";
import type { CompactionMethod } from "./compaction-methods";
import {
	createInterruptedToolResults,
	SESSION_ACTIVATION_CUSTOM_TYPE,
	sessionExitFollowsLastMessage,
} from "./exit-diagnostics";
import {
	type BashExecutionMessage,
	type CustomMessage,
	type FileMentionMessage,
	type HookMessage,
	normalizeCustomMessagePayload,
	type PythonExecutionMessage,
	sanitizeRehydratedOpenAIResponsesAssistantMessage,
	stripInternalDetailsFields,
} from "./messages";
import { currentRuntimeIdentity, type RuntimeIdentity } from "./runtime-identity";
import { type BuildSessionContextOptions, buildSessionContextFromPath, type SessionContext } from "./session-context";
import {
	type BranchSummaryEntry,
	type CompactionEntry,
	type CredentialPinEntry,
	CURRENT_SESSION_VERSION,
	type CustomEntry,
	type CustomMessageEntry,
	EPHEMERAL_MODEL_CHANGE_ROLE,
	type FileEntry,
	isAutomaticForkTrigger,
	type LabelEntry,
	lastSelfSelectedLeafId,
	type ModelChangeEntry,
	type ModelFallbackCause,
	type ModelUsageEntry,
	type ModelUsageRecord,
	type NewSessionOptions,
	parseSessionOrigin,
	type PersistedSessionInit,
	PREWALK_MODEL_CHANGE_ROLE,
	type ResetBoundaryEntry,
	type SamplingChangeEntry,
	type SamplingOverrides,
	type ServiceTierChangeEntry,
	type SessionEntry,
	sessionEntryLeafId,
	type SessionForkTrigger,
	type SessionHeader,
	type SessionInitEntry,
	type SessionMessageEntry,
	type SessionOrigin,
	type SessionSpend,
	type SessionTitleSource,
	type SessionTreeNode,
	TAN_FORK_BOUNDARY_CUSTOM_TYPE,
	TEMPORARY_MODEL_CHANGE_ROLE,
	type ThinkingLevelChangeEntry,
	TITLE_CHANGE_ENTRY_TYPE,
	type TitleChangeEntry,
	type UsageStatistics,
} from "./session-entries";
import { sessionHeaderFromPrefix } from "./session-header-id";
import {
	recordPredictionAcceptance,
	recordPredictionOffers,
	recordSessionRecap,
	recordSessionTitle,
} from "./session-index";
import {
	findMostRecentNonEmptySession,
	findRecentSessionContinuation,
	findSessionContinuation,
	isEmptySession,
	listAllSessions,
	listSessions,
	listSessionsForPicker,
	movesConversation,
	parseSessionFileName,
	type PickerListing,
	resolveExplicitSessionId,
	type SessionContinuation,
	type SessionInfo,
} from "./session-listing";
import {
	loadEntriesFromFile,
	loadSessionFile,
	normalizeAssistantUsage,
	parseSessionContent,
	readSessionHeaderId,
	resolveBlobRefsInEntries,
	resolveBlobRefsInEntriesSync,
	type SessionLoadResult,
	visitEntriesFromFile,
} from "./session-loader";
import { generateId, migrateToCurrentVersion } from "./session-migrations";
import {
	computeDefaultSessionDir,
	computeDefaultSessionDirAsync,
	hasPositiveMovedProjectEvidence,
	readTerminalBreadcrumbEntry,
	resolveManagedSessionRoot,
	worktreeSessionDirs,
	writeTerminalBreadcrumb,
} from "./session-paths";
import { forgetExternalizedBlobs, prepareEntryForPersistence } from "./session-persistence";
import { sessionSpend, type SubagentTreeSpend } from "./session-spend";
import {
	FileSessionStorage,
	MemorySessionStorage,
	type SessionStorage,
	type SessionStorageWriter,
	SessionWriteConflictError,
} from "./session-storage";
import { type SessionTitleUpdate, serializeTitleSlot } from "./session-title-slot";
import {
	additionalWorkspaceDirectories,
	normalizeSessionWorkspace,
	normalizeWorkspaceDirectory,
} from "./session-workspace";
import { isUserRequestEntry } from "./transcript/transcript-entry";

const DRAFT_ONLY_SESSION_MARKER = ".draft-only-session";
const DISCARDED_ENTRY_BRANCH_MARKER = "discarded-entry-branch";
const DISCARDED_TURN_USAGE_PURPOSE = "discarded-turn";
const MAX_WRITE_CONFLICT_RECOVERIES = 3;
const SESSION_HEADER_PEEK_BYTES = 64 * 1024;

interface SessionTreePosition {
	branch?: { index: number; count: number };
	ahead: number;
}

interface SessionBranchOrigin {
	forkedAt: string | null;
	branchOf: string;
}

function mintSessionId(): string {
	return Bun.randomUUIDv7();
}

class SessionMoveRefusedError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "SessionMoveRefusedError";
	}
}

export class SessionPersistenceIndeterminateError extends AggregateError {
	readonly operationError: Error;
	readonly recoveryErrors: readonly Error[];

	constructor(operationError: Error, recoveryErrors: readonly Error[]) {
		super(
			[operationError, ...recoveryErrors],
			`Session persistence is indeterminate after "${operationError.message}" and authoritative repair failed.`,
		);
		this.name = "SessionPersistenceIndeterminateError";
		this.operationError = operationError;
		this.recoveryErrors = [...recoveryErrors];
	}
}

export interface SessionPersistenceNotice {
	reason: "open-elsewhere" | "replaced" | "contested";
	from: string;
	to: string;
}

class ForkSourceNotFoundError extends Error {
	constructor(sourcePath: string) {
		super(`Session "${sourcePath}" not found.`);
		this.name = "ForkSourceNotFoundError";
	}
}

function nowIso(): string {
	return new Date().toISOString();
}

function fileSafeTimestamp(iso: string): string {
	return iso.replace(/[:.]/g, "-");
}

function artifactsDirectoryFor(sessionFile: string | undefined): string | null {
	return sessionFile?.endsWith(".jsonl") ? sessionFile.slice(0, -6) : null;
}

// O(1) fast gate before running `migrateToCurrentVersion`: already-current v3 files with
// an identified second record skip walking the whole transcript on open.
function needsVersionMigration(entries: readonly FileEntry[]): boolean {
	const first = entries[0];
	const second = entries[1];
	return (
		!first ||
		first.type !== "session" ||
		(first.version ?? 1) < CURRENT_SESSION_VERSION ||
		(second !== undefined && (typeof second.id !== "string" || second.id.length === 0))
	);
}

/** Merge a session's artifact dir into another without overwriting destination files. */
export async function copySessionArtifacts(sourceSessionFile: string, destinationSessionFile: string): Promise<void> {
	let realSource = sourceSessionFile;
	try {
		realSource = await fs.promises.realpath(sourceSessionFile);
	} catch {
		// Unresolvable symlink or missing source falls back to the caller-supplied path.
	}
	const srcDir = artifactsDirectoryFor(realSource);
	const dstDir = artifactsDirectoryFor(destinationSessionFile);
	if (!srcDir || !dstDir || path.resolve(srcDir) === path.resolve(dstDir)) return;
	try {
		if ((await fs.promises.stat(srcDir)).isDirectory()) {
			await fs.promises.mkdir(dstDir, { recursive: true });
			await fs.promises.cp(srcDir, dstDir, { recursive: true, force: false, errorOnExist: false });
		}
	} catch (error) {
		if (!isEnoent(error)) {
			logger.warn("Failed to copy session artifacts", {
				sourceArtifactsDir: srcDir,
				destinationArtifactsDir: dstDir,
				error: toError(error).message,
			});
		}
	}
}

function artifactIdOf(name: string, prefix: string): string | undefined {
	if (prefix !== "local/") return undefined;
	const id = spillIdOfFileName(name);
	return id === undefined ? undefined : String(id);
}

async function moveEntryWithoutReplacing(from: string, to: string, isDirectory: boolean): Promise<void> {
	if (isDirectory) {
		await fs.promises.rename(from, to);
		return;
	}
	try {
		await fs.promises.link(from, to);
	} catch (err) {
		if (isEexist(err)) throw err;
		await fs.promises.copyFile(from, to, fs.constants.COPYFILE_EXCL);
	}
	try {
		await fs.promises.unlink(from);
	} catch (err) {
		if (!isEnoent(err)) logger.debug("Artifact placed but its source copy could not be removed", { from, to });
	}
}

async function destinationOccupancy(
	destination: string,
	prefix: string,
): Promise<{ occupants: Map<string, fs.Dirent>; takenIds: Set<string> }> {
	const present = await fs.promises.readdir(destination, { withFileTypes: true });
	const occupants = new Map(present.map(e => [e.name, e]));
	const takenIds = new Set<string>();
	for (const entry of present) {
		const id = artifactIdOf(entry.name, prefix);
		if (id !== undefined) takenIds.add(id);
	}
	return { occupants, takenIds };
}

async function mergeDirectoryInto(
	source: string,
	destination: string,
	stranded: string[] = [],
	prefix = "",
): Promise<string[]> {
	let { occupants, takenIds } = await destinationOccupancy(destination, prefix);
	const strandedBefore = stranded.length;
	for (const entry of await fs.promises.readdir(source, { withFileTypes: true })) {
		const from = path.join(source, entry.name);
		const to = path.join(destination, entry.name);
		const label = prefix + entry.name;
		const id = artifactIdOf(entry.name, prefix);
		try {
			if (id !== undefined) ({ occupants, takenIds } = await destinationOccupancy(destination, prefix));
			const occupant = occupants.get(entry.name);
			if (occupant === undefined && (id === undefined || !takenIds.has(id))) {
				if (entry.isDirectory()) {
					try {
						await moveEntryWithoutReplacing(from, to, true);
					} catch (err) {
						if (!isFsError(err) || err.code !== "EXDEV") throw err;
						await fs.promises.mkdir(to);
						await mergeDirectoryInto(from, to, stranded, `${label}/`);
					}
				} else {
					await moveEntryWithoutReplacing(from, to, false);
				}
			} else if (occupant?.isDirectory() && entry.isDirectory()) {
				await mergeDirectoryInto(from, to, stranded, `${label}/`);
			} else {
				stranded.push(`${label} (${occupant === undefined ? "id" : "name"} taken)`);
			}
		} catch (err) {
			if (!isEnoent(err)) stranded.push(`${label} (${isFsError(err) ? err.code : String(err)})`);
		}
	}
	try {
		await fs.promises.rmdir(source);
	} catch (err) {
		if (!isEnoent(err) && (stranded.length === strandedBefore || !isEnotempty(err))) {
			stranded.push(`${prefix || "."} (${isFsError(err) ? err.code : String(err)})`);
		}
	}
	return stranded;
}

async function relocateArtifactsDirectory(source: string, destination: string): Promise<"renamed" | "merged"> {
	try {
		await fs.promises.rename(source, destination);
		return "renamed";
	} catch (err) {
		const [occupant, origin] = await Promise.all([
			fs.promises.lstat(destination).catch((statErr: unknown) => {
				if (isEnoent(statErr)) return null;
				throw err;
			}),
			fs.promises.lstat(source),
		]);
		if (occupant === null && origin.isDirectory() && isFsError(err) && err.code === "EXDEV") {
			await fs.promises.mkdir(destination);
		} else if (occupant === null || !occupant.isDirectory() || !origin.isDirectory()) {
			throw err;
		}
	}
	const stranded = await mergeDirectoryInto(source, destination);
	if (stranded.length > 0) {
		logger.warn("Merged session artifacts into an existing directory; some entries left at source", {
			source,
			destination,
			stranded,
		});
	} else {
		logger.info("Merged session artifacts into an existing directory", { source, destination });
	}
	return "merged";
}

/** Walk up past parent artifacts dirs so poisoned child crumbs resolve to the interactive root. */
function resolveBreadcrumbToInteractiveRoot(sessionFile: string): string {
	let current = path.resolve(sessionFile);
	for (let depth = 0; depth < 8; depth++) {
		const parent = `${path.dirname(current)}.jsonl`;
		if (!fs.existsSync(parent)) return current;
		current = parent;
	}
	return current;
}

function emptyUsageStatistics(): UsageStatistics {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		orchestrationInput: 0,
		orchestrationOutput: 0,
		orchestrationCacheRead: 0,
		premiumRequests: 0,
		cost: 0,
		subagentCost: 0,
		aiuNano: 0,
		aiuUnknownCalls: 0,
	};
}

function taskUsageFrom(details: unknown): Usage | undefined {
	if (details === null || typeof details !== "object") return undefined;
	const u = (details as Record<string, unknown>).usage;
	return u !== null && typeof u === "object" ? (u as Usage) : undefined;
}

function entryUsage(entry: SessionEntry): Usage | undefined {
	if (entry.type === "model_usage") return entry.usage;
	if (entry.type !== "message") return undefined;
	if (entry.message.role === "assistant") return entry.message.usage;
	return entry.message.role === "toolResult" && entry.message.toolName === "task"
		? taskUsageFrom(entry.message.details)
		: undefined;
}

function aiuCallOf(entry: SessionEntry): AiuCall | undefined {
	if (entry.type === "model_usage") return entry;
	return entry.type === "message" && entry.message.role === "assistant" ? entry.message : undefined;
}

function addUsage(target: UsageStatistics, usage: Usage | undefined): void {
	if (!usage) return;
	target.input += usage.input;
	target.output += usage.output;
	target.cacheRead += usage.cacheRead;
	target.cacheWrite += usage.cacheWrite;
	target.totalTokens += usage.totalTokens;
	target.orchestrationInput += usage.orchestration?.input ?? 0;
	target.orchestrationOutput += usage.orchestration?.output ?? 0;
	target.orchestrationCacheRead += usage.orchestration?.cacheRead ?? 0;
	target.premiumRequests += usage.premiumRequests ?? 0;
	target.cost += usage.cost.total;
}

function resetUsageCost(usage: Usage | undefined): void {
	if (!usage) return;
	usage.cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 };
	usage.credits = undefined;
	usage.premiumRequests = undefined;
	usage.aiu = undefined;
	usage.aiuMissing = undefined;
}

function resetTaskResultBilling(details: unknown): void {
	if (!isTaskToolDetails(details)) return;
	resetUsageCost(taskUsageFrom(details));
	for (const result of details.results) {
		if (result === null || typeof result !== "object") continue;
		resetUsageCost(taskUsageFrom(result));
		const nested = result.extractedToolData?.task;
		if (Array.isArray(nested)) for (const t of nested) resetTaskResultBilling(t);
	}
	if (Array.isArray(details.progress)) {
		for (const item of details.progress) {
			if (item === null || typeof item !== "object") continue;
			if (typeof item.cost === "number") item.cost = 0;
			resetTaskResultBilling(item.inflightTaskDetails);
			const nested = item.extractedToolData?.task;
			if (Array.isArray(nested)) for (const t of nested) resetTaskResultBilling(t);
		}
	}
}

function inheritedMarkerWithin(
	kept: readonly SessionEntry[],
	all: readonly SessionEntry[],
	marker: string | undefined,
): string | undefined {
	if (marker === undefined) return undefined;
	const pos = new Map(all.map((entry, idx) => [entry.id, idx]));
	const markerAt = pos.get(marker);
	if (markerAt === undefined) return undefined;
	let inherited: string | undefined;
	for (const entry of kept) {
		const at = pos.get(entry.id);
		if (at !== undefined && at <= markerAt) inherited = entry.id;
	}
	return inherited;
}

function inheritedPrefixEnd(marker: string | undefined, entries: readonly SessionEntry[]): string | undefined {
	if (marker !== undefined) return marker;
	let prev: string | undefined;
	let end: string | undefined;
	for (const entry of entries) {
		if (entry.type === "custom" && entry.customType === TAN_FORK_BOUNDARY_CUSTOM_TYPE) end = prev;
		else prev = entry.id;
	}
	return end;
}

function isDraftOnlyMetadataEntry(entry: SessionEntry): boolean {
	switch (entry.type) {
		case "model_change":
		case "thinking_level_change":
		case "service_tier_change":
		case "mode_change":
		case "credential_pin":
			return true;
		case "custom":
			return entry.customType === SESSION_ACTIVATION_CUSTOM_TYPE;
		default:
			return false;
	}
}

function orderedByTimestamp(a: SessionTreeNode, b: SessionTreeNode): number {
	return new Date(a.entry.timestamp).getTime() - new Date(b.entry.timestamp).getTime();
}

function entriesByTimestamp(a: SessionEntry, b: SessionEntry): number {
	return new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime();
}

function sameTreePosition(a: SessionTreePosition | undefined, b: SessionTreePosition | undefined): boolean {
	if (a === undefined || b === undefined) return a === b;
	return a.ahead === b.ahead && a.branch?.index === b.branch?.index && a.branch?.count === b.branch?.count;
}

export function lastModelChangeRole(
	branch: readonly SessionEntry[],
	options?: { skipEphemeral?: boolean },
): string | undefined {
	for (let i = branch.length - 1; i >= 0; i--) {
		const entry = branch[i];
		if (entry.type !== "model_change") continue;
		const role = entry.role ?? "default";
		if (options?.skipEphemeral && (role === EPHEMERAL_MODEL_CHANGE_ROLE || role === PREWALK_MODEL_CHANGE_ROLE))
			continue;
		return role;
	}
	return undefined;
}

export function conversationTip(
	entries: readonly SessionEntry[],
	branch: readonly SessionEntry[],
): SessionEntry | undefined {
	const branchTip = branch.findLast(movesConversation);
	return branchTip && branchTip === entries.findLast(movesConversation) ? branchTip : undefined;
}

class SessionEntryIndex {
	#entriesById = new Map<string, SessionEntry>();
	#children = new Map<string | null, SessionEntry[]>();
	#withUserTurn = new Set<string>();
	#labels = new Map<string, string>();
	#leaf: string | null = null;
	#usage = emptyUsageStatistics();
	#generation = 0;
	#branchCache: { leaf: string | null | undefined; generation: number; branch: SessionEntry[] } | undefined;
	#treePositionMemo: { generation: number; position: SessionTreePosition | undefined } | undefined;
	#compactionMemo: { branch: readonly SessionEntry[]; scanned: number; count: number } | undefined;

	clear(): void {
		this.#entriesById.clear();
		this.#children.clear();
		this.#withUserTurn.clear();
		this.#labels.clear();
		this.#leaf = null;
		this.#usage = emptyUsageStatistics();
		this.#generation++;
		this.#branchCache = undefined;
		this.#compactionMemo = undefined;
		// Keep `#treePositionMemo` across rebuilds so an unchanged position object stays `===`.
	}

	/**
	 * Single-pass rebuild with exact eager insertion semantics (duplicate IDs,
	 * `#children` insertion order, insertion-time AIU & `#withUserTurn`), plus an
	 * O(1) `#branchCache` seed for linear unbranched journals without duplicate IDs.
	 */
	rebuild(entries: readonly SessionEntry[], normalizeUsage = false): number {
		this.clear();
		let repairedUsage = 0;
		let linear = true;
		let prevId: string | null = null;
		for (let i = 0; i < entries.length; i++) {
			const entry = entries[i];
			if (
				normalizeUsage &&
				entry.type === "message" &&
				entry.message.role === "assistant" &&
				normalizeAssistantUsage(entry.message)
			) {
				repairedUsage++;
			}
			if (linear) {
				const isNew = !this.#entriesById.has(entry.id);
				const nextLeaf = sessionEntryLeafId(entry);
				if (!isNew || nextLeaf !== entry.id || entry.parentId !== prevId) linear = false;
				else prevId = entry.id;
			}
			this.insert(entry);
		}
		// A captured late-usage leaf can dangle after its target was rolled back or rewritten away.
		if (this.#leaf !== null && !this.#entriesById.has(this.#leaf)) {
			this.setLeaf(lastSelfSelectedLeafId(entries));
		} else if (linear && entries.length > 0) {
			this.#branchCache = { leaf: this.#leaf, generation: this.#generation, branch: entries.slice() };
		}
		return repairedUsage;
	}

	insert(entry: SessionEntry): void {
		const previousLeaf = this.#leaf;
		const isNew = !this.#entriesById.has(entry.id);
		this.#entriesById.set(entry.id, entry);
		// Late usage is physically last but replays to the active leaf captured at append time.
		const nextLeaf = sessionEntryLeafId(entry);
		this.#leaf = nextLeaf;
		this.#generation++;
		const cache = this.#branchCache;
		if (
			isNew &&
			nextLeaf === entry.id &&
			cache !== undefined &&
			cache.generation === this.#generation - 1 &&
			cache.leaf === previousLeaf &&
			entry.parentId === previousLeaf &&
			entry.parentId !== null
		) {
			cache.branch.push(entry);
			cache.leaf = entry.id;
			cache.generation = this.#generation;
		} else {
			this.#branchCache = undefined;
		}

		// Keep all inserted entries (including duplicate IDs) in insertion order.
		const bucket = this.#children.get(entry.parentId);
		if (bucket) bucket.push(entry);
		else this.#children.set(entry.parentId, [entry]);
		// A child indexed before its parent (an out-of-order journal) already holds a user turn.
		if (isUserRequestEntry(entry) || this.#children.get(entry.id)?.some(child => this.#withUserTurn.has(child.id))) {
			this.#markUserTurn(entry);
		}

		if (entry.type === "label") {
			if (entry.label) this.#labels.set(entry.targetId, entry.label);
			else this.#labels.delete(entry.targetId);
		}

		const usage = entryUsage(entry);
		addUsage(this.#usage, usage);
		// Completed `task` results carry the child's spend; tracked apart so the
		// status line can split the session's own cost from its subagents'.
		if (usage && entry.type === "message" && entry.message.role === "toolResult") {
			this.#usage.subagentCost += usage.cost.total;
		}
		// Credits count per inserted entry; a reset fork's copies had theirs cleared.
		const call = aiuCallOf(entry);
		const aiu = call ? callAiu(call) : undefined;
		if (aiu === "unknown") this.#usage.aiuUnknownCalls++;
		else if (aiu !== undefined) this.#usage.aiuNano += aiu;
	}

	has(id: string): boolean {
		return this.#entriesById.has(id);
	}

	get(id: string): SessionEntry | undefined {
		return this.#entriesById.get(id);
	}

	entriesById(): Map<string, SessionEntry> {
		return this.#entriesById;
	}

	leafId(): string | null {
		return this.#leaf;
	}

	leafEntry(): SessionEntry | undefined {
		return this.#leaf ? this.#entriesById.get(this.#leaf) : undefined;
	}

	setLeaf(id: string | null): void {
		if (this.#leaf === id) return;
		this.#leaf = id;
		this.#generation++;
		this.#branchCache = undefined;
	}

	detachBranchView(): void {
		this.#branchCache = undefined;
	}

	#markUserTurn(entry: SessionEntry): void {
		let cursor: SessionEntry | undefined = entry;
		while (cursor && !this.#withUserTurn.has(cursor.id)) {
			this.#withUserTurn.add(cursor.id);
			cursor = cursor.parentId === null ? undefined : this.#entriesById.get(cursor.parentId);
		}
	}

	treePosition(): SessionTreePosition | undefined {
		const memo = this.#treePositionMemo;
		if (memo?.generation === this.#generation) return memo.position;
		const pathEntries = this.branchView();
		let branch: SessionTreePosition["branch"];
		for (let i = pathEntries.length - 1; i >= 0 && branch === undefined; i--) {
			const entry = pathEntries[i]!;
			const siblings = this.#children.get(entry.parentId);
			if (!siblings || siblings.length < 2) continue;
			const branches = siblings.filter(s => s === entry || this.#withUserTurn.has(s.id));
			if (branches.length < 2) continue;
			branches.sort(entriesByTimestamp);
			branch = { index: branches.indexOf(entry) + 1, count: branches.length };
		}
		let ahead = 0;
		const seen = new Set<string>();
		let cursor = this.#leaf;
		while (true) {
			const next = this.#children
				.get(cursor)
				?.filter(c => this.#withUserTurn.has(c.id))
				.sort(entriesByTimestamp)
				.at(-1);
			if (!next || seen.has(next.id)) break;
			seen.add(next.id);
			if (isUserRequestEntry(next)) ahead++;
			cursor = next.id;
		}
		const nextPos = branch === undefined ? (ahead === 0 ? undefined : { ahead }) : { branch, ahead };
		const position = memo && sameTreePosition(memo.position, nextPos) ? memo.position : nextPos;
		this.#treePositionMemo = { generation: this.#generation, position };
		return position;
	}

	compactionCount(): number {
		const branch = this.branchView();
		let memo = this.#compactionMemo;
		if (memo?.branch !== branch) memo = this.#compactionMemo = { branch, scanned: 0, count: 0 };
		for (; memo.scanned < branch.length; memo.scanned++) {
			if (branch[memo.scanned]!.type === "compaction") memo.count++;
		}
		return memo.count;
	}

	childrenOf(parentId: string): SessionEntry[] {
		return [...(this.#children.get(parentId) ?? [])];
	}

	labelFor(id: string): string | undefined {
		return this.#labels.get(id);
	}

	labelsInEffect(): IterableIterator<[string, string]> {
		return this.#labels.entries();
	}

	usageSnapshot(): UsageStatistics {
		return { ...this.#usage };
	}

	pathTo(id: string | null | undefined = this.#leaf): SessionEntry[] {
		return id === undefined || id === this.#leaf ? this.branchView().slice() : this.#walk(id);
	}

	predictionTurnId(leafId: string): string | undefined {
		const leaf = this.#entriesById.get(leafId);
		if (leaf?.type === "message" && leaf.message.role === "assistant") return leaf.id;
		const branch = leafId === this.#leaf ? this.branchView() : this.#walk(leafId);
		return branch.findLast(e => e.type === "message" && e.message.role === "assistant")?.id;
	}

	branchView(): readonly SessionEntry[] {
		const cache = this.#branchCache;
		if (cache !== undefined && cache.generation === this.#generation) return cache.branch;
		const branch = this.#walk(this.#leaf);
		this.#branchCache = { leaf: this.#leaf, generation: this.#generation, branch };
		return branch;
	}

	#walk(leaf: string | null): SessionEntry[] {
		const branch: SessionEntry[] = [];
		const seen = new Set<string>();
		let cursor = leaf ? this.#entriesById.get(leaf) : undefined;
		while (cursor && !seen.has(cursor.id)) {
			seen.add(cursor.id);
			branch.push(cursor);
			cursor = cursor.parentId ? this.#entriesById.get(cursor.parentId) : undefined;
		}
		branch.reverse();
		return branch;
	}

	tree(entries: readonly SessionEntry[]): SessionTreeNode[] {
		const nodes = new Map<string, SessionTreeNode>();
		const roots: SessionTreeNode[] = [];
		for (const entry of entries) {
			nodes.set(entry.id, { entry, children: [], label: this.#labels.get(entry.id) });
		}
		for (const entry of entries) {
			const node = nodes.get(entry.id)!;
			const parent = entry.parentId === null || entry.parentId === entry.id ? undefined : nodes.get(entry.parentId);
			if (parent) parent.children.push(node);
			else roots.push(node);
		}
		const stack = [...roots];
		while (stack.length > 0) {
			const node = stack.pop()!;
			node.children.sort(orderedByTimestamp);
			stack.push(...node.children);
		}
		return roots;
	}
}

export type ReadonlySessionManager = Pick<
	SessionManager,
	| "getCwd"
	| "getRecordedCwd"
	| "getSessionDir"
	| "getSessionId"
	| "getSessionFile"
	| "getSessionName"
	| "getArtifactsDir"
	| "ensureOnDisk"
	| "getArtifactManager"
	| "allocateArtifactPath"
	| "saveArtifact"
	| "getArtifactPath"
	| "getLeafId"
	| "getLeafEntry"
	| "getEntry"
	| "getLabel"
	| "getBranch"
	| "getHeader"
	| "getEntries"
	| "getTree"
	| "getUsageStatistics"
	| "putBlob"
	| "putBlobSync"
>;

interface SessionManagerStateSnapshot {
	cwd: string;
	sessionDir: string;
	sessionStorageDirs: readonly string[];
	sessionId: string;
	sessionName: string | undefined;
	titleSource: SessionTitleSource | undefined;
	sessionFile: string | undefined;
	expectedDiskSize: number | null;
	titleUpdatedAt: string;
	hasTitleSlot: boolean;
	onDisk: boolean;
	needsRewrite: boolean;
	draftOnlySessionCleanupArmed: boolean;
	fallbackRuntimeOnly: boolean;
	taskSiblingCandidate: string | undefined;
	header: SessionHeader;
	entries: SessionEntry[];
}

interface AtomicEntryBatch {
	collecting: boolean;
	entryIds: Set<string>;
	deferredNotifications: SessionEntry[];
	preBatchLeafId: string | null;
	externalLeafChanged: boolean;
	externalLeafId: string | null;
}

interface SessionBodyStamp {
	entries: readonly SessionEntry[];
	entryCount: number;
	lastEntry: SessionEntry | undefined;
	revision: number;
	prefix: string;
}

interface SessionFileBody {
	lines: string[];
	bytes: number;
	stamp: SessionBodyStamp;
}

function textMatchesLines(text: string, lines: readonly string[]): boolean {
	let offset = 0;
	for (const line of lines) {
		if (!text.startsWith(line, offset)) return false;
		offset += line.length;
	}
	return offset === text.length;
}

export class SessionManager {
	#cwd: string;
	#additionalDirectories: string[] = [];
	#fallbackRuntimeOnly = false;
	#sessionDir: string;
	#sessionStorageDirs: readonly string[];
	readonly #persist: boolean;
	readonly #storage: SessionStorage;
	readonly #blobs: BlobStore;
	readonly #origin: SessionOrigin | undefined;

	#sessionId = "";
	#taskSiblingCandidate: string | undefined;
	#sessionName: string | undefined;
	#titleSource: SessionTitleSource | undefined;
	#titleRevision = 0;
	#branchNavigationRevision = 0;
	#bodyRevision = 0;
	#sessionFile: string | undefined;
	#header!: SessionHeader;
	#titleUpdatedAt = "";
	#hasTitleSlot = true;
	#entries: SessionEntry[] = [];
	#index = new SessionEntryIndex();

	#fileIsCurrent = false;
	#rewriteRequired = false;
	#expectedDiskSize: number | null = null;
	#deferredPublishGen = 0;
	#forceFileCreation = false;
	#draftOnlySessionCleanupArmed = false;

	onEntryAppended?: (entry: SessionEntry) => void;

	#turnBudgetTotal: number | null = null;
	#turnBudgetHard = false;
	#turnOutputBaseline = 0;
	#turnEvalOutput = 0;

	#writer: SessionStorageWriter | undefined;
	#released = false;
	#entriesReleased = false;
	#diskTail: Promise<void> = Promise.resolve();
	#diskFailure: Error | undefined;
	#diskFailureLogged = false;
	#atomicPersistenceTail: Promise<void> = Promise.resolve();
	#pendingDurabilityNotifications: SessionEntry[] = [];
	#diskEpoch = 0;
	// Disk epoch owning the active rewrite fence; only its owner may clear it.
	#atomicRewriteFenceEpoch: number | null = null;
	#atomicRewriteDirty = false;
	#unsavedWaitingEntry: SessionEntry | undefined;
	#sealSupersededWaitingEntries = false;
	#landedRewrite: { sessionFile: string; entryCount: number; lastEntry: SessionEntry | undefined } | undefined;
	#sessionFileRelocating: { source: string; dest: string; copying?: boolean } | null = null;
	#atomicEntryBatch: AtomicEntryBatch | undefined;

	#artifactManager: ArtifactManager | null = null;
	#artifactManagerLocalRoot: string | null = null;
	#adoptedArtifactManager: ArtifactManagerApi | null = null;
	#suppressBreadcrumb = false;
	#keepText: KeepText | undefined;
	#writeLock: WriteLock | undefined;
	#breadcrumbFresh = false;
	#sessionNameChangedCallbacks = new Set<() => void>();
	#locationChangedCallbacks = new Set<() => void>();
	#persistenceErrorCallbacks = new Set<(error: Error) => void>();
	#persistenceNoticeCallbacks = new Set<(notice: SessionPersistenceNotice) => void>();
	#persistenceNotices: SessionPersistenceNotice[] = [];
	#sessionClaim: { sessionId: string; release: (() => void) | undefined } | undefined;
	#pendingArtifactCopy: { sessionFile: string; done: Promise<void> } | undefined;

	private constructor(
		cwd: string,
		sessionDir: string,
		persist: boolean,
		storage: SessionStorage,
		sessionStorageDirs?: readonly string[],
	) {
		this.#cwd = cwd;
		this.#sessionDir = sessionDir ? path.resolve(sessionDir) : sessionDir;
		this.#sessionStorageDirs = sessionStorageDirs ?? (persist && this.#sessionDir ? [this.#sessionDir] : []);
		this.#persist = persist;
		this.#storage = storage;
		this.#blobs = new BlobStore(getBlobsDir());
		this.#origin = parseSessionOrigin($env.PI_SESSION_ORIGIN);
		if (persist && sessionDir) this.#storage.ensureDirSync(this.#sessionDir);
	}

	#rememberBreadcrumb(cwd: string, sessionFile: string, fresh = false): void {
		this.#breadcrumbFresh = fresh;
		if (this.#suppressBreadcrumb || this.#origin) return;
		writeTerminalBreadcrumb(cwd, sessionFile, fresh, {
			remoteStorage: !(this.#storage instanceof FileSessionStorage),
		});
	}

	#materializeBreadcrumb(): void {
		if (this.#breadcrumbFresh && this.#sessionFile) this.#rememberBreadcrumb(this.#cwd, this.#sessionFile, false);
	}

	#clearDiskError(): void {
		this.#diskFailure = undefined;
		this.#diskFailureLogged = false;
	}

	#invokePersistenceObserver<T>(observer: (value: T) => void, value: T): void {
		try {
			observer(value);
		} catch (err) {
			logger.warn("Session persistence observer failed", { error: toError(err).message });
		}
	}

	#noteDiskFailure(errorLike: unknown): Error {
		const error = toError(errorLike);
		if (!this.#diskFailure) this.#diskFailure = error;
		forgetExternalizedBlobs(this.#blobs);
		if (!this.#diskFailureLogged) {
			this.#diskFailureLogged = true;
			logger.error("Session persistence error.", {
				sessionFile: this.#sessionFile,
				error: error.message,
				stack: error.stack,
			});
			for (const observer of this.#persistenceErrorCallbacks) this.#invokePersistenceObserver(observer, error);
		}
		return this.#diskFailure;
	}

	#notifyPersistenceNotice(notice: SessionPersistenceNotice): void {
		logger.warn("Session moved to a new file", { ...notice });
		this.#persistenceNotices.push(notice);
		for (const observer of this.#persistenceNoticeCallbacks) this.#invokePersistenceObserver(observer, notice);
	}

	#claimSession(options?: { draftCwd?: string; draftDirectories?: readonly string[] }): void {
		const sessionId = this.#sessionId;
		const sessionFile = this.#sessionFile;
		if (!this.#persist || !sessionFile || !this.#storage.claimSession) return;
		const current = this.#sessionClaim;
		if (current?.sessionId === sessionId && current.release) return;
		if (current && current.sessionId !== sessionId) current.release?.();
		this.#sessionClaim = {
			sessionId,
			release: this.#storage.claimSession(sessionId, sessionFile, options) ?? undefined,
		};
	}

	#sessionOwnedElsewhere(): boolean {
		if (this.#released || this.#sessionFileRelocating) return false;
		this.#claimSession();
		const claim = this.#sessionClaim;
		return claim !== undefined && claim.sessionId === this.#sessionId && claim.release === undefined;
	}

	#conflictedSessionFile(error: unknown): string | undefined {
		const sessionFile = this.#sessionFile;
		if (
			!(error instanceof SessionWriteConflictError) ||
			error.expectedSize === null ||
			!sessionFile ||
			path.resolve(error.path) !== path.resolve(sessionFile) ||
			!this.#persist ||
			this.#released ||
			this.#sessionFileRelocating ||
			this.#storage.defersSyncPublish
		) {
			return undefined;
		}
		return sessionFile;
	}

	#foreignEntriesIn(content: string): SessionEntry[] | undefined {
		const { entries, invalidHeader } = parseSessionContent(content);
		const header = entries[0];
		if (invalidHeader || header?.type !== "session" || header.id !== this.#sessionId) return undefined;
		const foreign: SessionEntry[] = [];
		for (let i = 1; i < entries.length; i++) {
			const entry = entries[i] as SessionEntry;
			if (!this.#index.has(entry.id)) foreign.push(entry);
		}
		return foreign;
	}

	#adoptForeignEntries(foreign: readonly SessionEntry[], diskSize: number): void {
		const leaf = this.#index.leafId();
		let adopted = 0;
		for (const entry of foreign) {
			if (this.#index.has(entry.id)) continue;
			this.#entries.push(entry);
			this.#index.insert(entry);
			adopted++;
		}
		this.#index.setLeaf(leaf);
		this.#expectedDiskSize = diskSize;
		if (adopted > 0)
			logger.warn("Kept session entries another writer added", { sessionFile: this.#sessionFile, adopted });
	}

	#recoverFromWriteConflictSync(error: unknown, recoveries: number): string | undefined {
		const contested = this.#conflictedSessionFile(error);
		if (!contested) return undefined;
		if (recoveries >= MAX_WRITE_CONFLICT_RECOVERIES) return this.#moveOffSessionFile("contested");
		if (!this.#storage.readTextSync) return undefined;
		let content: string;
		try {
			content = this.#storage.readTextSync(contested);
		} catch (readError) {
			if (!isEnoent(readError)) return this.#moveOffSessionFile("replaced");
			this.#expectedDiskSize = null;
			return contested;
		}
		const foreign = this.#foreignEntriesIn(content);
		if (!foreign) return this.#moveOffSessionFile("replaced");
		resolveBlobRefsInEntriesSync(foreign, this.#blobs);
		this.#adoptForeignEntries(foreign, Buffer.byteLength(content, "utf8"));
		return contested;
	}

	async #recoverFromWriteConflict(error: unknown, recoveries: number): Promise<string | undefined> {
		const contested = this.#conflictedSessionFile(error);
		if (!contested) return undefined;
		if (recoveries >= MAX_WRITE_CONFLICT_RECOVERIES) return this.#moveOffSessionFile("contested");
		const epoch = this.#diskEpoch;
		let content: string;
		try {
			content = await this.#storage.readText(contested);
		} catch (readError) {
			if (this.#diskEpoch !== epoch || this.#sessionFile !== contested) return this.#sessionFile;
			if (!isEnoent(readError)) return this.#moveOffSessionFile("replaced");
			this.#expectedDiskSize = null;
			return contested;
		}
		if (this.#diskEpoch !== epoch || this.#sessionFile !== contested) return this.#sessionFile;
		const foreign = this.#foreignEntriesIn(content);
		if (!foreign) return this.#moveOffSessionFile("replaced");
		await resolveBlobRefsInEntries(foreign, this.#blobs);
		if (this.#diskEpoch !== epoch || this.#sessionFile !== contested) return this.#sessionFile;
		this.#adoptForeignEntries(foreign, Buffer.byteLength(content, "utf8"));
		return contested;
	}

	#moveOffSessionFile(reason: SessionPersistenceNotice["reason"]): string {
		const from = this.#sessionFile as string;
		const previousSessionId = this.#sessionId;
		const timestamp = nowIso();
		this.#sessionId = mintSessionId();
		this.#taskSiblingCandidate = undefined;
		const to = path.join(path.dirname(from), `${fileSafeTimestamp(timestamp)}_${this.#sessionId}.jsonl`);
		const { type: _t, id: _i, timestamp: _ts, parentSession: _p, continuationOf: _c, ...carried } = this.#header;
		this.#header = {
			type: "session",
			id: this.#sessionId,
			timestamp,
			parentSession: previousSessionId,
			continuationOf: previousSessionId,
			...carried,
			providerPromptCacheKey: SessionManager.getInheritedProviderPromptCacheKey(this.#header),
		};
		this.#closeWriterEventually();
		this.#sessionFile = to;
		this.#expectedDiskSize = null;
		this.#fileIsCurrent = false;
		this.#rewriteRequired = true;
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		this.#pendingArtifactCopy = { sessionFile: to, done: copySessionArtifacts(from, to) };
		this.#rememberBreadcrumb(this.#cwd, to);
		this.#claimSession();
		this.#notifyPersistenceNotice({ reason, from, to });
		return to;
	}

	#scheduleDiskWork(
		work: () => Promise<void>,
		options: { ignorePriorError?: boolean; ignoreEpoch?: boolean; epoch?: number } = {},
	): Promise<void> {
		const epoch = options.epoch ?? this.#diskEpoch;
		const reported = this.#diskTail
			.catch(() => undefined)
			.then(async () => {
				if (!options.ignoreEpoch && epoch !== this.#diskEpoch) return;
				if (this.#diskFailure && !options.ignorePriorError) throw this.#diskFailure;
				await work();
			})
			.catch(err => {
				throw this.#noteDiskFailure(err);
			});
		this.#diskTail = reported.catch(() => undefined);
		return reported;
	}

	async #withAtomicPersistenceLock<T>(operation: () => Promise<T>): Promise<T> {
		const predecessor = this.#atomicPersistenceTail;
		const turn = Promise.withResolvers<void>();
		this.#atomicPersistenceTail = predecessor.catch(() => undefined).then(() => turn.promise);
		await predecessor.catch(() => undefined);
		try {
			return await operation();
		} finally {
			turn.resolve();
		}
	}

	async #drainAndCloseWriter(): Promise<void> {
		try {
			await this.#scheduleDiskWork(() => this.#closeWriterHandle(), { ignorePriorError: true, ignoreEpoch: true });
		} finally {
			this.#writer = undefined;
			this.#diskTail = Promise.resolve();
		}
	}

	#closeWriterEventually(): void {
		const writer = this.#writer;
		this.#writer = undefined;
		if (writer) void writer.close().catch(() => undefined);
	}

	async #closeWriterHandle(): Promise<void> {
		const writer = this.#writer;
		if (!writer) return;
		this.#writer = undefined;
		await writer.close();
	}

	#latchIndeterminate(operationError: Error, recoveryErrors: readonly Error[]): SessionPersistenceIndeterminateError {
		const error = new SessionPersistenceIndeterminateError(operationError, recoveryErrors);
		this.#diskFailure = error;
		forgetExternalizedBlobs(this.#blobs);
		if (!this.#diskFailureLogged) {
			this.#diskFailureLogged = true;
			logger.error("Session persistence became indeterminate.", {
				sessionFile: this.#sessionFile,
				error: error.message,
			});
			for (const observer of this.#persistenceErrorCallbacks) this.#invokePersistenceObserver(observer, error);
		}
		return error;
	}

	#notifyDurableEntries(entries: readonly SessionEntry[] = []): void {
		const notifications = [...this.#pendingDurabilityNotifications, ...entries];
		this.#pendingDurabilityNotifications = [];
		const seen = new Set<string>();
		for (const entry of notifications) {
			if (seen.has(entry.id)) continue;
			seen.add(entry.id);
			this.#notifyEntryAppended(entry);
		}
	}

	async #authoritativelyRewriteCurrentStateLocked(operationError: Error): Promise<void> {
		if (this.#released) {
			logger.warn("Skipped authoritative session repair after terminal release", { error: String(operationError) });
			return;
		}
		if (!this.#persist || !this.#sessionFile) return;
		const previousDiskTail = this.#diskTail;
		const writer = this.#writer;
		this.#diskEpoch++;
		const epoch = this.#diskEpoch;
		this.#writer = undefined;
		this.#diskTail = Promise.resolve();
		this.#forceFileCreation = true;
		this.#fileIsCurrent = false;
		this.#rewriteRequired = true;
		this.#atomicRewriteFenceEpoch = epoch;
		if (!this.#diskFailure) this.#diskFailure = operationError;
		try {
			await previousDiskTail.catch(() => undefined);
			let closeError: Error | undefined;
			if (writer) {
				try {
					await writer.close();
				} catch (error) {
					closeError = toError(error);
				}
			}
			let drainError: Error | undefined;
			try {
				await this.#storage.drain();
			} catch (error) {
				drainError = toError(error);
			}
			if (writer?.isOpen()) {
				throw this.#latchIndeterminate(operationError, [
					closeError ?? new Error("Failed to close session writer before authoritative repair."),
					...(drainError ? [drainError] : []),
				]);
			}
			do {
				this.#atomicRewriteDirty = false;
				const sessionFile = this.#sessionFile;
				if (!sessionFile)
					throw this.#latchIndeterminate(operationError, [
						new Error("Session file disappeared during authoritative repair."),
					]);
				await this.#publishAuthoritativeBody(
					sessionFile,
					operationError,
					() => !this.#released && this.#diskEpoch === epoch,
				);
				if (this.#diskEpoch !== epoch) {
					throw this.#latchIndeterminate(operationError, [
						new Error("Authoritative session repair was superseded before verification."),
					]);
				}
			} while (this.#atomicRewriteDirty);
			this.#fileIsCurrent = true;
			this.#rewriteRequired = false;
			this.#hasTitleSlot = true;
			this.#clearDiskError();
		} catch (error) {
			if (error instanceof SessionPersistenceIndeterminateError) throw error;
			throw this.#latchIndeterminate(operationError, [toError(error)]);
		} finally {
			// Clear the fence only when this repair still owns it so a newer rewrite's fence survives.
			if (this.#atomicRewriteFenceEpoch === epoch) this.#atomicRewriteFenceEpoch = null;
		}
	}

	async #publishAuthoritativeBody(
		sessionFile: string,
		operationError: Error,
		commitGuard?: () => boolean,
		recoveries = 0,
	): Promise<void> {
		const target =
			sessionFile === this.#sessionFile && this.#sessionOwnedElsewhere()
				? this.#moveOffSessionFile("open-elsewhere")
				: sessionFile;
		const body = this.#serializeBody();
		const options = { expectedSize: this.#expectedDiskSize, commitGuard };
		try {
			await (this.#storage.writeLinesAtomic
				? this.#storage.writeLinesAtomic(target, body.lines, options)
				: this.#storage.writeTextAtomic(target, body.lines.join(""), options));
		} catch (error) {
			const retryPath = await this.#recoverFromWriteConflict(error, recoveries);
			if (retryPath) return this.#publishAuthoritativeBody(retryPath, operationError, commitGuard, recoveries + 1);
			const recoveryErrors = [toError(error)];
			try {
				await this.#storage.drain();
			} catch (drainErr) {
				recoveryErrors.push(toError(drainErr));
			}
			let actual: string;
			try {
				actual = await this.#storage.readText(target);
			} catch (readErr) {
				recoveryErrors.push(toError(readErr));
				throw this.#latchIndeterminate(operationError, recoveryErrors);
			}
			if (!textMatchesLines(actual, body.lines)) {
				recoveryErrors.push(new Error("Authoritative session repair did not match durable storage."));
				throw this.#latchIndeterminate(operationError, recoveryErrors);
			}
		}
		this.#expectedDiskSize = body.bytes;
	}

	#appendWriter(): SessionStorageWriter {
		if (!this.#sessionFile) throw new Error("Cannot open a session writer before a session file exists");
		if (this.#writer?.isOpen()) return this.#writer;
		this.#writer = this.#storage.openWriter(this.#sessionFile, {
			flags: "a",
			onError: err => this.#noteDiskFailure(err),
		});
		return this.#writer;
	}

	#lineFor(entry: FileEntry): string {
		const inline = this.#keepText || this.#adoptedArtifactManager?.streams === false;
		return `${stringifyJson(prepareEntryForPersistence(entry, inline ? undefined : this.#blobs)) ?? "null"}\n`;
	}

	#titleSlotLine(): string {
		return serializeTitleSlot({
			title: this.#sessionName,
			source: this.#titleSource,
			updatedAt: this.#titleUpdatedAt || this.#header.timestamp,
		});
	}

	#serializeBody(): SessionFileBody {
		const titleLine = this.#titleSlotLine();
		const headerLine = this.#lineFor(this.#header);
		const entries = this.#entries;
		const lines = [titleLine, headerLine];
		let bytes = Buffer.byteLength(titleLine, "utf8") + Buffer.byteLength(headerLine, "utf8");
		withLoopPhase("session.rewrite", () => {
			for (const entry of entries) {
				const line = this.#lineFor(entry);
				bytes += Buffer.byteLength(line, "utf8");
				lines.push(line);
			}
		});
		return {
			lines,
			bytes,
			stamp: {
				entries,
				entryCount: entries.length,
				lastEntry: entries.at(-1),
				revision: this.#bodyRevision,
				prefix: titleLine + headerLine,
			},
		};
	}

	#confirmDeferredPublish(sessionFile: string, onConfirm?: () => void): void {
		const confirmed = this.#storage.confirmWrites?.(sessionFile);
		if (!confirmed) return;
		void confirmed
			.then(() => onConfirm?.())
			.catch(err => {
				this.#fileIsCurrent = false;
				this.#rewriteRequired = true;
				try {
					this.#expectedDiskSize = this.#storage.existsSync(sessionFile)
						? this.#storage.statSync(sessionFile).size
						: null;
				} catch {
					// Stat failure keeps the previous size hint; #rewriteRequired already forces a fresh rewrite.
				}
				this.#noteDiskFailure(err);
			});
	}

	#shouldHaveSessionFile(): boolean {
		return (
			this.#forceFileCreation ||
			this.#fileIsCurrent ||
			this.#entries.some(e => e.type === "message" && e.message.role === "assistant")
		);
	}

	// Never recreate a vacated relocation source; fall through to destination once it exists or source is gone.
	#liveRelocationWritePath(): string | null {
		const rel = this.#sessionFileRelocating;
		if (!rel) return null;
		if (rel.copying && this.#storage.existsSync(rel.source)) return rel.source;
		if (this.#storage.existsSync(rel.dest)) return rel.dest;
		if (this.#storage.existsSync(rel.source)) return rel.source;
		return rel.dest;
	}

	#rewriteSynchronously(): void {
		if (this.#released || !this.#persist || !this.#shouldHaveSessionFile()) return;
		let targetPath = this.#liveRelocationWritePath() ?? this.#sessionFile;
		if (!targetPath) return;
		try {
			if (this.#sessionOwnedElsewhere()) targetPath = this.#moveOffSessionFile("open-elsewhere");
			let body = this.#serializeBody();
			this.#diskEpoch++;
			this.#diskTail = Promise.resolve();
			this.#closeWriterEventually();
			for (let recoveries = 0; ; recoveries++) {
				try {
					const opts = { expectedSize: this.#expectedDiskSize };
					if (this.#storage.writeLinesSync) this.#storage.writeLinesSync(targetPath, body.lines, opts);
					else this.#storage.writeTextSync(targetPath, body.lines.join(""), opts);
					break;
				} catch (err) {
					const retryPath = this.#recoverFromWriteConflictSync(err, recoveries);
					if (!retryPath) throw err;
					targetPath = retryPath;
					body = this.#serializeBody();
				}
			}
			this.#clearDiskError();
			if (this.#storage.defersSyncPublish) {
				// Deferred stores have not persisted the rewrite yet; leave durability flags unset until confirm fires.
				this.#fileIsCurrent = false;
				this.#rewriteRequired = true;
				const generation = ++this.#deferredPublishGen;
				const { bytes, stamp } = body;
				this.#confirmDeferredPublish(targetPath, () => {
					// Ignore stale confirmations superseded by a newer synchronous rewrite.
					if (generation !== this.#deferredPublishGen) return;
					this.#expectedDiskSize = bytes;
					if (this.#entriesRecordedSince(stamp)?.length !== 0) {
						this.#fileIsCurrent = false;
						this.#rewriteRequired = true;
						this.#rewriteSynchronously();
						return;
					}
					if (!this.#sessionFileRelocating || targetPath === this.#sessionFile) {
						this.#fileIsCurrent = true;
						this.#materializeBreadcrumb();
						this.#rewriteRequired = false;
						this.#hasTitleSlot = true;
					}
				});
				return;
			}
			this.#expectedDiskSize = body.bytes;
			this.#hasTitleSlot = true;
			if (!this.#sessionFileRelocating || targetPath === this.#sessionFile) {
				this.#fileIsCurrent = true;
				this.#materializeBreadcrumb();
				this.#rewriteRequired = false;
			} else {
				this.#fileIsCurrent = false;
				this.#rewriteRequired = true;
			}
		} catch (err) {
			this.#noteDiskFailure(err);
		}
	}

	async #rewriteAtomically(): Promise<void> {
		if (!this.#persist || !this.#sessionFile || this.#released) return;
		const startEpoch = this.#diskEpoch;
		await this.#scheduleDiskWork(
			async () => {
				if (await this.#runFencedAtomicRewrite(startEpoch)) {
					this.#fileIsCurrent = true;
					this.#materializeBreadcrumb();
					this.#rewriteRequired = false;
					this.#hasTitleSlot = true;
				}
			},
			{ epoch: startEpoch },
		);
	}

	// Fenced atomic rewrite: closes the append descriptor, checks foreign lease ownership,
	// compares `expectedSize` + `commitGuard`, and retries/appends any entries recorded while
	// the rewrite was in flight so concurrent appends during rewrite are never dropped.
	async #runFencedAtomicRewrite(epoch: number): Promise<boolean> {
		if (this.#released) return false;
		this.#atomicRewriteFenceEpoch = epoch;
		this.#unsavedWaitingEntry = undefined;
		let recoveries = 0;
		try {
			do {
				this.#atomicRewriteDirty = false;
				await this.#closeWriterHandle();
				if (this.#sessionOwnedElsewhere()) this.#moveOffSessionFile("open-elsewhere");
				const sessionFile = this.#sessionFile;
				if (!sessionFile || this.#diskEpoch !== epoch) return false;
				const waitingInBody: SessionEntry | undefined = this.#unsavedWaitingEntry;
				const body = this.#serializeBody();
				const options = {
					expectedSize: this.#expectedDiskSize,
					commitGuard: () => !this.#released && this.#diskEpoch === epoch,
				};
				try {
					await (this.#storage.writeLinesAtomic
						? this.#storage.writeLinesAtomic(sessionFile, body.lines, options)
						: this.#storage.writeTextAtomic(sessionFile, body.lines.join(""), options));
				} catch (error) {
					if (await this.#recoverFromWriteConflict(error, recoveries)) {
						recoveries++;
						this.#atomicRewriteDirty = true;
						continue;
					}
					// Verify actual disk contents before throwing so a publish that landed right
					// before a late error still advances `#expectedDiskSize`.
					try {
						if (textMatchesLines(await this.#storage.readText(sessionFile), body.lines))
							this.#expectedDiskSize = body.bytes;
					} catch {
						// Readback failure preserves the original write error; size stays conservative.
					}
					throw error;
				}
				if (this.#diskEpoch !== epoch) {
					try {
						if (textMatchesLines(await this.#storage.readText(sessionFile), body.lines))
							this.#expectedDiskSize = body.bytes;
					} catch {
						// Superseded epoch ignores readback errors because the newer writer owns disk state.
					}
					return false;
				}
				this.#expectedDiskSize = body.bytes;
				this.#landedRewrite = { sessionFile, entryCount: body.stamp.entryCount, lastEntry: body.stamp.lastEntry };
				if (this.#unsavedWaitingEntry === waitingInBody) this.#unsavedWaitingEntry = undefined;
				if (this.#atomicRewriteDirty && this.#appendEntriesRecordedSince(sessionFile, body.stamp)) {
					this.#atomicRewriteDirty = false;
					this.#unsavedWaitingEntry = undefined;
				}
			} while (this.#atomicRewriteDirty);
			return true;
		} finally {
			// Clear the fence only when this rewrite still owns it so a newer fence is not dropped.
			if (this.#atomicRewriteFenceEpoch === epoch) this.#atomicRewriteFenceEpoch = null;
			if (this.#released && this.#unsavedWaitingEntry && this.#storage.defersSyncPublish) {
				this.#sealSupersededWaitingEntries = true;
			}
		}
	}

	#entriesRecordedSince(stamp: SessionBodyStamp): readonly SessionEntry[] | undefined {
		const entries = this.#entries;
		if (
			stamp.entries !== entries ||
			entries.length < stamp.entryCount ||
			entries[stamp.entryCount - 1] !== stamp.lastEntry ||
			stamp.revision !== this.#bodyRevision ||
			stamp.prefix !== this.#titleSlotLine() + this.#lineFor(this.#header)
		) {
			return undefined;
		}
		return entries.slice(stamp.entryCount);
	}

	#appendEntriesRecordedSince(sessionFile: string, stamp: SessionBodyStamp): boolean {
		if (
			!this.#storage.defersSyncPublish ||
			this.#atomicEntryBatch ||
			this.#sessionFileRelocating ||
			sessionFile !== this.#sessionFile
		) {
			return false;
		}
		const recorded = this.#entriesRecordedSince(stamp);
		if (!recorded) return false;
		this.#fileIsCurrent = true;
		this.#rewriteRequired = false;
		if (recorded.length > 0) this.#appendEntriesToWriter(recorded);
		return this.#fileIsCurrent;
	}

	#appendToSessionFile(entry: SessionEntry): void {
		if (this.#released || !this.#persist || !this.#sessionFile) return;
		if (this.#atomicEntryBatch) {
			this.#fileIsCurrent = false;
			this.#rewriteRequired = true;
			this.#atomicRewriteDirty = true;
			return;
		}
		if (this.#diskFailure) {
			this.#fileIsCurrent = false;
			this.#rewriteRequired = true;
		}
		if (!this.#shouldHaveSessionFile()) {
			this.#fileIsCurrent = false;
			return;
		}
		if (
			this.#storage.withSessionFileLockSync &&
			this.#draftOnlySessionCleanupArmed &&
			!isDraftOnlyMetadataEntry(entry) &&
			this.#entries.every(c => c === entry || isDraftOnlyMetadataEntry(c))
		) {
			try {
				this.#storage.withSessionFileLockSync(this.#sessionFile, () => this.#appendToCurrentSessionFile(entry));
			} catch (err) {
				this.#fileIsCurrent = false;
				this.#rewriteRequired = true;
				this.#noteDiskFailure(err);
			}
			return;
		}
		this.#appendToCurrentSessionFile(entry);
	}

	#appendToCurrentSessionFile(entry: SessionEntry): void {
		if (this.#sessionFileRelocating) {
			this.#rewriteSynchronously();
			return;
		}
		if (this.#atomicRewriteFenceEpoch !== null && this.#atomicRewriteFenceEpoch === this.#diskEpoch) {
			this.#atomicRewriteDirty = true;
			if (this.#storage.defersSyncPublish) {
				this.#unsavedWaitingEntry = entry;
				return;
			}
			this.#rewriteSynchronously();
			return;
		}
		if (!this.#fileIsCurrent || this.#rewriteRequired || this.#sessionOwnedElsewhere()) {
			this.#rewriteSynchronously();
			return;
		}
		this.#appendEntriesToWriter([entry]);
	}

	#appendEntriesToWriter(entries: readonly SessionEntry[]): void {
		try {
			const writer = this.#appendWriter();
			let text = "";
			for (const entry of entries) text += this.#lineFor(entry);
			if (writer.appendSync && !this.#storage.defersSyncPublish) {
				writer.appendSync(text);
				this.#expectedDiskSize = (this.#expectedDiskSize ?? 0) + Buffer.byteLength(text, "utf8");
			} else {
				if (writer.appendSync) writer.appendSync(text);
				void (writer.appendSync ? writer.flush() : writer.append(text))
					.then(() => {
						this.#expectedDiskSize = (this.#expectedDiskSize ?? 0) + Buffer.byteLength(text, "utf8");
					})
					.catch(err => {
						this.#fileIsCurrent = false;
						this.#rewriteRequired = true;
						this.#noteDiskFailure(err);
					});
			}
		} catch (err) {
			this.#fileIsCurrent = false;
			this.#rewriteRequired = true;
			this.#noteDiskFailure(err);
		}
	}

	#landedRewriteHolds(sessionFile: string, entry: SessionEntry): boolean {
		const landed = this.#landedRewrite;
		if (!landed || landed.sessionFile !== sessionFile || landed.entryCount === 0) return false;
		if (this.#entries[landed.entryCount - 1] !== landed.lastEntry) return false;
		const at = this.#entries.lastIndexOf(entry);
		return at !== -1 && at < landed.entryCount;
	}

	async #persistTitleChangeEntry(entry: TitleChangeEntry, update: SessionTitleUpdate): Promise<void> {
		if (!this.#persist || !this.#sessionFile) return;
		if (this.#diskFailure) {
			this.#fileIsCurrent = false;
			this.#rewriteRequired = true;
			this.#rewriteSynchronously();
			if (this.#diskFailure) throw this.#diskFailure;
			return;
		}
		if (!this.#shouldHaveSessionFile()) {
			this.#fileIsCurrent = false;
			return;
		}
		if (this.#sessionFileRelocating) {
			this.#rewriteSynchronously();
			return;
		}
		if (
			!this.#fileIsCurrent ||
			this.#rewriteRequired ||
			!this.#hasTitleSlot ||
			!this.#storage.existsSync(this.#sessionFile) ||
			this.#sessionOwnedElsewhere()
		) {
			await this.#rewriteAtomically();
			return;
		}
		const epoch = this.#diskEpoch;
		const line = this.#lineFor(entry);
		await this.#scheduleDiskWork(
			async () => {
				if (this.#released || !this.#sessionFile) return;
				const sessionFile = this.#sessionFile;
				try {
					if (!this.#landedRewriteHolds(sessionFile, entry)) {
						await this.#appendWriter().append(line);
						this.#expectedDiskSize = (this.#expectedDiskSize ?? 0) + Buffer.byteLength(line, "utf8");
					}
					await this.#storage.updateSessionTitle(sessionFile, update);
					if (this.#diskEpoch === epoch) this.#fileIsCurrent = true;
				} catch {
					if (!(await this.#runFencedAtomicRewrite(epoch))) return;
					this.#clearDiskError();
					this.#fileIsCurrent = true;
					this.#rewriteRequired = false;
					this.#hasTitleSlot = true;
				}
			},
			{ epoch },
		);
	}

	#notifyEntryAppended(entry: SessionEntry): void {
		try {
			this.onEntryAppended?.(entry);
		} catch (err) {
			logger.warn("collab entry hook failed", { error: String(err) });
		}
	}

	#resetToNewSession(
		options?: NewSessionOptions,
		forcedSessionFile?: string,
		origin?: SessionBranchOrigin,
	): string | undefined {
		this.#diskTail = Promise.resolve();
		this.#clearDiskError();
		this.#expectedDiskSize = null;
		this.#reconcileSessionDirForFallback();
		if (options?.sessionDir && this.#persist) {
			this.#sessionDir = path.resolve(options.sessionDir);
			this.#storage.ensureDirSync(this.#sessionDir);
			this.#rememberSessionStorageDir(this.#sessionDir);
		}
		this.#sessionId = options?.sessionId ?? mintSessionId();
		this.#taskSiblingCandidate = undefined;
		this.#sessionName = undefined;
		this.#titleSource = undefined;
		this.#hasTitleSlot = true;
		const timestamp = nowIso();
		this.#titleUpdatedAt = timestamp;
		this.#header = {
			type: "session",
			version: CURRENT_SESSION_VERSION,
			id: this.#sessionId,
			timestamp,
			cwd: this.#cwd,
			origin: this.#origin,
			parentSession: options?.parentSession,
			forkTrigger: options?.parentSession === undefined ? undefined : (options.forkTrigger ?? "linked"),
			...origin,
			providerPromptCacheKey: options?.providerPromptCacheKey,
			taskPromptCacheKey: options?.taskPromptCacheKey,
		};
		this.#additionalDirectories = additionalWorkspaceDirectories(
			normalizeSessionWorkspace({ cwd: this.#cwd, directories: options?.additionalDirectories ?? [] }),
		);
		if (this.#additionalDirectories.length > 0) this.#header.additionalDirectories = [...this.#additionalDirectories];
		this.#entries = [];
		this.#index.clear();
		this.#fileIsCurrent = false;
		this.#rewriteRequired = false;
		this.#forceFileCreation = false;
		this.#draftOnlySessionCleanupArmed = false;
		this.#turnBudgetTotal = null;
		this.#turnBudgetHard = false;
		this.#turnOutputBaseline = 0;
		this.#turnEvalOutput = 0;
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		this.#adoptedArtifactManager = null;
		if (this.#persist) {
			this.#sessionFile =
				forcedSessionFile ??
				path.join(this.#sessionDir, `${fileSafeTimestamp(timestamp)}_${this.#sessionId}.jsonl`);
			this.#claimSession({ draftCwd: this.#cwd, draftDirectories: this.#additionalDirectories });
			this.#rememberBreadcrumb(this.#cwd, this.#sessionFile, true);
		} else {
			this.#sessionFile = undefined;
		}
		return this.#sessionFile;
	}

	#applyEntries(header: SessionHeader, entries: SessionEntry[], normalizeUsage = true): void {
		this.#header = header;
		this.#entries = entries;
		this.#sessionId = header.id;
		this.#sessionName = header.title;
		this.#titleSource = header.titleSource;
		this.#titleUpdatedAt = header.timestamp;
		const repaired = this.#index.rebuild(entries, normalizeUsage);
		if (repaired > 0) logger.warn("Loaded assistant messages with incomplete usage", { count: repaired });
	}

	#freshEntryFields(): { id: string; parentId: string | null; timestamp: string; runtime: RuntimeIdentity } {
		return {
			id: generateId(this.#index),
			parentId: this.#index.leafId(),
			timestamp: nowIso(),
			runtime: currentRuntimeIdentity(),
		};
	}

	#setLeaf(id: string | null): void {
		this.#index.setLeaf(id);
		const batch = this.#atomicEntryBatch;
		if (batch && !batch.collecting) {
			batch.externalLeafChanged = true;
			batch.externalLeafId = id;
		}
	}

	// Record synchronously in memory and append one JSONL line via the held writer so a
	// crash after return never drops earlier committed lines; atomic batches defer callbacks
	// until commit so rolled-back entries never leak to listeners.
	#recordEntry(entry: SessionEntry): void {
		if (this.#released) {
			logger.warn("Dropped session entry appended after terminal release", { type: entry.type });
			return;
		}
		if (entry.type === "message" && entry.message.role === "assistant" && normalizeAssistantUsage(entry.message)) {
			logger.warn("Assistant message recorded with incomplete usage", { id: entry.id });
		}
		this.#entries.push(entry);
		this.#index.insert(entry);
		const batch = this.#atomicEntryBatch;
		if (batch?.collecting) batch.entryIds.add(entry.id);
		if (batch && !batch.collecting) {
			batch.externalLeafChanged = true;
			batch.externalLeafId = sessionEntryLeafId(entry);
		}
		this.#appendToSessionFile(entry);
		if (batch) batch.deferredNotifications.push(entry);
		else this.#notifyEntryAppended(entry);
	}

	#rollbackAtomicEntryBatch(batch: AtomicEntryBatch): void {
		const retainedAncestor = (id: string | null): string | null => {
			const seen = new Set<string>();
			while (id && batch.entryIds.has(id) && !seen.has(id)) {
				seen.add(id);
				id = this.#index.get(id)?.parentId ?? null;
			}
			return id;
		};
		const retained = this.#entries.filter(e => !batch.entryIds.has(e.id));
		for (const entry of retained) {
			entry.parentId = retainedAncestor(entry.parentId);
			if (typeof entry.activeLeafId === "string") entry.activeLeafId = retainedAncestor(entry.activeLeafId);
		}
		const restoredLeaf = retainedAncestor(batch.externalLeafChanged ? batch.externalLeafId : batch.preBatchLeafId);
		this.#entries = retained;
		this.#index.rebuild(retained);
		this.#index.setLeaf(restoredLeaf && this.#index.has(restoredLeaf) ? restoredLeaf : null);
	}

	#draftPath(): string | null {
		const dir = this.getArtifactsDir();
		return dir ? path.join(dir, "draft.txt") : null;
	}

	#draftOnlySessionMarkerPath(): string | null {
		const dir = this.getArtifactsDir();
		return dir ? path.join(dir, DRAFT_ONLY_SESSION_MARKER) : null;
	}

	async #clearDraftOnlySessionMarker(): Promise<void> {
		const marker = this.#draftOnlySessionMarkerPath();
		if (!marker) return;
		try {
			await this.#storage.unlink(marker);
		} catch (err) {
			if (!isEnoent(err)) throw err;
		}
	}

	#artifactManagerForSession(): ArtifactManagerApi {
		if (this.#adoptedArtifactManager) return this.#adoptedArtifactManager;
		const sessionFile = this.#sessionFile;
		const sessionDir = artifactsDirectoryFor(sessionFile);
		const localRoot = resolveLocalRoot({ getArtifactsDir: () => sessionDir, getSessionId: () => this.#sessionId });
		if (this.#artifactManager && this.#artifactManagerLocalRoot === localRoot) return this.#artifactManager;
		const pendingCopy = this.#pendingArtifactCopy;
		this.#artifactManager = new ArtifactManager(
			localRoot,
			sessionDir,
			sessionFile && pendingCopy?.sessionFile === sessionFile ? pendingCopy.done : undefined,
			this.#keepText,
			this.#writeLock,
		);
		this.#artifactManagerLocalRoot = localRoot;
		return this.#artifactManager;
	}

	#notifyListeners(callbacks: Set<() => void>, label: string): void {
		for (const cb of Array.from(callbacks)) {
			try {
				cb();
			} catch (err) {
				logger.warn(label, { error: String(err) });
			}
		}
	}

	async putBlob(data: Buffer, options?: BlobPutOptions): Promise<BlobPutResult> {
		return this.#blobs.put(data, options);
	}

	putBlobSync(data: Buffer, options?: BlobPutOptions): BlobPutResult {
		return this.#blobs.putSync(data, options);
	}

	captureState(): SessionManagerStateSnapshot {
		return {
			cwd: this.#cwd,
			sessionDir: this.#sessionDir,
			sessionStorageDirs: this.#sessionStorageDirs,
			sessionId: this.#sessionId,
			sessionName: this.#sessionName,
			titleSource: this.#titleSource,
			titleUpdatedAt: this.#titleUpdatedAt,
			hasTitleSlot: this.#hasTitleSlot,
			sessionFile: this.#sessionFile,
			expectedDiskSize: this.#expectedDiskSize,
			onDisk: this.#fileIsCurrent,
			needsRewrite: this.#rewriteRequired,
			draftOnlySessionCleanupArmed: this.#draftOnlySessionCleanupArmed,
			fallbackRuntimeOnly: this.#fallbackRuntimeOnly,
			taskSiblingCandidate: this.#taskSiblingCandidate,
			header: structuredClone(this.#header),
			entries: [...this.#entries],
		};
	}

	cloneCurrentSession(options?: { persist?: boolean }): SessionManager {
		const persist = options?.persist ?? this.#persist;
		const clone = new SessionManager(this.#cwd, this.#sessionDir, persist, this.#storage, this.#sessionStorageDirs);
		clone.#suppressBreadcrumb = true;
		clone.#keepText = this.#keepText;
		clone.#writeLock = this.#writeLock;
		clone.restoreState(this.captureState());
		if (!persist) {
			clone.#sessionFile = undefined;
			clone.#expectedDiskSize = null;
			clone.#fileIsCurrent = false;
			clone.#rewriteRequired = false;
			clone.#forceFileCreation = false;
		}
		return clone;
	}

	restoreState(snapshot: SessionManagerStateSnapshot): void {
		this.#closeWriterEventually();
		this.#diskTail = Promise.resolve();
		this.#clearDiskError();
		this.#cwd = snapshot.cwd;
		this.#sessionDir = snapshot.sessionDir;
		this.#sessionStorageDirs = snapshot.sessionStorageDirs;
		this.#sessionFile = snapshot.sessionFile;
		this.#expectedDiskSize = snapshot.expectedDiskSize;
		this.#fileIsCurrent = snapshot.onDisk;
		this.#rewriteRequired = snapshot.needsRewrite;
		this.#forceFileCreation = snapshot.onDisk;
		this.#draftOnlySessionCleanupArmed = snapshot.draftOnlySessionCleanupArmed;
		this.#fallbackRuntimeOnly = snapshot.fallbackRuntimeOnly;
		this.#taskSiblingCandidate = snapshot.taskSiblingCandidate;
		this.#applyEntries(snapshot.header, [...snapshot.entries]);
		this.#additionalDirectories = snapshot.header.additionalDirectories ?? [];
		this.#sessionName = snapshot.sessionName;
		this.#titleSource = snapshot.titleSource;
		this.#titleUpdatedAt = snapshot.titleUpdatedAt;
		this.#hasTitleSlot = snapshot.hasTitleSlot;
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		this.#adoptedArtifactManager = null;
		if (this.#sessionFile) this.#rememberBreadcrumb(this.#cwd, this.#sessionFile);
	}

	async rollbackMove(snapshot: SessionManagerStateSnapshot): Promise<void> {
		try {
			await this.moveTo(
				snapshot.cwd,
				snapshot.sessionFile ? path.dirname(snapshot.sessionFile) : snapshot.sessionDir,
			);
		} catch (error) {
			throw new Error(
				`could not relocate the session back to ${snapshot.sessionDir} (${error instanceof Error ? error.message : String(error)}); the session file remains at ${this.getSessionFile()}`,
			);
		}
		const relocatedDiskSize = this.#expectedDiskSize;
		this.restoreState(snapshot);
		if (this.#persist && this.#sessionFile) {
			// Keep the size from the post-move file so the rollback rewrite passes expectedSize CAS.
			this.#expectedDiskSize = relocatedDiskSize;
			this.#forceFileCreation = true;
			this.#rewriteRequired = true;
			await this.#rewriteAtomically();
		}
	}

	async setSessionFile(sessionFile: string): Promise<void> {
		await this.#setSessionFile(sessionFile);
	}

	async #setSessionFile(
		sessionFile: string,
		loadedSession?: SessionLoadResult,
		options?: { throwIfMissing?: boolean; newSession?: NewSessionOptions; checkedHeaderCwdUsable?: boolean },
	): Promise<void> {
		await this.#drainAndCloseWriter();
		this.#clearDiskError();
		this.#draftOnlySessionCleanupArmed = false;
		this.#sessionClaim?.release?.();
		this.#sessionClaim = undefined;

		const resolved = path.resolve(sessionFile);
		const loaded = loadedSession ?? (await loadSessionFile(resolved, this.#storage));
		const sourceSize =
			loaded.sourceSize !== undefined
				? loaded.sourceSize
				: this.#storage.existsSync(resolved)
					? this.#storage.statSync(resolved).size
					: null;
		if (loaded.invalidHeader) {
			throw new Error(
				`Cannot resume session "${resolved}": the session header is missing or malformed. The file was not modified.`,
			);
		}
		this.#sessionFile = resolved;
		this.#rememberBreadcrumb(this.#cwd, resolved);

		const { entries: fileEntries, titleSlot } = loaded;
		if (fileEntries.length === 0) {
			if (options?.throwIfMissing) {
				throw new Error(
					`Cannot resume session "${resolved}": the session file holds no entries. The file was not modified.`,
				);
			}
			this.#resetToNewSession(options?.newSession, resolved);
			this.#expectedDiskSize = sourceSize;
			this.#forceFileCreation = true;
			await this.#rewriteAtomically();
			this.#fileIsCurrent = true;
			return;
		}

		const migrated = needsVersionMigration(fileEntries) ? migrateToCurrentVersion(fileEntries) : false;
		await resolveBlobRefsInEntries(fileEntries, this.#blobs);
		const header = fileEntries[0] as SessionHeader;

		const headerCwd = header.cwd ? path.resolve(header.cwd) : undefined;
		if (headerCwd && headerCwd !== path.resolve(this.#cwd)) {
			const usable = options?.checkedHeaderCwdUsable ?? (await directoryIsEnterable(headerCwd));
			if (usable) {
				this.#cwd = headerCwd;
				this.#sessionDir = path.dirname(resolved);
				this.#fallbackRuntimeOnly = false;
				this.#rememberBreadcrumb(this.#cwd, resolved);
			} else {
				this.#fallbackRuntimeOnly = true;
			}
		} else {
			this.#fallbackRuntimeOnly = false;
		}

		this.#applyEntries(header, fileEntries.slice(1) as SessionEntry[], true);
		this.#expectedDiskSize = sourceSize;
		this.#additionalDirectories = header.additionalDirectories ?? [];
		this.#titleUpdatedAt = titleSlot?.updatedAt ?? header.timestamp;
		this.#hasTitleSlot = titleSlot !== undefined;
		this.#fileIsCurrent = true;
		this.#rewriteRequired = migrated || loaded.malformedRecords > 0;
		this.#forceFileCreation = true;
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		if (this.#sanitizeLoadedOpenAIResponsesReplayMetadata()) this.#rewriteRequired = true;
	}

	async newSession(options?: NewSessionOptions): Promise<string | undefined> {
		const origin =
			options?.parentSession !== undefined && isAutomaticForkTrigger(options.forkTrigger)
				? await this.resolveBranchOrigin(null)
				: undefined;
		await this.#drainAndCloseWriter();
		const sessionFile = this.#resetToNewSession(options, undefined, origin);
		if (options?.drop !== true) await this.ensureOnDisk();
		return sessionFile;
	}

	async dropSession(sessionPath: string): Promise<void> {
		await this.#drainAndCloseWriter();
		try {
			await this.#storage.deleteSessionWithArtifacts(sessionPath);
		} catch (err) {
			if (!isEnoent(err)) throw err;
		}
	}

	async resolveBranchOrigin(leafId: string | null): Promise<SessionBranchOrigin> {
		const target = leafId === null ? -1 : this.#entries.findIndex(e => e.id === leafId);
		let id = this.#sessionId;
		let header: SessionHeader | undefined = this.#header;
		const seen = new Set<string>([id]);
		for (;;) {
			const up = header && this.#branchesPast(header, leafId, target);
			if (!up || seen.has(up)) break;
			id = up;
			seen.add(id);
			header = await this.#readSessionHeader(id);
		}
		return { forkedAt: leafId, branchOf: id };
	}

	#branchesPast(header: SessionHeader, leafId: string | null, target: number): string | undefined {
		const { forkedAt, branchOf } = header;
		if (!isAutomaticForkTrigger(header.forkTrigger) || !branchOf || forkedAt === undefined) return undefined;
		const end = forkedAt === null ? -1 : this.#entries.findIndex(e => e.id === forkedAt);
		return leafId === null || (forkedAt !== null && (end < 0 || target <= end)) ? branchOf : undefined;
	}

	async #readSessionHeader(id: string): Promise<SessionHeader | undefined> {
		if (!this.#persist) return undefined;
		const files = this.#storage.listFilesSync(this.#sessionDir, "*.jsonl");
		const ordered = [
			...files.filter(f => parseSessionFileName(f)?.id === id),
			...files.filter(f => !parseSessionFileName(f)),
		];
		for (const file of ordered) {
			try {
				const [prefix] = await this.#storage.readTextSlices(file, SESSION_HEADER_PEEK_BYTES, 0);
				const header = sessionHeaderFromPrefix(Buffer.from(prefix))?.header;
				if (header?.id === id) return header;
			} catch {
				// Skip unreadable or malformed candidates while scanning for a matching session header.
			}
		}
		return undefined;
	}

	async fork(
		subagentTree?: SubagentTreeSpend,
	): Promise<{ oldSessionFile: string; newSessionFile: string } | undefined> {
		if (!this.#persist || !this.#sessionFile) return undefined;
		const oldSessionFile = this.#sessionFile;
		const parentSessionId = this.#sessionId;
		await this.#drainAndCloseWriter();
		this.#clearDiskError();
		this.#reconcileSessionDirForFallback();
		const timestamp = nowIso();
		this.#sessionId = mintSessionId();
		this.#taskSiblingCandidate = undefined;
		this.#sessionFile = path.join(this.#sessionDir, `${fileSafeTimestamp(timestamp)}_${this.#sessionId}.jsonl`);
		this.#expectedDiskSize = null;
		this.#header = {
			type: "session",
			version: CURRENT_SESSION_VERSION,
			id: this.#sessionId,
			title: this.#header.title ?? this.#sessionName,
			titleSource: this.#header.titleSource ?? this.#titleSource,
			timestamp,
			cwd: this.#cwd,
			origin: this.#origin,
			additionalDirectories: this.#additionalDirectories.length > 0 ? [...this.#additionalDirectories] : undefined,
			parentSession: parentSessionId,
			forkTrigger: "fork",
			providerPromptCacheKey: SessionManager.getInheritedProviderPromptCacheKey(this.#header),
			taskPromptCacheKey: this.#header.taskPromptCacheKey,
			inheritedThroughEntryId: inheritedPrefixEnd(this.#header.inheritedThroughEntryId, this.#entries),
			forkBaseline: subagentTree && this.#forkBaseline(subagentTree),
		};
		this.#sessionName = this.#header.title;
		this.#titleSource = this.#header.titleSource;
		this.#titleUpdatedAt = timestamp;
		this.#hasTitleSlot = true;
		this.#fileIsCurrent = false;
		this.#rewriteRequired = false;
		this.#forceFileCreation = true;
		this.#draftOnlySessionCleanupArmed = false;
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		this.#rememberBreadcrumb(this.#cwd, this.#sessionFile);
		await this.#rewriteAtomically();
		return { oldSessionFile, newSessionFile: this.#sessionFile };
	}

	async moveTo(newCwd: string, targetSessionDir?: string): Promise<void> {
		const resolvedCwd = path.resolve(newCwd);
		const resolvedTargetDir = targetSessionDir ? path.resolve(targetSessionDir) : undefined;
		const managedRoot = resolveManagedSessionRoot(this.#sessionDir, this.#cwd);
		const nextSessionDir =
			resolvedTargetDir ??
			(managedRoot
				? computeDefaultSessionDir(resolvedCwd, this.#storage, managedRoot)
				: computeDefaultSessionDir(resolvedCwd, this.#storage));
		const expectedFile = this.#sessionFile ? path.join(nextSessionDir, path.basename(this.#sessionFile)) : undefined;
		if (
			resolvedCwd === path.resolve(this.#cwd) &&
			!this.#fallbackRuntimeOnly &&
			(!resolvedTargetDir || resolvedTargetDir === path.resolve(this.#sessionDir)) &&
			(!expectedFile || path.resolve(this.#sessionFile!) === path.resolve(expectedFile))
		) {
			if (resolvedTargetDir) this.#rememberSessionStorageDir(resolvedTargetDir);
			return;
		}

		let destination: { id: string; release: () => void } | undefined;
		const claimDestination = async (file: string): Promise<void> => {
			const id = await readSessionHeaderId(file);
			if (id === undefined || id === destination?.id) return;
			const release = this.#storage.claimSession?.(id, file);
			if (release === null) {
				throw new SessionMoveRefusedError(
					`Cannot move session to "${file}": another live omp process writes the session there. Nothing was moved.`,
				);
			}
			destination?.release();
			destination = release ? { id, release } : undefined;
		};
		const assertSourceIsOurs = async (file: string): Promise<void> => {
			const id = await readSessionHeaderId(file);
			if (id !== undefined && id !== this.#sessionId) {
				throw new SessionMoveRefusedError(
					`Cannot move session "${file}": the file now holds a different session. Nothing was moved.`,
				);
			}
		};
		// Verify source and claim destination before creating directories or touching files on disk.
		if (this.#persist && this.#sessionFile && this.#storage.claimSession) {
			await assertSourceIsOurs(this.#sessionFile);
			this.#claimSession();
			if (this.#sessionClaim?.release === undefined) {
				throw new SessionMoveRefusedError(
					`Cannot move session "${this.#sessionFile}": another live omp process writes it. Nothing was moved.`,
				);
			}
			if (expectedFile && path.resolve(this.#sessionFile) !== path.resolve(expectedFile))
				await claimDestination(expectedFile);
		}

		let sessionFileExisted = false;
		if (this.#persist && this.#sessionFile) {
			this.#sessionFileRelocating = {
				source: this.#sessionFile,
				dest: path.join(nextSessionDir, path.basename(this.#sessionFile)),
			};
		}
		try {
			if (this.#persist && this.#sessionFile) {
				this.#storage.ensureDirSync(nextSessionDir);
				await this.#drainAndCloseWriter();
				this.#clearDiskError();
				const oldFile = this.#sessionFile;
				const newFile = path.join(nextSessionDir, path.basename(oldFile));
				const oldArtifacts = artifactsDirectoryFor(oldFile);
				const newArtifacts = artifactsDirectoryFor(newFile);
				const pathChanged = path.resolve(oldFile) !== path.resolve(newFile);
				sessionFileExisted = this.#storage.existsSync(oldFile);
				let sessionMoved = false;
				let artifactsRenamed = false;
				const moveFile = async (from: string, to: string, flagCopying: boolean) => {
					try {
						await fs.promises.rename(from, to);
					} catch (error) {
						if (!isFsError(error) || error.code !== "EXDEV") throw error;
						if (flagCopying && this.#sessionFileRelocating) this.#sessionFileRelocating.copying = true;
						await moveFileAcrossDevices(from, to);
					}
				};
				try {
					if (sessionFileExisted && pathChanged) {
						await assertSourceIsOurs(oldFile);
						await claimDestination(newFile);
						await moveFile(oldFile, newFile, true);
						sessionMoved = true;
					}
					if (oldArtifacts && newArtifacts && path.resolve(oldArtifacts) !== path.resolve(newArtifacts)) {
						let stat: fs.Stats | null = null;
						try {
							stat = await fs.promises.stat(oldArtifacts);
						} catch (err) {
							if (!isEnoent(err)) throw err;
						}
						if (stat?.isDirectory())
							artifactsRenamed = (await relocateArtifactsDirectory(oldArtifacts, newArtifacts)) === "renamed";
					}
				} catch (err) {
					if (artifactsRenamed && oldArtifacts && newArtifacts) {
						try {
							await fs.promises.rename(newArtifacts, oldArtifacts);
						} catch (rollbackErr) {
							throw new Error(
								`Failed to move artifacts and rollback: ${rollbackErr instanceof Error ? rollbackErr.message : String(rollbackErr)}`,
							);
						}
					}
					if (sessionMoved) {
						try {
							await moveFile(newFile, oldFile, false);
						} catch (rollbackErr) {
							throw new Error(
								`Failed to move session file and rollback: ${rollbackErr instanceof Error ? rollbackErr.message : String(rollbackErr)}`,
							);
						}
					}
					throw err;
				}
				if (sessionFileExisted && pathChanged) {
					this.#header.previousSessionFiles = [
						...new Set([...(this.#header.previousSessionFiles ?? []), path.resolve(oldFile)]),
					];
				}
				this.#sessionFile = newFile;
				if (pathChanged && !sessionMoved) this.#expectedDiskSize = null;
				this.#artifactManager = null;
				this.#artifactManagerLocalRoot = null;
				this.#sessionFileRelocating = null;
			}
			this.#cwd = resolvedCwd;
			this.#sessionDir = nextSessionDir;
			this.#rememberSessionStorageDir(nextSessionDir);
			this.#header.cwd = resolvedCwd;
			this.clearTaskSiblingCandidate();
			this.#fallbackRuntimeOnly = false;
			this.#additionalDirectories = this.#additionalDirectories.filter(d => d !== resolvedCwd);
			this.#header.additionalDirectories =
				this.#additionalDirectories.length > 0 ? this.#additionalDirectories : undefined;
			if (
				this.#persist &&
				this.#sessionFile &&
				(sessionFileExisted || this.#entries.some(e => e.type === "message" && e.message.role === "assistant"))
			) {
				this.#forceFileCreation = true;
				await this.#rewriteAtomically();
			}
			if (this.#sessionFile) this.#rememberBreadcrumb(resolvedCwd, this.#sessionFile);
		} finally {
			this.#sessionFileRelocating = null;
			destination?.release();
		}
		this.#notifyListeners(this.#locationChangedCallbacks, "SessionManager: location change hook failed");
	}

	async ensureOnDisk(): Promise<void> {
		if (!this.#persist || !this.#sessionFile) return;
		this.#forceFileCreation = true;
		if (this.#fileIsCurrent && !this.#rewriteRequired) return;
		await this.#rewriteAtomically();
	}

	appendEntriesAtomically<T>(append: () => T): Promise<T> {
		return this.#withAtomicPersistenceLock(async () => {
			if (!this.#persist || !this.#sessionFile) return append();
			if (this.#atomicEntryBatch) throw new Error("Atomic persistence lock ownership was violated.");
			try {
				await this.ensureOnDisk();
				await this.flush();
			} catch (error) {
				await this.#authoritativelyRewriteCurrentStateLocked(toError(error));
				this.#notifyDurableEntries();
				throw error;
			}
			const batch: AtomicEntryBatch = {
				collecting: true,
				entryIds: new Set(),
				deferredNotifications: [],
				preBatchLeafId: this.#index.leafId(),
				externalLeafChanged: false,
				externalLeafId: null,
			};
			this.#atomicEntryBatch = batch;
			try {
				let result!: T;
				try {
					result = append();
				} finally {
					batch.collecting = false;
				}
				await this.#rewriteAtomically();
				if (!this.#fileIsCurrent || this.#rewriteRequired)
					throw new Error("Atomic session batch was superseded before commit.");
				this.#atomicEntryBatch = undefined;
				this.#notifyDurableEntries(batch.deferredNotifications);
				return result;
			} catch (error) {
				batch.collecting = false;
				const opError = toError(error);
				this.#rollbackAtomicEntryBatch(batch);
				try {
					await this.#authoritativelyRewriteCurrentStateLocked(opError);
				} catch (repairError) {
					// Filter after the await so entries appended while repair waited are retained for recovery.
					const retained = batch.deferredNotifications.filter(e => !batch.entryIds.has(e.id));
					this.#pendingDurabilityNotifications.push(...retained);
					this.#atomicEntryBatch = undefined;
					this.#fileIsCurrent = false;
					this.#rewriteRequired = true;
					if (repairError instanceof SessionPersistenceIndeterminateError) throw repairError;
					throw this.#latchIndeterminate(opError, [toError(repairError)]);
				}
				// Filter after the await so entries appended while repair waited are notified once now.
				const retained = batch.deferredNotifications.filter(e => !batch.entryIds.has(e.id));
				this.#atomicEntryBatch = undefined;
				this.#notifyDurableEntries(retained);
				throw error;
			}
		});
	}

	recoverPersistenceFromCurrentState(): Promise<void> {
		return this.#withAtomicPersistenceLock(async () => {
			if (!this.#persist || !this.#sessionFile) return;
			if (this.#atomicEntryBatch) throw new Error("Atomic persistence lock ownership was violated.");
			await this.#authoritativelyRewriteCurrentStateLocked(
				this.#diskFailure ?? new Error("Authoritative session persistence recovery was requested."),
			);
			this.#notifyDurableEntries();
		});
	}

	async flush(): Promise<void> {
		if (!this.#persist || !this.#sessionFile) return;
		await this.#scheduleDiskWork(async () => {
			if (this.#writer?.isOpen()) await this.#writer.flush();
		});
		await this.#scheduleDiskWork(() => this.#storage.drain());
		await this.#pendingArtifactCopy?.done;
		if (this.#diskFailure) throw this.#diskFailure;
	}

	flushSync(): void {
		if (!this.#persist || !this.#sessionFile) return;
		if (this.#atomicEntryBatch) throw new Error("Cannot synchronously flush during an atomic session batch.");
		if (this.#diskFailure) throw this.#diskFailure;
		if (this.#fileIsCurrent && !this.#rewriteRequired) {
			this.#writer?.flushSync?.();
			const writerError = this.#writer?.getError();
			if (writerError) throw writerError;
			return;
		}
		this.#rewriteSynchronously();
		if (this.#diskFailure) throw this.#diskFailure;
	}

	async #dropIfEmptyAndNoDraft(): Promise<void> {
		if (!this.#draftOnlySessionCleanupArmed) return;
		const sessionFile = this.#sessionFile;
		if (!sessionFile || !this.#storage.existsSync(sessionFile)) {
			this.#draftOnlySessionCleanupArmed = false;
			return;
		}
		const draftPath = this.#draftPath();
		if (draftPath && this.#storage.existsSync(draftPath)) return;
		if (!this.#entries.every(isDraftOnlyMetadataEntry)) {
			await this.#clearDraftOnlySessionMarker();
			this.#draftOnlySessionCleanupArmed = false;
			return;
		}
		if (!this.#storage.deleteSessionWithArtifactsIf) return;
		try {
			const deleted = await this.#storage.deleteSessionWithArtifactsIf(sessionFile, content => {
				const onDisk = parseSessionContent(content);
				return (
					!onDisk.invalidHeader &&
					onDisk.malformedRecords === 0 &&
					(onDisk.entries.slice(1) as SessionEntry[]).every(isDraftOnlyMetadataEntry)
				);
			});
			if (!deleted) {
				await this.#clearDraftOnlySessionMarker();
				this.#draftOnlySessionCleanupArmed = false;
				return;
			}
			this.#fileIsCurrent = false;
			this.#forceFileCreation = false;
			this.#hasTitleSlot = false;
			this.#draftOnlySessionCleanupArmed = false;
		} catch (err) {
			if (!isEnoent(err)) logger.warn("Failed to drop empty session on close", { sessionFile, error: String(err) });
		}
	}

	async close(): Promise<void> {
		if (!this.#persist) return;
		const claim = this.#sessionClaim;
		claim?.release?.();
		if (claim) claim.release = undefined;
		await this.#scheduleDiskWork(
			async () => {
				const hadWriter = this.#writer !== undefined;
				await this.#closeWriterHandle();
				if (hadWriter || (this.#sessionFile && this.#storage.existsSync(this.#sessionFile)))
					this.#fileIsCurrent = true;
			},
			{ ignorePriorError: true },
		);
		await this.#pendingArtifactCopy?.done;
		await this.#dropIfEmptyAndNoDraft();
		// Drain even after an earlier disk error so queued backend publishes settle before close reports failure.
		await this.#scheduleDiskWork(() => this.#storage.drain(), { ignorePriorError: true });
		if (
			(this.#diskFailure || this.#sealSupersededWaitingEntries) &&
			this.#sessionFile &&
			this.#storage.defersSyncPublish &&
			!this.#entriesReleased &&
			this.#shouldHaveSessionFile()
		) {
			const opError =
				this.#diskFailure ?? new Error("Session entries recorded during a superseded rewrite were not saved.");
			this.#sealSupersededWaitingEntries = false;
			const sessionFile = this.#sessionFile;
			await this.#scheduleDiskWork(
				async () => {
					await this.#publishAuthoritativeBody(sessionFile, opError);
					this.#clearDiskError();
				},
				{ ignorePriorError: true },
			).catch(() => undefined);
		}
		if (this.#diskFailure) throw this.#diskFailure;
	}

	seal(): void {
		if (this.#released) return;
		this.#released = true;
		// Raise the epoch so any in-flight fenced rewrite sees it was superseded and aborts publish.
		this.#diskEpoch++;
	}

	releaseRetainedEntries(): void {
		this.seal();
		this.#entries = [];
		this.#index.clear();
		this.#unsavedWaitingEntry = undefined;
		this.#landedRewrite = undefined;
		this.#closeWriterEventually();
		this.#entriesReleased = true;
	}

	getCwd(): string {
		return this.#cwd;
	}

	getRecordedCwd(): string | undefined {
		return this.#header?.cwd;
	}

	setCwdWithoutRelocation(newCwd: string): void {
		const resolved = path.resolve(newCwd);
		this.#fallbackRuntimeOnly = true;
		if (resolved === path.resolve(this.#cwd)) return;
		this.#cwd = resolved;
		if (this.#sessionFile) this.#rememberBreadcrumb(resolved, this.#sessionFile);
		this.#notifyListeners(this.#locationChangedCallbacks, "SessionManager: location change hook failed");
	}

	#reconcileSessionDirForFallback(): void {
		if (!this.#fallbackRuntimeOnly) return;
		this.#sessionDir = computeDefaultSessionDir(this.#cwd, this.#storage);
		this.#fallbackRuntimeOnly = false;
	}

	getAdditionalDirectories(): string[] {
		return [...this.#additionalDirectories];
	}

	async #commitAdditionalDirectories(next: string[]): Promise<void> {
		this.#additionalDirectories = next;
		if (this.#fallbackRuntimeOnly) return;
		this.#header.additionalDirectories = next.length > 0 ? next : undefined;
		if (!this.#persist || !this.#sessionFile || !this.#shouldHaveSessionFile()) return;
		this.#rewriteRequired = true;
		await this.#rewriteAtomically();
	}

	async addWorkspaceDirectory(directory: string): Promise<string | null> {
		const resolved = normalizeWorkspaceDirectory(directory, this.#cwd);
		if (resolved === path.resolve(this.#cwd)) {
			throw new Error("The current working directory is already the primary workspace root.");
		}
		if (this.#additionalDirectories.includes(resolved)) return null;
		await this.#commitAdditionalDirectories([...this.#additionalDirectories, resolved]);
		return resolved;
	}

	async removeWorkspaceDirectory(directory: string): Promise<string | null> {
		const resolved = normalizeWorkspaceDirectory(directory, this.#cwd);
		if (!this.#additionalDirectories.some(p => path.resolve(p) === resolved)) return null;
		await this.#commitAdditionalDirectories(this.#additionalDirectories.filter(p => path.resolve(p) !== resolved));
		return resolved;
	}

	async setAdditionalDirectories(directories: string[]): Promise<void> {
		const next = additionalWorkspaceDirectories(normalizeSessionWorkspace({ cwd: this.#cwd, directories }));
		if (
			!this.#fallbackRuntimeOnly &&
			next.length === this.#additionalDirectories.length &&
			next.every((d, i) => d === this.#additionalDirectories[i])
		) {
			return;
		}
		await this.#commitAdditionalDirectories(next);
	}

	getUsageStatistics(): UsageStatistics {
		return this.#index.usageSnapshot();
	}

	getForkBaseline(): SessionSpend | undefined {
		return this.#header.forkBaseline;
	}

	#forkBaseline(subagentTree: SubagentTreeSpend): SessionSpend | undefined {
		const usage = this.#index.usageSnapshot();
		const aiu = sessionAiu({ nano: usage.aiuNano, unknownCalls: usage.aiuUnknownCalls }, subagentTree.aiu);
		const spend = sessionSpend(usage.cost, usage.subagentCost, subagentTree.cost, aiu);
		return spend.own || spend.subagents || spend.aiu?.nano || spend.aiu?.unknownCalls ? spend : undefined;
	}

	beginTurnBudget(total: number | null, hard: boolean): void {
		this.#turnBudgetTotal = total;
		this.#turnBudgetHard = hard;
		this.#turnOutputBaseline = this.#index.usageSnapshot().output;
		this.#turnEvalOutput = 0;
	}

	recordEvalSubagentOutput(output: number): void {
		if (Number.isFinite(output) && output > 0) this.#turnEvalOutput += output;
	}

	getSessionDir(): string {
		return this.#sessionDir;
	}

	getSessionStorageDirs(): readonly string[] {
		return this.#sessionStorageDirs;
	}

	#rememberSessionStorageDir(dir: string): void {
		if (this.#persist && !this.#sessionStorageDirs.includes(dir))
			this.#sessionStorageDirs = [...this.#sessionStorageDirs, dir];
	}

	getSessionId(): string {
		return this.#sessionId;
	}

	async assertSessionIdAvailable(sessionId: string, sessionDir?: string): Promise<void> {
		await resolveExplicitSessionId(
			sessionId,
			{ sessionDir: this.#persist ? (sessionDir ?? this.#sessionDir) : undefined, resume: "never" },
			this.#storage,
		);
	}

	getSessionFile(): string | undefined {
		return this.#sessionFile;
	}

	isSessionOnDisk(): boolean {
		return !!this.#sessionFile && this.#storage.existsSync(this.#sessionFile);
	}

	isSessionConfirmedOnDisk(): boolean {
		const sessionFile = this.#sessionFile;
		if (!sessionFile) return false;
		if (this.#storage.existsConfirmedSync) return this.#storage.existsConfirmedSync(sessionFile);
		return !this.#storage.defersSyncPublish && this.#storage.existsSync(sessionFile);
	}

	isOwnedElsewhere(): boolean {
		return this.#sessionOwnedElsewhere();
	}

	getArtifactsDir(): string | null {
		return this.#adoptedArtifactManager
			? this.#adoptedArtifactManager.sessionDir
			: artifactsDirectoryFor(this.#sessionFile);
	}

	adoptArtifactManager(manager: ArtifactManagerApi): void {
		this.#adoptedArtifactManager = manager;
	}

	getArtifactManager(): ArtifactManagerApi {
		return this.#artifactManagerForSession();
	}

	async allocateArtifactPath(): Promise<{ id?: string; path?: string }> {
		return this.#released ? {} : this.#artifactManagerForSession().allocatePath();
	}

	async saveArtifact(content: string): Promise<string | undefined> {
		return this.#released ? undefined : this.#artifactManagerForSession().save(content);
	}

	async getArtifactPath(id: string): Promise<string | null> {
		return this.#artifactManagerForSession().getPath(id);
	}

	async saveDraft(text: string): Promise<void> {
		const draftPath = this.#draftPath();
		if (!draftPath || !this.#persist) return;
		if (text.length === 0) {
			try {
				await this.#storage.unlink(draftPath);
			} catch (err) {
				if (!isEnoent(err)) throw err;
			}
			return;
		}
		const willMaterialize =
			this.#sessionFile !== undefined &&
			!this.#storage.existsSync(this.#sessionFile) &&
			this.#entries.every(isDraftOnlyMetadataEntry);
		await this.ensureOnDisk();
		if (willMaterialize) {
			const marker = this.#draftOnlySessionMarkerPath();
			if (marker) await this.#storage.writeText(marker, "");
			this.#draftOnlySessionCleanupArmed = true;
		}
		await this.#storage.writeText(draftPath, text);
	}

	async consumeDraft(): Promise<string | null> {
		const draftPath = this.#draftPath();
		if (!draftPath) return null;
		let draft: string;
		try {
			draft = await this.#storage.readText(draftPath);
		} catch (err) {
			if (isEnoent(err)) return null;
			throw err;
		}
		try {
			await this.#storage.unlink(draftPath);
		} catch (err) {
			if (!isEnoent(err)) throw err;
		}
		const marker = this.#draftOnlySessionMarkerPath();
		if (this.#entries.every(isDraftOnlyMetadataEntry) && marker !== null && this.#storage.existsSync(marker)) {
			this.#draftOnlySessionCleanupArmed = true;
		}
		return draft;
	}

	get titleSource(): SessionTitleSource | undefined {
		return this.#titleSource;
	}

	getSessionName(): string | undefined {
		return this.#sessionName;
	}

	onSessionNameChanged(cb: () => void): () => void {
		this.#sessionNameChangedCallbacks.add(cb);
		return () => {
			this.#sessionNameChangedCallbacks.delete(cb);
		};
	}

	onLocationChanged(cb: () => void): () => void {
		this.#locationChangedCallbacks.add(cb);
		return () => {
			this.#locationChangedCallbacks.delete(cb);
		};
	}

	onPersistenceError(cb: (error: Error) => void): () => void {
		this.#persistenceErrorCallbacks.add(cb);
		if (this.#diskFailure) this.#invokePersistenceObserver(cb, this.#diskFailure);
		return () => {
			this.#persistenceErrorCallbacks.delete(cb);
		};
	}

	onPersistenceNotice(cb: (notice: SessionPersistenceNotice) => void): () => void {
		for (const notice of this.#persistenceNotices) this.#invokePersistenceObserver(cb, notice);
		this.#persistenceNoticeCallbacks.add(cb);
		return () => {
			this.#persistenceNoticeCallbacks.delete(cb);
		};
	}

	async setSessionName(name: string, source: SessionTitleSource = "auto", trigger?: string): Promise<boolean> {
		if (this.#released || (this.#titleSource === "user" && source === "auto")) return false;
		const title = name
			.replace(/[\u0000-\u001f\u007f-\u009f]/g, " ")
			.replace(/ +/g, " ")
			.trim();
		if (!title) return false;
		const previousTitle = this.#sessionName;
		const timestamp = nowIso();
		this.#sessionName = title;
		this.#titleSource = source;
		if (source === "user") this.#titleRevision++;
		this.#titleUpdatedAt = timestamp;
		this.#header.title = title;
		this.#header.titleSource = source;
		const entry: TitleChangeEntry = {
			type: TITLE_CHANGE_ENTRY_TYPE,
			...this.#freshEntryFields(),
			timestamp,
			title,
			source,
		};
		if (previousTitle) entry.previousTitle = previousTitle;
		if (trigger) entry.trigger = trigger;
		this.#entries.push(entry);
		this.#index.insert(entry);
		this.#notifyEntryAppended(entry);
		await this.#persistTitleChangeEntry(entry, { title, source, updatedAt: timestamp });
		if (this.#persist && this.#storage instanceof FileSessionStorage && !this.#header.origin) {
			recordSessionTitle(this.#sessionId, title);
		}
		this.#notifyListeners(this.#sessionNameChangedCallbacks, "SessionManager: session name change hook failed");
		return true;
	}

	recordRecap(recap: string): void {
		if (this.#persist && !(this.#storage instanceof MemorySessionStorage)) {
			recordSessionRecap(this.#sessionId, this.#cwd, recap);
		}
	}

	recordPredictionOffers(leafId: string, choices: readonly string[]): readonly number[] | undefined {
		if (!this.#persist || !this.#sessionFile || this.#storage instanceof MemorySessionStorage) return undefined;
		const turnId = this.#index.predictionTurnId(leafId);
		return turnId === undefined
			? undefined
			: recordPredictionOffers(this.#sessionFile, this.#sessionId, turnId, choices);
	}

	recordPredictionAcceptance(offerId: number): void {
		recordPredictionAcceptance(offerId);
	}

	ingestReplicatedEntry(entry: SessionEntry): void {
		this.#recordEntry(entry);
	}

	appendMessage(
		message:
			| Message
			| CustomMessage
			| HookMessage
			| BashExecutionMessage
			| PythonExecutionMessage
			| FileMentionMessage,
	): string {
		const entry: SessionMessageEntry = { type: "message", ...this.#freshEntryFields(), message };
		this.#recordEntry(entry);
		return entry.id;
	}

	appendMessageToBranch(
		message:
			| Message
			| CustomMessage
			| HookMessage
			| BashExecutionMessage
			| PythonExecutionMessage
			| FileMentionMessage,
		parentId: string | null,
		options?: { preserveActiveLeaf?: boolean },
	): string {
		if (parentId !== null && !this.#index.has(parentId)) throw new Error(`Entry ${parentId} not found`);
		const activeLeafId = this.#index.leafId();
		const entry: SessionMessageEntry = {
			type: "message",
			id: generateId(this.#index),
			parentId,
			timestamp: nowIso(),
			runtime: currentRuntimeIdentity(),
			message,
			...(options?.preserveActiveLeaf === false ? {} : { activeLeafId }),
		};
		this.#index.detachBranchView();
		this.#recordEntry(entry);
		return entry.id;
	}

	appendModelUsage(
		usage: ModelUsageRecord,
		owner: { sessionId: string; parentId: string | null },
	): string | undefined {
		if (this.#sessionId !== owner.sessionId || (owner.parentId !== null && !this.#index.has(owner.parentId))) {
			return undefined;
		}
		const activeLeafId = this.#index.leafId();
		const entry: ModelUsageEntry = {
			type: "model_usage",
			id: generateId(this.#index),
			parentId: owner.parentId,
			timestamp: nowIso(),
			runtime: currentRuntimeIdentity(),
			...usage,
			...(activeLeafId !== owner.parentId ? { activeLeafId } : {}),
		};
		this.#recordEntry(entry);
		if (activeLeafId !== owner.parentId) this.#setLeaf(activeLeafId);
		return entry.id;
	}

	appendThinkingLevelChange(thinkingLevel?: string, configured?: string): string {
		const entry: ThinkingLevelChangeEntry = {
			type: "thinking_level_change",
			...this.#freshEntryFields(),
			thinkingLevel: thinkingLevel ?? null,
			configured: configured ?? null,
		};
		this.#recordEntry(entry);
		return entry.id;
	}

	appendServiceTierChange(serviceTier: ServiceTierByFamily | null): string {
		const entry: ServiceTierChangeEntry = { type: "service_tier_change", ...this.#freshEntryFields(), serviceTier };
		this.#recordEntry(entry);
		return entry.id;
	}

	getSamplingOverrides(): SamplingOverrides | undefined {
		return this.#entries.findLast((e): e is SamplingChangeEntry => e.type === "sampling_change")?.sampling;
	}

	appendSamplingChange(sampling: SamplingOverrides): void {
		const fields = this.#freshEntryFields();
		this.#recordEntry({ type: "sampling_change", ...fields, sampling, activeLeafId: fields.parentId });
	}

	appendModelChange(model: string, role?: string, options?: { fallback?: ModelFallbackCause }): string {
		const entry: ModelChangeEntry = {
			type: "model_change",
			...this.#freshEntryFields(),
			model,
			role,
			resolvedModelIsFallback: options?.fallback !== undefined,
			fallback: options?.fallback,
		};
		this.#recordEntry(entry);
		return entry.id;
	}

	appendSessionInit(init: PersistedSessionInit): string {
		const entry: SessionInitEntry = { type: "session_init", ...this.#freshEntryFields(), ...init };
		this.#recordEntry(entry);
		return entry.id;
	}

	appendCompaction<T = unknown>(
		summary: string,
		shortSummary: string | undefined,
		firstKeptEntryId: string,
		tokensBefore: number,
		options: {
			details?: T;
			fromExtension?: boolean;
			preserveData?: Record<string, unknown>;
			method?: CompactionMethod;
			providerReplayThroughEntryId?: string;
			tokensAfter?: number;
		} = {},
	): string {
		const entry: CompactionEntry<T> = {
			type: "compaction",
			...this.#freshEntryFields(),
			summary,
			shortSummary,
			firstKeptEntryId,
			tokensBefore,
			tokensAfter: options.tokensAfter,
			method: options.method,
			providerReplayThroughEntryId: options.providerReplayThroughEntryId,
			details: options.details,
			fromExtension: options.fromExtension,
			preserveData: options.preserveData,
		};
		this.#recordEntry(entry);
		return entry.id;
	}

	appendResetBoundary(): string {
		const entry: ResetBoundaryEntry = { type: "reset_boundary", ...this.#freshEntryFields() };
		this.#recordEntry(entry);
		return entry.id;
	}

	appendCustomEntry(customType: string, data?: unknown): string {
		const entry: CustomEntry = { type: "custom", customType, data, ...this.#freshEntryFields() };
		this.#recordEntry(entry);
		return entry.id;
	}

	async rewriteEntries(): Promise<void> {
		this.#bodyRevision++;
		if (!this.#persist || !this.#sessionFile) return;
		await this.#rewriteAtomically();
	}

	appendCustomMessageEntry<T = unknown>(
		customType: string | undefined,
		content: string | (TextContent | ImageContent)[] | undefined,
		display: boolean | undefined,
		details?: T,
		attribution: MessageAttribution | undefined = "agent",
		timestamp?: number,
		excludeFromContext?: boolean,
	): string {
		const normalized = normalizeCustomMessagePayload<T>({
			customType,
			content,
			display,
			details,
			attribution,
			excludeFromContext,
		});
		const fresh = this.#freshEntryFields();
		const entry: CustomMessageEntry<T> = {
			type: "custom_message",
			customType: normalized.customType,
			content: normalized.content,
			display: normalized.display,
			details: stripInternalDetailsFields(normalized.details),
			attribution: normalized.attribution,
			excludeFromContext: normalized.excludeFromContext,
			...fresh,
			timestamp: timestamp !== undefined ? new Date(timestamp).toISOString() : fresh.timestamp,
		};
		this.#recordEntry(entry);
		return entry.id;
	}

	appendCredentialPin(provider: string, hash: string): string {
		const entry: CredentialPinEntry = { type: "credential_pin", ...this.#freshEntryFields(), provider, hash };
		this.#recordEntry(entry);
		return entry.id;
	}

	getCredentialPins(): Map<string, { hash: string; lastUsedAt: number }> {
		const pins = new Map<string, { hash: string; lastUsedAt: number }>();
		for (const entry of this.getBranchView()) {
			if (entry.type === "credential_pin") {
				pins.set(entry.provider, { hash: entry.hash, lastUsedAt: new Date(entry.timestamp).getTime() });
			} else if (entry.type === "message" && entry.message.role === "assistant") {
				const pin = pins.get(entry.message.provider);
				if (pin) pin.lastUsedAt = Math.max(pin.lastUsedAt, entry.message.timestamp);
			}
		}
		return pins;
	}

	get branchNavigationRevision(): number {
		return this.#branchNavigationRevision;
	}

	getLeafId(): string | null {
		return this.#index.leafId();
	}

	getLeafEntry(): SessionEntry | undefined {
		return this.#index.leafEntry();
	}

	getLastModelChangeRole(options?: { skipEphemeral?: boolean }): string | undefined {
		return lastModelChangeRole(this.#index.branchView(), options);
	}

	getSessionLocalModelChange(): ModelChangeEntry | undefined {
		const branch = this.getBranchView();
		for (let i = branch.length - 1; i >= 0; i--) {
			const entry = branch[i];
			if (entry.type !== "model_change") continue;
			return entry.role === TEMPORARY_MODEL_CHANGE_ROLE || entry.role === PREWALK_MODEL_CHANGE_ROLE
				? entry
				: undefined;
		}
		return undefined;
	}

	getEntry(id: string): SessionEntry | undefined {
		return this.#index.get(id);
	}

	getTreePosition(): SessionTreePosition | undefined {
		return this.#index.treePosition();
	}

	getCompactionCount(): number {
		return this.#index.compactionCount();
	}

	getChildren(parentId: string): SessionEntry[] {
		return this.#index.childrenOf(parentId);
	}

	getLabel(id: string): string | undefined {
		return this.#index.labelFor(id);
	}

	appendLabelChange(targetId: string, label: string | undefined): string {
		if (!this.#index.has(targetId)) throw new Error(`Entry ${targetId} not found`);
		const entry: LabelEntry = { type: "label", ...this.#freshEntryFields(), targetId, label };
		this.#recordEntry(entry);
		return entry.id;
	}

	getBranch(fromId?: string): SessionEntry[] {
		return this.#index.pathTo(fromId ?? this.#index.leafId());
	}

	getEntriesView(): readonly SessionEntry[] {
		return this.#entries;
	}

	getBranchView(): readonly SessionEntry[] {
		return this.#index.branchView();
	}

	/** Build session context directly from `branchView()` without caching mutable outputs. */
	buildSessionContext(options?: BuildSessionContextOptions): SessionContext {
		return buildSessionContextFromPath(this.#index.branchView(), options);
	}

	#sanitizeLoadedOpenAIResponsesReplayMetadata(): boolean {
		let changed = false;
		for (const entry of this.#entries) {
			if (entry.type !== "message" || entry.message.role !== "assistant") continue;
			const sanitized = sanitizeRehydratedOpenAIResponsesAssistantMessage(entry.message);
			if (sanitized === entry.message) continue;
			entry.message = sanitized;
			changed = true;
		}
		if (changed) this.#bodyRevision++;
		return changed;
	}

	getHeader(): SessionHeader | null {
		return this.#header;
	}

	static getInheritedProviderPromptCacheKey(header: SessionHeader | undefined): string | undefined {
		return header?.taskPromptCacheKey !== undefined ? undefined : (header?.providerPromptCacheKey ?? header?.id);
	}

	async setTaskPromptCacheKey(key: string): Promise<void> {
		if (this.#header.taskPromptCacheKey === key && this.#header.providerPromptCacheKey === undefined) return;
		this.#header.taskPromptCacheKey = key;
		this.#header.providerPromptCacheKey = undefined;
		if (!this.#persist || !this.#sessionFile || !this.#shouldHaveSessionFile()) return;
		this.#rewriteRequired = true;
		await this.#rewriteAtomically();
	}

	setTaskSiblingCandidate(key: string): void {
		this.#taskSiblingCandidate = key;
	}

	getTaskSiblingCandidate(): string | undefined {
		return this.#taskSiblingCandidate;
	}

	clearTaskSiblingCandidate(): void {
		this.#taskSiblingCandidate = undefined;
	}

	getEntries(): SessionEntry[] {
		return [...this.#entries];
	}

	getConversationTip(): SessionEntry | undefined {
		return conversationTip(this.#entries, this.#index.branchView());
	}

	getTree(): SessionTreeNode[] {
		return this.#index.tree(this.#entries);
	}

	branch(branchFromId: string): void {
		if (!this.#index.has(branchFromId)) throw new Error(`Entry ${branchFromId} not found`);
		this.#branchNavigationRevision++;
		this.#setLeaf(branchFromId);
	}

	resetLeaf(): void {
		this.#branchNavigationRevision++;
		this.#setLeaf(null);
	}

	async discardEntryDurably(entryId: string): Promise<void> {
		const entry = this.#index.get(entryId);
		if (!entry) return;
		const children = this.#index.childrenOf(entryId);
		let leafId = entry.parentId;
		if (children.every(c => c.type === "service_tier_change" || c.type === "sampling_change")) {
			for (const child of children) {
				child.parentId = leafId;
				if (child.type === "sampling_change") child.activeLeafId = leafId;
				else leafId = child.id;
			}
			this.#entries = this.#entries.filter(c => c.id !== entryId);
			this.#index.rebuild(this.#entries);
			if (entry.type === "message" && entry.message.role === "assistant") {
				const { api, provider, model, usage, stopReason, errorMessage } = entry.message;
				this.#recordEntry({
					type: "model_usage",
					id: generateId(this.#index),
					parentId: leafId,
					timestamp: entry.timestamp,
					runtime: currentRuntimeIdentity(),
					activeLeafId: leafId,
					purpose: DISCARDED_TURN_USAGE_PURPOSE,
					api,
					provider,
					model,
					usage,
					stopReason,
					...(errorMessage === undefined ? {} : { errorMessage }),
				});
			}
		}
		this.branchWithSummary(leafId, "", { kind: DISCARDED_ENTRY_BRANCH_MARKER, discardedEntryId: entryId });
		await this.rewriteEntries();
	}

	branchWithSummary(branchFromId: string | null, summary: string, details?: unknown, fromExtension?: boolean): string {
		if (branchFromId === null) this.resetLeaf();
		else this.branch(branchFromId);
		const entry: BranchSummaryEntry = {
			type: "branch_summary",
			id: generateId(this.#index),
			parentId: branchFromId,
			timestamp: nowIso(),
			runtime: currentRuntimeIdentity(),
			fromId: branchFromId ?? "root",
			summary,
			details,
			fromExtension,
		};
		this.#recordEntry(entry);
		return entry.id;
	}

	createBranchedSession(
		leafId: string,
		options?: {
			trigger?: SessionForkTrigger;
			origin?: SessionBranchOrigin;
			copyArtifacts?: boolean;
			subagentTree?: SubagentTreeSpend;
		},
	): string | undefined {
		const trigger = options?.trigger;
		const sourceSessionFile = this.#sessionFile;
		const branchPath = this.getBranch(leafId);
		const samplingChange = this.#entries.findLast((e): e is SamplingChangeEntry => e.type === "sampling_change");
		if (branchPath.length === 0) throw new Error(`Entry ${leafId} not found`);

		const entriesToKeep: SessionEntry[] = [];
		for (const entry of branchPath) {
			if (entry.type === "label") continue;
			entriesToKeep.push(entry.activeLeafId === undefined ? entry : { ...entry, activeLeafId: undefined });
		}
		const keptIds = new Set(entriesToKeep.map(e => e.id));
		const timestamp = nowIso();
		const newSessionId = mintSessionId();
		this.#reconcileSessionDirForFallback();
		const newSessionFile = path.join(this.#sessionDir, `${fileSafeTimestamp(timestamp)}_${newSessionId}.jsonl`);
		const header: SessionHeader = {
			type: "session",
			version: CURRENT_SESSION_VERSION,
			id: newSessionId,
			timestamp,
			cwd: this.#cwd,
			origin: this.#origin,
			title: this.#sessionName,
			titleSource: this.#titleSource,
			parentSession: this.#persist ? sourceSessionFile : undefined,
			...(this.#persist && trigger ? { forkTrigger: trigger } : {}),
			...(this.#persist && isAutomaticForkTrigger(trigger)
				? (options?.origin ?? {
						forkedAt: leafId,
						branchOf:
							this.#branchesPast(
								this.#header,
								leafId,
								this.#entries.findIndex(e => e.id === leafId),
							) ?? this.#sessionId,
					})
				: {}),
			providerPromptCacheKey: SessionManager.getInheritedProviderPromptCacheKey(this.#header),
			additionalDirectories: this.#additionalDirectories.length > 0 ? [...this.#additionalDirectories] : undefined,
			inheritedThroughEntryId: inheritedMarkerWithin(
				entriesToKeep,
				this.#entries,
				inheritedPrefixEnd(this.#header.inheritedThroughEntryId, this.#entries),
			),
		};

		const usedIds = new Set(keptIds);
		const labels: LabelEntry[] = [];
		let parentId = entriesToKeep[entriesToKeep.length - 1]?.id ?? null;
		for (const [targetId, label] of this.#index.labelsInEffect()) {
			if (!keptIds.has(targetId)) continue;
			const id = generateId(usedIds);
			usedIds.add(id);
			labels.push({
				type: "label",
				id,
				parentId,
				timestamp: nowIso(),
				runtime: currentRuntimeIdentity(),
				targetId,
				label,
			});
			parentId = id;
		}

		this.#header = header;
		this.#entries = [...entriesToKeep, ...labels];
		if (samplingChange && !keptIds.has(samplingChange.id)) {
			this.#entries.push({ ...samplingChange, parentId, activeLeafId: parentId });
		}
		this.#sessionId = newSessionId;
		this.#taskSiblingCandidate = undefined;
		this.#sessionName = header.title;
		this.#titleSource = header.titleSource;
		this.#titleUpdatedAt = timestamp;
		this.#hasTitleSlot = true;
		this.#index.rebuild(this.#entries);
		if (options?.subagentTree) header.forkBaseline = this.#forkBaseline(options.subagentTree);
		this.#artifactManager = null;
		this.#artifactManagerLocalRoot = null;
		this.#forceFileCreation = this.#persist;

		if (!this.#persist) {
			this.#sessionFile = undefined;
			this.#fileIsCurrent = false;
			this.#rewriteRequired = false;
			return undefined;
		}
		this.#sessionFile = newSessionFile;
		if (options?.copyArtifacts && sourceSessionFile) {
			this.#pendingArtifactCopy = {
				sessionFile: newSessionFile,
				done: copySessionArtifacts(sourceSessionFile, newSessionFile),
			};
		}
		this.#expectedDiskSize = null;
		this.#rewriteSynchronously();
		this.#rememberBreadcrumb(this.#cwd, newSessionFile);
		return newSessionFile;
	}

	static getDefaultSessionDir(
		cwd: string,
		agentDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
	): string {
		return computeDefaultSessionDir(cwd, storage, getSessionsDir(agentDir));
	}

	static getDefaultSessionDirAsync(
		cwd: string,
		agentDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
	): Promise<string> {
		return computeDefaultSessionDirAsync(cwd, storage, getSessionsDir(agentDir));
	}

	static create(
		cwd: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
		options?: Pick<NewSessionOptions, "sessionId">,
	): SessionManager {
		const manager = new SessionManager(
			cwd,
			sessionDir ?? SessionManager.getDefaultSessionDir(cwd, undefined, storage),
			true,
			storage,
		);
		manager.#resetToNewSession(options);
		return manager;
	}

	static createEmptySessionFile(cwd: string, storage: SessionStorage = new FileSessionStorage()): string {
		const sessionDir = SessionManager.getDefaultSessionDir(cwd, undefined, storage);
		const id = mintSessionId();
		const timestamp = nowIso();
		const file = path.join(sessionDir, `${fileSafeTimestamp(timestamp)}_${id}.jsonl`);
		const header: SessionHeader = {
			type: "session",
			version: CURRENT_SESSION_VERSION,
			id,
			timestamp,
			cwd: path.resolve(cwd),
		};
		storage.writeTextSync(file, `${serializeTitleSlot({ updatedAt: timestamp })}${JSON.stringify(header)}\n`);
		return file;
	}

	static async forkFrom(
		sourcePath: string,
		cwd: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
		options?: {
			trigger?: SessionForkTrigger;
			copyArtifacts?: boolean;
			suppressBreadcrumb?: boolean;
			sessionFile?: string;
			resetInheritedCost?: boolean;
			repairInterruptedTail?: boolean;
			sessionId?: string;
		},
	): Promise<SessionManager> {
		const manager = new SessionManager(
			cwd,
			sessionDir ?? SessionManager.getDefaultSessionDir(cwd, undefined, storage),
			true,
			storage,
		);
		manager.#suppressBreadcrumb = options?.suppressBreadcrumb === true;
		let sourceEntries: FileEntry[];
		try {
			sourceEntries = await loadEntriesFromFile(sourcePath, storage, { throwIfMissing: true });
		} catch (err) {
			if (isEnoent(err) || isEnotdir(err)) throw new ForkSourceNotFoundError(sourcePath);
			throw err;
		}
		if (needsVersionMigration(sourceEntries)) migrateToCurrentVersion(sourceEntries);
		await resolveBlobRefsInEntries(sourceEntries, manager.#blobs);

		const sourceHeader =
			sourceEntries[0]?.type === "session"
				? sourceEntries[0]
				: (sourceEntries.find(e => e.type === "session") as SessionHeader | undefined);
		const history = sourceEntries.filter((e): e is SessionEntry => e.type !== "session");
		if (options?.resetInheritedCost) {
			for (const entry of history) {
				resetUsageCost(entryUsage(entry));
				if (entry.type === "message" && entry.message.role === "toolResult" && entry.message.toolName === "task") {
					resetTaskResultBilling(entry.message.details);
				}
			}
		}
		manager.#resetToNewSession(
			{
				parentSession: sourceHeader?.id,
				forkTrigger: options?.trigger ?? "fork",
				providerPromptCacheKey: SessionManager.getInheritedProviderPromptCacheKey(sourceHeader),
				taskPromptCacheKey: sourceHeader?.taskPromptCacheKey,
				sessionId: options?.sessionId,
			},
			options?.sessionFile,
		);
		manager.#header.title = sourceHeader?.title;
		manager.#header.titleSource = sourceHeader?.titleSource;
		manager.#header.inheritedThroughEntryId = options?.resetInheritedCost
			? history.at(-1)?.id
			: inheritedPrefixEnd(sourceHeader?.inheritedThroughEntryId, history);
		manager.#additionalDirectories = (sourceHeader?.additionalDirectories ?? []).filter(d => d !== path.resolve(cwd));
		manager.#header.additionalDirectories =
			manager.#additionalDirectories.length > 0 ? manager.#additionalDirectories : undefined;
		manager.#sessionName = manager.#header.title;
		manager.#titleSource = manager.#header.titleSource;
		manager.#titleUpdatedAt = nowIso();
		manager.#hasTitleSlot = true;
		manager.#entries = history;
		manager.#index.rebuild(history, true);
		manager.#sanitizeLoadedOpenAIResponsesReplayMetadata();
		if (options?.repairInterruptedTail) {
			const branch = manager.#index.branchView();
			const leaf = branch.at(-1);
			if (leaf && !sessionExitFollowsLastMessage(branch)) {
				const results = createInterruptedToolResults(branch, "fork");
				if (results.length > 0) {
					const usedIds = new Set(history.map(e => e.id));
					let parentId = leaf.id;
					for (const message of results) {
						const id = generateId(usedIds);
						usedIds.add(id);
						history.push({
							type: "message",
							id,
							parentId,
							timestamp: nowIso(),
							runtime: currentRuntimeIdentity(),
							message,
						});
						parentId = id;
					}
					manager.#index.rebuild(history);
				}
			}
		}
		manager.#forceFileCreation = true;
		await manager.#rewriteAtomically();
		if (options?.copyArtifacts !== false) await copySessionArtifacts(sourcePath, manager.#sessionFile!);
		return manager;
	}

	static async open(
		filePath: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
		options?: {
			initialCwd?: string;
			parentSession?: string;
			forkTrigger?: SessionForkTrigger;
			suppressBreadcrumb?: boolean;
			throwIfMissing?: boolean;
			keepText?: KeepText;
			writeLock?: WriteLock;
		},
	): Promise<SessionManager> {
		const probed = await loadSessionFile(filePath, storage, { throwIfMissing: options?.throwIfMissing });
		const header =
			probed.entries[0]?.type === "session"
				? probed.entries[0]
				: (probed.entries.find(e => e.type === "session") as SessionHeader | undefined);
		const recordedCwd = header?.cwd;
		const recordedCwdUsable = !!recordedCwd && (await directoryIsEnterable(recordedCwd));
		const cwd = recordedCwdUsable ? recordedCwd : (options?.initialCwd ?? getProjectDir());
		const dir =
			sessionDir ??
			(recordedCwd && !recordedCwdUsable
				? await SessionManager.getDefaultSessionDirAsync(cwd, undefined, storage)
				: path.dirname(path.resolve(filePath)));
		const manager = new SessionManager(cwd, dir, true, storage, sessionDir === undefined ? [] : undefined);
		manager.#suppressBreadcrumb = options?.suppressBreadcrumb === true;
		manager.#keepText = options?.keepText;
		manager.#writeLock = options?.writeLock;
		// Re-read after the async cwd probe only for fail-closed callers (`throwIfMissing`).
		const loaded = options?.throwIfMissing
			? await loadSessionFile(filePath, storage, { throwIfMissing: true })
			: probed;
		await manager.#setSessionFile(filePath, loaded, {
			throwIfMissing: options?.throwIfMissing,
			newSession: { parentSession: options?.parentSession, forkTrigger: options?.forkTrigger },
			checkedHeaderCwdUsable: options?.throwIfMissing ? undefined : recordedCwdUsable,
		});
		return manager;
	}

	static async isStrandedIn(
		session: Pick<SessionInfo, "path" | "cwd">,
		cwd: string,
		sessionDir?: string,
		settings?: Settings,
	): Promise<boolean> {
		if (!session.cwd || !(await directoryIsMissing(session.cwd))) return false;
		const dir = path.resolve(sessionDir ?? SessionManager.getDefaultSessionDir(cwd));
		const home = path.resolve(path.dirname(session.path));
		if (home === dir) return resolveManagedSessionRoot(dir, cwd) !== undefined;
		return (await worktreeSessionDirs(cwd, dir, { settings, stranded: true })).some(s => path.resolve(s) === home);
	}

	static async peekSessionInit(
		filePath: string,
		storage: SessionStorage = new FileSessionStorage(),
	): Promise<{ cwd: string; init: PersistedSessionInit | null } | null> {
		let header: SessionHeader | undefined;
		const initEntries: FileEntry[] = [];
		try {
			await visitEntriesFromFile(
				filePath,
				entry => {
					if (entry.type === "session") header ??= entry;
					else if (entry.type === "session_init") initEntries.push(entry);
				},
				storage,
			);
		} catch {
			return null;
		}
		return header ? { cwd: header.cwd ?? getProjectDir(), init: extractSessionInit(initEntries) } : null;
	}

	static async continueRecent(
		cwd: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
		options: { onSessionContinuation?: (continuation: SessionContinuation) => void } = {},
	): Promise<SessionManager> {
		const dir = sessionDir ?? (await SessionManager.getDefaultSessionDirAsync(cwd, undefined, storage));
		const resolvedCwd = path.resolve(cwd);
		const breadcrumb = await readTerminalBreadcrumbEntry();
		let chosenSession: string | null | undefined;

		if (breadcrumb?.fresh && !breadcrumb.exists) {
			if (
				path.resolve(breadcrumb.cwd) === resolvedCwd &&
				(!sessionDir || pathIsWithin(dir, path.dirname(breadcrumb.sessionFile)))
			) {
				const manager = new SessionManager(cwd, dir, true, storage);
				manager.#resetToNewSession();
				return manager;
			}
		} else if (breadcrumb) {
			breadcrumb.sessionFile = resolveBreadcrumbToInteractiveRoot(breadcrumb.sessionFile);
			const breadcrumbCwd = path.resolve(breadcrumb.cwd);
			if (breadcrumbCwd === resolvedCwd) {
				if (!sessionDir || pathIsWithin(dir, breadcrumb.sessionFile)) chosenSession = breadcrumb.sessionFile;
			} else {
				let newestInTargetDir = await findMostRecentNonEmptySession(dir, storage);
				const breadcrumbFile = path.resolve(breadcrumb.sessionFile);
				const breadcrumbCwdMissing = !fs.existsSync(breadcrumbCwd);
				const newestIsBreadcrumb = newestInTargetDir ? path.resolve(newestInTargetDir) === breadcrumbFile : false;
				let currentProjectAlreadyHasSession = false;
				if (breadcrumbCwdMissing && newestIsBreadcrumb) {
					const localSession = (await SessionManager.list(cwd, dir, storage)).find(
						s =>
							path.resolve(s.path) !== breadcrumbFile &&
							s.cwd &&
							path.resolve(s.cwd) === resolvedCwd &&
							!isEmptySession(s),
					);
					if (localSession) {
						newestInTargetDir = localSession.path;
						currentProjectAlreadyHasSession = true;
					}
				}
				const candidateForMove =
					breadcrumbCwdMissing &&
					(newestInTargetDir === null || (newestIsBreadcrumb && !currentProjectAlreadyHasSession));
				if (candidateForMove && hasPositiveMovedProjectEvidence(breadcrumb.cwdIdentity, resolvedCwd)) {
					logger.warn("Re-rooting moved session", { from: breadcrumbCwd, to: resolvedCwd });
					const continuation = await findSessionContinuation(breadcrumb.sessionFile, storage);
					const manager = await SessionManager.open(
						continuation?.session.path ?? breadcrumb.sessionFile,
						undefined,
						storage,
						{
							initialCwd: breadcrumbCwd,
						},
					);
					try {
						await manager.moveTo(cwd, sessionDir);
						if (continuation) options.onSessionContinuation?.(continuation);
						return manager;
					} catch (err) {
						if (!(err instanceof SessionMoveRefusedError)) throw err;
						logger.warn("Not re-rooting moved session: it is open in another omp process", {
							from: breadcrumbCwd,
							to: resolvedCwd,
						});
						await manager.close();
					}
				} else if (candidateForMove) {
					logger.warn(
						"Not relocating session: project directory is unavailable and there is no evidence it moved here",
						{
							from: breadcrumbCwd,
							to: resolvedCwd,
						},
					);
				}
				chosenSession = newestInTargetDir;
			}
		}

		const resumableCopy = async (picked: string): Promise<string | undefined> => {
			const fromBreadcrumb = !!breadcrumb && path.resolve(picked) === path.resolve(breadcrumb.sessionFile);
			const continuation = fromBreadcrumb
				? await findSessionContinuation(picked, storage)
				: await findRecentSessionContinuation(picked, storage);
			const resumable = continuation?.session.path ?? picked;
			if (storage.isSessionOwnedElsewhere?.(resumable)) {
				logger.debug("Not continuing a session another omp process writes", { sessionFile: resumable });
				return undefined;
			}
			if (continuation) options.onSessionContinuation?.(continuation);
			return resumable;
		};

		let resumed = chosenSession ? await resumableCopy(chosenSession) : undefined;
		if (resumed === undefined && chosenSession !== null) {
			const skipped = chosenSession ? path.resolve(chosenSession) : undefined;
			for (const session of await listSessions(dir, storage)) {
				if (isEmptySession(session) || path.resolve(session.path) === skipped) continue;
				resumed = await resumableCopy(session.path);
				if (resumed !== undefined) break;
			}
		}
		const manager = new SessionManager(cwd, dir, true, storage);
		if (resumed) await manager.setSessionFile(resumed);
		else manager.#resetToNewSession();
		return manager;
	}

	static inMemory(
		cwd: string = getProjectDir(),
		storage: SessionStorage = new MemorySessionStorage(),
		options?: Pick<NewSessionOptions, "sessionId">,
	): SessionManager {
		const manager = new SessionManager(cwd, "", false, storage);
		manager.#resetToNewSession(options);
		return manager;
	}

	static async list(
		cwd: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
	): Promise<SessionInfo[]> {
		return listSessions(
			sessionDir ?? (await SessionManager.getDefaultSessionDirAsync(cwd, undefined, storage)),
			storage,
		);
	}

	static async listAll(storage: SessionStorage = new FileSessionStorage()): Promise<SessionInfo[]> {
		return listAllSessions(storage);
	}

	static async listForPicker(
		cwd: string,
		sessionDir?: string,
		storage: SessionStorage = new FileSessionStorage(),
		worktreeScope: "directory" | "repo" = "repo",
		settings?: Settings,
	): Promise<PickerListing> {
		const dir = sessionDir ?? (await SessionManager.getDefaultSessionDirAsync(cwd, undefined, storage));
		const siblingDirs = worktreeScope === "repo" ? await worktreeSessionDirs(cwd, dir, { settings }) : [];
		return listSessionsForPicker(dir, storage, new Set(), siblingDirs);
	}
}

export function hasConversationalHistory(entries: readonly FileEntry[]): boolean {
	return entries.some(e => e.type === "message" && (e.message.role === "user" || e.message.role === "assistant"));
}

export function extractSessionInit(entries: readonly FileEntry[]): PersistedSessionInit | null {
	let init: PersistedSessionInit | null = null;
	for (const entry of entries) {
		if (entry.type !== "session_init") continue;
		init = {
			systemPrompt: typeof entry.systemPrompt === "string" ? [entry.systemPrompt] : entry.systemPrompt,
			task: entry.task,
			tools: entry.tools,
			mountedTools: entry.mountedTools,
			agent: entry.agent,
			modelRole: entry.modelRole,
			resolvedModel: entry.resolvedModel,
			...(entry.perCallModel ? { perCallModel: true } : undefined),
			perCallModelIdentity: entry.perCallModelIdentity,
			perCallThinkingLevel: entry.perCallThinkingLevel,
			retryFallback: entry.retryFallback,
			readOnly: entry.readOnly,
			outputSchema: entry.outputSchema,
			outputSchemaMode: entry.outputSchemaMode,
			restrictToolNames: entry.restrictToolNames,
			readSummarize: entry.readSummarize,
			memory: entry.memory,
			spawns: entry.spawns,
			advisor: entry.advisor,
			isolated: entry.isolated,
			...(entry.compactionThreshold !== undefined ? { compactionThreshold: entry.compactionThreshold } : undefined),
			...(entry.workPoolYieldItems !== undefined ? { workPoolYieldItems: entry.workPoolYieldItems } : undefined),
			...(entry.parentToolCallId !== undefined ? { parentToolCallId: entry.parentToolCallId } : undefined),
		};
	}
	return init;
}

export async function cleanupEmptyMoveSession(
	sessionManager: SessionManager,
	movedFromEmptySessionFile: string | undefined,
): Promise<void> {
	const sessionFile = sessionManager.getSessionFile();
	if (!sessionFile || !movedFromEmptySessionFile) return;
	if (path.resolve(sessionFile) !== path.resolve(movedFromEmptySessionFile)) return;
	if (hasConversationalHistory(sessionManager.getEntries())) return;
	try {
		await sessionManager.dropSession(sessionFile);
	} catch (err) {
		logger.warn("Failed to clean up empty move session", { sessionFile, error: String(err) });
	}
}
