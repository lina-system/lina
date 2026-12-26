import type { ImageContent } from "@lina-agent-runtime/ai";
import type { PipeStreams } from "@lina-agent-runtime/natives";
import { isRecord, logger, truncate } from "@lina-agent-runtime/utils";
import type { ShellTrace } from "@lina-agent-runtime/wire";
import { IrcBus } from "../irc/bus";
import { yieldQueueStaleMessage } from "../session/yield-queue";
import type { StructuredSubagentOutput } from "../task/task-details";
import type { OutputMeta } from "../tools/output-meta-format";
import { deriveJobSlug, sanitizeJobSlug } from "./job-id";
import type { JobTextChunk, JobWidgetBrief, JobWidgetInputs, NamedJobTextSource } from "./text-tap";

export type { JobTextChunk, JobWidgetBrief, JobWidgetInputs, NamedJobTextSource };

export interface JobWidgetRegistry {
	dispose(): void;
	forget(jobId: string): void;
	subscribe(cb: () => void): () => void;
	view(job: AsyncJob): import("../tools/details/job-widget").JobWidgetView | undefined;
	requestCaption?(job: AsyncJob): void;
}

const DELIVERY_RETRY_BASE_MS = 500;
const DELIVERY_RETRY_MAX_MS = 30_000;
const DELIVERY_RETRY_JITTER_MS = 200;
// Matched by message: the sink may sit behind the thread RPC boundary.
const STALE_ASYNC_RESULT_ERROR = yieldQueueStaleMessage("async-result");
const DEFAULT_RETENTION_MS = 5 * 60 * 1000;
/** Maximum characters kept in a command-derived async job label. */
export const ASYNC_JOB_LABEL_MAX_CHARS = 120;
/** Consumed rows evict shortly after delivery/recovery; unconsumed rows keep DEFAULT_RETENTION_MS. */
const CONSUMED_RESULT_EVICTION_MS = 30_000;
const EVICTED_JOB_LIMIT = 256;
/** Grace after ASIDE_MESSAGE_COMMIT so the model's next call can still read advertised `agent://` files. */
const RETAINED_ARTIFACTS_CLEANUP_GRACE_MS = 60_000;
/** Upper bound so a hung delivery sink cannot leak retained temp dirs (PR #10625 review). */
const RETAINED_ARTIFACTS_CLEANUP_MAX_WAIT_MS = DEFAULT_RETENTION_MS;
const DEFAULT_MAX_RUNNING_JOBS = 15;
const MAX_LISTED_JOB_HOLDERS = 8;
/** Abort reason used only when the owning session shuts down the entire manager. */
export const ASYNC_JOB_MANAGER_SHUTDOWN_REASON = Symbol("AsyncJobManager shutdown");

/** Format a command into a single-line bounded label stored on a managed job row. */
export function formatAsyncJobLabel(command: string): string {
	return truncate(command.replace(/\s+/g, " ").trim(), ASYNC_JOB_LABEL_MAX_CHARS, "...");
}

export type AsyncJobType = "bash" | "task" | "eval";

export interface AsyncJobRunResult {
	text: string;
	structured?: StructuredSubagentOutput;
	agentOutputPublished?: boolean;
}

/** Job-body failure carrying structured output so strict-mode failures keep the invalid payload. */
export class AsyncJobError extends Error {
	constructor(
		message: string,
		readonly structured?: StructuredSubagentOutput,
	) {
		super(message);
		this.name = "AsyncJobError";
	}
}

export interface AsyncJobDetails extends Record<string, unknown> {
	images?: ImageContent[];
	meta?: OutputMeta;
}

/** Progress record of one task job's agent; prefers exact `agentId` match, else first record. */
export function agentProgress(
	details: AsyncJobDetails | undefined,
	agentId: string,
): Record<string, unknown> | undefined {
	const progress = details?.progress;
	if (!Array.isArray(progress)) return undefined;
	let first: Record<string, unknown> | undefined;
	for (const record of progress) {
		if (!isRecord(record)) continue;
		if (record.id === agentId) return record;
		first ??= record;
	}
	return first;
}

export interface EvictedJob {
	id: string;
	type: AsyncJobType;
	label: string;
	ownerId?: string;
	status: AsyncJob["status"];
	endTime?: number;
	evictedAt: number;
	delivered: boolean;
	reason: "expired" | "cleared";
}

export interface AsyncJob {
	id: string;
	type: AsyncJobType;
	status: "running" | "completed" | "failed" | "cancelled";
	startTime: number;
	endTime?: number;
	label: string;
	intent?: string;
	request?: string;
	abortController: AbortController;
	promise: Promise<void>;
	resultText?: string;
	errorText?: string;
	structured?: StructuredSubagentOutput;
	progressText?: string;
	latestDetails?: AsyncJobDetails;
	ownerId?: string;
	agentId?: string;
	agentOutputPublished?: boolean;
	process?: AsyncJobProcess;
	widgetInputs?: JobWidgetInputs;
	/** Parked behind a caller-managed gate; excluded from running-job cap until `markRunning()`. */
	queued?: boolean;
	/** Backing a foreground call; hidden and delivery-suppressed until `backgroundJob()`. */
	foreground?: boolean;
	/** Retained temp artifacts cleanup, invoked once on eviction or disposal. */
	retainedArtifactsCleanup?: () => Promise<void>;
}

export interface AsyncJobProcess {
	readonly command: string;
	readonly cwd: string;
	pids(): readonly number[];
	readonly streams?: PipeStreams;
	outputModified?(): number | undefined;
	trace?(): ShellTrace | undefined;
}

export type AsyncJobDeliverySink = (jobId: string, text: string, job?: AsyncJob) => void | Promise<void>;

export interface AsyncJobManagerOptions {
	/** Sink for unowned jobs only; owned jobs without a live sink dead-letter instead of leaking. */
	onJobComplete?: AsyncJobDeliverySink;
	maxRunningJobs?: number | (() => number);
	retentionMs?: number;
	retainedArtifactsCleanupGraceMs?: number;
	retainedArtifactsCleanupMaxWaitMs?: number;
	consumedResultEvictionMs?: number;
}

type JobSnapshotFields = Pick<
	AsyncJob,
	| "type"
	| "status"
	| "startTime"
	| "endTime"
	| "label"
	| "intent"
	| "structured"
	| "agentId"
	| "agentOutputPublished"
	| "latestDetails"
>;

interface AsyncJobDelivery {
	jobId: string;
	text: string;
	attempt: number;
	nextAttemptAt: number;
	lastError?: string;
	ownerId?: string;
	promise?: Promise<void>;
	/** Enqueue-time snapshot so deliveries recovered after row eviction still carry `structured`/metadata. */
	jobSnapshot?: JobSnapshotFields;
}

export interface AsyncJobDeliveryState {
	queued: number;
	delivering: boolean;
	nextRetryAt?: number;
	pendingJobIds: string[];
}

export interface AsyncJobReapResult {
	settled: boolean;
	pendingJobIds: string[];
	completion: Promise<void>;
}

export interface AsyncJobRegisterOptions {
	id?: string;
	slug?: string;
	ownerId?: string;
	agentId?: string;
	onProgress?: (text: string, details?: AsyncJobDetails) => void | Promise<void>;
	queued?: boolean;
	foreground?: boolean;
	process?: AsyncJobProcess;
	intent?: string;
	request?: string;
	widgetInputs?: JobWidgetInputs;
}

export interface AsyncJobFilter {
	ownerId: string | undefined;
}

export interface AsyncJobRunContext {
	jobId: string;
	signal: AbortSignal;
	reportProgress: (text: string, details?: AsyncJobDetails) => Promise<void>;
	markRunning: () => void;
}

export type AsyncJobRun = (ctx: AsyncJobRunContext) => Promise<string | AsyncJobRunResult>;

export interface AsyncJobManagerApi {
	readonly widgets: JobWidgetRegistry | undefined;
	readonly atCapacity: boolean;
	onJobSettled(listener: () => void): () => void;
	onJobsChanged(listener: () => void, ids?: readonly string[]): () => void;
	register(type: AsyncJobType, label: string, run: AsyncJobRun, options?: AsyncJobRegisterOptions): string;
	publishCompleted(
		type: AsyncJobType,
		label: string,
		result: AsyncJobRunResult,
		options: { id?: string; ownerId?: string; agentId?: string },
	): string;
	publishFailed(
		type: AsyncJobType,
		label: string,
		errorText: string,
		options: { id?: string; ownerId?: string; agentId?: string },
	): string;
	cancel(id: string, filter?: AsyncJobFilter): boolean;
	getJob(id: string): AsyncJob | undefined;
	getRunningJobs(filter?: AsyncJobFilter): AsyncJob[];
	getRecentJobs(limit?: number, filter?: AsyncJobFilter): AsyncJob[];
	getAllJobs(filter?: AsyncJobFilter): AsyncJob[];
	backgroundJob(jobId: string): boolean;
	releaseForegroundJob(jobId: string): void;
	getDeliveryState(filter?: AsyncJobFilter): AsyncJobDeliveryState;
	hasPendingDeliveries(filter?: AsyncJobFilter): boolean;
	watchJobs(jobIds: string[]): number;
	unwatchJobs(jobIds: string[]): number;
	acknowledgeDeliveries(jobIds: string[]): number;
	consumeJobResults(jobIds: string[]): number;
	isJobResultConsumed(jobId: string): boolean;
	cancelAll(filter?: AsyncJobFilter, reason?: unknown): void;
	evictCompletedJobs(filter?: AsyncJobFilter): number;
	getEvictedJob(id: string, filter?: AsyncJobFilter): EvictedJob | undefined;
	getEvictedJobs(filter?: AsyncJobFilter): EvictedJob[];
	waitForAll(): Promise<void>;
	registerDeliverySink(ownerId: string, sink: AsyncJobDeliverySink): () => void;
	waitForOwnerJobs(ownerId: string, options?: { timeoutMs?: number; excludeSuppressed?: boolean }): Promise<boolean>;
	cancelAndReapOwnerJobs(ownerId: string, deadlineAt: number): Promise<AsyncJobReapResult>;
	drainDeliveries(options?: { timeoutMs?: number; filter?: AsyncJobFilter }): Promise<boolean>;
	isDeliverySuppressed(jobId: string): boolean;
	isDeliveryPending(jobId: string): boolean;
	isDeliverySuperseded(jobId: string): boolean;
}

const errorMessage = (error: unknown): string => (error instanceof Error ? error.message : String(error));
const clampMs = (value: number | undefined, fallback: number): number => Math.max(0, Math.floor(value ?? fallback));
const distinctJobIds = (jobIds: string[]): string[] =>
	Array.from(new Set(jobIds.map(id => id.trim()).filter(id => id.length > 0)));
const settledText = (job: AsyncJob): string =>
	job.status === "completed" ? (job.resultText ?? "") : (job.errorText ?? "");

function uniqueSuffixId(base: string, isTaken: (id: string) => boolean): string {
	if (!isTaken(base)) return base;
	let suffix = 2;
	while (isTaken(`${base}-${suffix}`)) suffix++;
	return `${base}-${suffix}`;
}

/** Resolves `true` if `promise` settles before `timeoutMs` elapses, else `false`. */
async function raceDeadline(promise: Promise<unknown>, timeoutMs: number): Promise<boolean> {
	const timeout = Promise.withResolvers<false>();
	const timer = setTimeout(() => timeout.resolve(false), timeoutMs);
	timer.unref();
	try {
		return await Promise.race([promise.then(() => true as const), timeout.promise]);
	} finally {
		clearTimeout(timer);
	}
}

function formatJobHolders(jobs: Iterable<AsyncJob>): string {
	const holders = new Map<string, number>();
	let ownerless = 0;
	for (const job of jobs) {
		if (job.status !== "running" || job.queued) continue;
		if (job.ownerId === undefined) ownerless++;
		else holders.set(job.ownerId, (holders.get(job.ownerId) ?? 0) + 1);
	}
	const sorted = [...holders].sort(([a, m], [b, n]) => n - m || a.localeCompare(b));
	const parts = sorted.slice(0, MAX_LISTED_JOB_HOLDERS).map(([holder, count]) => `${JSON.stringify(holder)} ${count}`);
	if (sorted.length > parts.length) parts.push(`${sorted.length - parts.length} more`);
	const listed = parts.join(", ");
	if (ownerless === 0) return listed;
	return listed ? `${listed}; ${ownerless} without an owner` : `${ownerless} without an owner`;
}

export class AsyncJobManager implements AsyncJobManagerApi {
	static #instance: AsyncJobManager | undefined;
	static instance(): AsyncJobManager | undefined {
		return AsyncJobManager.#instance;
	}
	static setInstance(value: AsyncJobManager | undefined): void {
		AsyncJobManager.#instance = value;
	}
	static resetForTests(): void {
		AsyncJobManager.#instance = undefined;
	}

	readonly #jobs = new Map<string, AsyncJob>();
	readonly #deliveries: AsyncJobDelivery[] = [];
	readonly #inFlightDeliveries: AsyncJobDelivery[] = [];
	readonly #suppressedDeliveries = new Set<string>();
	/** Jobs whose queued/in-flight push a foreground snapshot superseded (#16135 review). */
	readonly #supersededDeliveries = new Set<string>();
	readonly #watchedJobs = new Set<string>();
	readonly #consumedJobResults = new Set<string>();
	readonly #evictionTimers = new Map<string, NodeJS.Timeout>();
	readonly #evicted = new Map<string, EvictedJob>();
	readonly #releasedForegroundJobs = new Set<string>();
	readonly #usedAutoIds = new Set<string>();
	readonly #deliverySinks = new Map<string, AsyncJobDeliverySink>();
	readonly #onJobComplete: AsyncJobManagerOptions["onJobComplete"];
	readonly #maxRunningJobsOption: AsyncJobManagerOptions["maxRunningJobs"];
	readonly #retentionMs: number;
	readonly #retainedArtifactsCleanupGraceMs: number;
	readonly #retainedArtifactsCleanupMaxWaitMs: number;
	readonly #consumedResultEvictionMs: number;
	#deliveryLoop: Promise<void> | undefined;
	#deliveryQueueChanged = Promise.withResolvers<void>();
	#disposed = false;
	widgets: JobWidgetRegistry | undefined;
	readonly #settleListeners = new Set<() => void>();
	readonly #changeListeners = new Set<(id: string) => void>();

	constructor(options: AsyncJobManagerOptions) {
		this.#onJobComplete = options.onJobComplete;
		this.#maxRunningJobsOption = options.maxRunningJobs;
		this.#retentionMs = clampMs(options.retentionMs, DEFAULT_RETENTION_MS);
		this.#retainedArtifactsCleanupGraceMs = clampMs(
			options.retainedArtifactsCleanupGraceMs,
			RETAINED_ARTIFACTS_CLEANUP_GRACE_MS,
		);
		this.#retainedArtifactsCleanupMaxWaitMs = clampMs(
			options.retainedArtifactsCleanupMaxWaitMs,
			RETAINED_ARTIFACTS_CLEANUP_MAX_WAIT_MS,
		);
		this.#consumedResultEvictionMs = clampMs(options.consumedResultEvictionMs, CONSUMED_RESULT_EVICTION_MS);
	}

	onJobSettled(listener: () => void): () => void {
		this.#settleListeners.add(listener);
		return () => {
			this.#settleListeners.delete(listener);
		};
	}

	onJobsChanged(listener: () => void, ids?: readonly string[]): () => void {
		const notify = ids
			? (id: string) => {
					if (ids.includes(id)) listener();
				}
			: listener;
		this.#changeListeners.add(notify);
		return () => {
			this.#changeListeners.delete(notify);
		};
	}

	#notifyJobsChanged(jobId: string): void {
		for (const listener of this.#changeListeners) {
			try {
				listener(jobId);
			} catch (error) {
				logger.warn("Async job change listener failed", { jobId, error: errorMessage(error) });
			}
		}
	}

	#filterJobs(filter?: AsyncJobFilter): AsyncJob[] {
		const jobs = Array.from(this.#jobs.values());
		return filter ? jobs.filter(job => job.ownerId === filter.ownerId) : jobs;
	}

	#visibleJobs(filter?: AsyncJobFilter): AsyncJob[] {
		return this.#filterJobs(filter).filter(job => !job.foreground);
	}

	get #maxRunningJobs(): number {
		const value =
			typeof this.#maxRunningJobsOption === "function" ? this.#maxRunningJobsOption() : this.#maxRunningJobsOption;
		return Math.max(1, Math.floor(value ?? DEFAULT_MAX_RUNNING_JOBS));
	}

	#activeJobCount(): number {
		let count = 0;
		for (const job of this.#jobs.values()) {
			if (job.status === "running" && !job.queued) count++;
		}
		return count;
	}

	get atCapacity(): boolean {
		return this.#disposed || this.#activeJobCount() >= this.#maxRunningJobs;
	}

	register(type: AsyncJobType, label: string, run: AsyncJobRun, options?: AsyncJobRegisterOptions): string {
		if (this.#disposed) throw new Error("Async job manager is disposed");
		const maxRunningJobs = this.#maxRunningJobs;
		if (this.#activeJobCount() >= maxRunningJobs) {
			// Subagents share this cap without appearing in the parent's list: name slot holders.
			throw new Error(
				`Background job limit reached (${maxRunningJobs}). Running: ${formatJobHolders(this.#jobs.values())}. Wait for running jobs to finish or cancel one.`,
			);
		}
		const id = this.#claimJobId({
			preferredId: options?.id,
			slug: options?.slug,
			type,
			label,
			command: options?.process?.command,
			foreground: options?.foreground,
		});
		if (options?.foreground) this.#suppressedDeliveries.add(id);
		const abortController = new AbortController();
		const job: AsyncJob = {
			id,
			type,
			status: "running",
			startTime: Date.now(),
			label,
			...(options?.intent ? { intent: options.intent } : {}),
			...(options?.request ? { request: options.request } : {}),
			abortController,
			promise: Promise.resolve(),
			ownerId: options?.ownerId,
			agentId: options?.agentId,
			process: options?.process,
			widgetInputs: options?.widgetInputs,
			queued: options?.queued === true,
			...(options?.foreground ? { foreground: true } : {}),
		};
		const reportProgress = async (text: string, details?: AsyncJobDetails): Promise<void> => {
			job.progressText = text;
			if (details) job.latestDetails = details;
			this.#notifyJobsChanged(id);
			if (!options?.onProgress) return;
			try {
				await options.onProgress(text, details);
			} catch (error) {
				logger.warn("Async job progress callback failed", { jobId: id, error: errorMessage(error) });
			}
		};
		job.promise = (async () => {
			try {
				const outcome = await run({
					jobId: id,
					signal: abortController.signal,
					reportProgress,
					markRunning: () => {
						if (!job.queued) return;
						job.queued = false;
						this.#notifyJobsChanged(id);
					},
				});
				job.endTime = Date.now();
				const text = typeof outcome === "string" ? outcome : outcome.text;
				if (typeof outcome !== "string") {
					if (outcome.structured) job.structured = outcome.structured;
					if (outcome.agentOutputPublished !== undefined) job.agentOutputPublished = outcome.agentOutputPublished;
				}
				job.resultText = text;
				if (job.status !== "cancelled") {
					job.status = "completed";
					this.#recordAgentReply(job);
					this.#enqueueDelivery(id, text);
				}
			} catch (error) {
				job.endTime = Date.now();
				if (error instanceof AsyncJobError && error.structured) job.structured = error.structured;
				const text = errorMessage(error);
				job.errorText = text;
				if (job.status !== "cancelled") {
					job.status = "failed";
					this.#recordAgentReply(job);
					this.#enqueueDelivery(id, text);
				}
			}
			if (this.#releasedForegroundJobs.has(id)) this.#discardForegroundJob(id);
			else this.#scheduleEviction(id);
			for (const listener of this.#settleListeners) {
				try {
					listener();
				} catch (error) {
					logger.warn("Async job settle listener failed", { jobId: id, error: errorMessage(error) });
				}
			}
			this.#notifyJobsChanged(id);
		})();
		this.#jobs.set(id, job);
		this.#evicted.delete(id);
		this.#notifyJobsChanged(id);
		return id;
	}

	publishCompleted(
		type: AsyncJobType,
		label: string,
		result: AsyncJobRunResult,
		options: { id?: string; ownerId?: string; agentId?: string },
	): string {
		return this.#publishSettled(
			type,
			label,
			options,
			{
				status: "completed",
				resultText: result.text,
				structured: result.structured,
				agentOutputPublished: result.agentOutputPublished,
			},
			result.text,
		);
	}

	publishFailed(
		type: AsyncJobType,
		label: string,
		errorText: string,
		options: { id?: string; ownerId?: string; agentId?: string },
	): string {
		return this.#publishSettled(type, label, options, { status: "failed", errorText }, errorText);
	}

	#publishSettled(
		type: AsyncJobType,
		label: string,
		options: { id?: string; ownerId?: string; agentId?: string },
		settled: Pick<AsyncJob, "status" | "resultText" | "errorText" | "structured" | "agentOutputPublished">,
		deliveryText: string,
	): string {
		if (this.#disposed) throw new Error("Async job manager is disposed");
		const now = Date.now();
		const job: AsyncJob = {
			id: this.#claimJobId({ preferredId: options.id, type, label }),
			type,
			startTime: now,
			endTime: now,
			label,
			abortController: new AbortController(),
			promise: Promise.resolve(),
			ownerId: options.ownerId,
			agentId: options.agentId,
			...settled,
		};
		this.#jobs.set(job.id, job);
		this.#evicted.delete(job.id);
		this.#recordAgentReply(job);
		this.#enqueueDelivery(job.id, deliveryText);
		this.#scheduleEviction(job.id);
		this.#notifyJobsChanged(job.id);
		return job.id;
	}

	#recordAgentReply(job: AsyncJob): void {
		if (job.agentId !== undefined && job.ownerId !== undefined) IrcBus.recordReply(job.agentId, job.ownerId);
	}

	#abortJob(job: AsyncJob, reason?: unknown): void {
		job.status = "cancelled";
		job.abortController.abort(reason);
		this.#notifyJobsChanged(job.id);
	}

	cancel(id: string, filter?: AsyncJobFilter): boolean {
		const job = this.#jobs.get(id);
		if (!job || (filter && job.ownerId !== filter.ownerId) || job.status !== "running") return false;
		this.#abortJob(job);
		return true;
	}

	getJob(id: string): AsyncJob | undefined {
		return this.#jobs.get(id);
	}

	getRunningJobs(filter?: AsyncJobFilter): AsyncJob[] {
		return this.#visibleJobs(filter).filter(job => job.status === "running");
	}

	getRecentJobs(limit = 10, filter?: AsyncJobFilter): AsyncJob[] {
		return this.#visibleJobs(filter)
			.filter(job => job.status !== "running")
			.sort((a, b) => b.startTime - a.startTime)
			.slice(0, limit);
	}

	getAllJobs(filter?: AsyncJobFilter): AsyncJob[] {
		return this.#visibleJobs(filter);
	}

	backgroundJob(jobId: string): boolean {
		const job = this.#jobs.get(jobId);
		if (!job) return false;
		if (!job.foreground) return true;
		job.foreground = undefined;
		this.#usedAutoIds.add(jobId);
		this.#suppressedDeliveries.delete(jobId);
		if (job.status === "completed" || job.status === "failed") {
			this.#enqueueDelivery(jobId, settledText(job));
		}
		this.#notifyJobsChanged(jobId);
		return true;
	}

	releaseForegroundJob(jobId: string): void {
		const job = this.#jobs.get(jobId);
		if (!job?.foreground) return;
		if (job.endTime !== undefined) this.#discardForegroundJob(jobId);
		else this.#releasedForegroundJobs.add(jobId);
	}

	getDeliveryState(filter?: AsyncJobFilter): AsyncJobDeliveryState {
		const deliveries = this.#filterPending(this.#deliveries, filter);
		const inFlight = this.#filterPending(this.#inFlightDeliveries, filter);
		const nextRetryAt = deliveries.reduce<number | undefined>(
			(next, delivery) => (next === undefined ? delivery.nextAttemptAt : Math.min(next, delivery.nextAttemptAt)),
			undefined,
		);
		return {
			queued: deliveries.length + inFlight.length,
			delivering: inFlight.length > 0 || (this.#deliveryLoop !== undefined && deliveries.length > 0),
			nextRetryAt,
			pendingJobIds: deliveries.concat(inFlight).map(delivery => delivery.jobId),
		};
	}

	hasPendingDeliveries(filter?: AsyncJobFilter): boolean {
		return this.getDeliveryState(filter).queued > 0;
	}

	watchJobs(jobIds: string[]): number {
		const unique = distinctJobIds(jobIds);
		for (const jobId of unique) this.#watchedJobs.add(jobId);
		this.#notifyDeliveryQueueChanged();
		return unique.length;
	}

	unwatchJobs(jobIds: string[]): number {
		let removed = 0;
		for (const jobId of distinctJobIds(jobIds)) {
			if (!this.#watchedJobs.delete(jobId)) continue;
			removed += 1;
			const job = this.#jobs.get(jobId);
			if (!job || (job.status !== "completed" && job.status !== "failed")) continue;
			if (this.isDeliverySuppressed(jobId) || this.#consumedJobResults.has(jobId)) continue;
			if (!this.isDeliveryPending(jobId)) this.#enqueueDelivery(jobId, settledText(job));
		}
		return removed;
	}

	acknowledgeDeliveries(jobIds: string[]): number {
		const unique = distinctJobIds(jobIds);
		if (unique.length === 0) return 0;
		for (const jobId of unique) this.#suppressedDeliveries.add(jobId);
		const before = this.#deliveries.length;
		this.#deliveries.splice(
			0,
			this.#deliveries.length,
			...this.#deliveries.filter(delivery => !this.isDeliverySuppressed(delivery.jobId)),
		);
		this.#notifyDeliveryQueueChanged();
		return before - this.#deliveries.length;
	}

	consumeJobResults(jobIds: string[]): number {
		const unique = distinctJobIds(jobIds);
		// Record superseded pushes BEFORE acknowledging drops queued entries (#16135 review).
		for (const jobId of unique) {
			if (this.isDeliveryPending(jobId)) this.#supersededDeliveries.add(jobId);
		}
		this.acknowledgeDeliveries(unique);
		let consumed = 0;
		for (const jobId of unique) {
			if (this.#consumeJobResult(jobId)) consumed += 1;
		}
		return consumed;
	}

	isJobResultConsumed(jobId: string): boolean {
		return this.#consumedJobResults.has(jobId);
	}

	cancelAll(filter?: AsyncJobFilter, reason?: unknown): void {
		for (const job of this.#filterJobs(filter)) {
			if (job.status === "running") this.#abortJob(job, reason);
		}
	}

	evictCompletedJobs(filter?: AsyncJobFilter): number {
		let evicted = 0;
		for (const job of this.#filterJobs(filter)) {
			if (job.status !== "completed" && job.status !== "failed") continue;
			this.acknowledgeDeliveries([job.id]);
			if (this.#evictJob(job.id, "cleared")) evicted += 1;
		}
		return evicted;
	}

	getEvictedJob(id: string, filter?: AsyncJobFilter): EvictedJob | undefined {
		const record = this.#evicted.get(id);
		return !record || (filter && record.ownerId !== filter.ownerId) ? undefined : record;
	}

	getEvictedJobs(filter?: AsyncJobFilter): EvictedJob[] {
		const records = [...this.#evicted.values()].reverse();
		return filter ? records.filter(record => record.ownerId === filter.ownerId) : records;
	}

	async waitForAll(): Promise<void> {
		await Promise.all(Array.from(this.#jobs.values(), job => job.promise));
	}

	registerDeliverySink(ownerId: string, sink: AsyncJobDeliverySink): () => void {
		this.#deliverySinks.set(ownerId, sink);
		return () => {
			// Guard identity so a revived session's registration survives its predecessor's late cleanup.
			if (this.#deliverySinks.get(ownerId) === sink) this.#deliverySinks.delete(ownerId);
		};
	}

	async waitForOwnerJobs(
		ownerId: string,
		options?: { timeoutMs?: number; excludeSuppressed?: boolean },
	): Promise<boolean> {
		const deadline =
			options?.timeoutMs === undefined ? Number.POSITIVE_INFINITY : Date.now() + Math.max(0, options.timeoutMs);
		const awaited = new Set<string>();
		for (;;) {
			const pending = this.#filterJobs({ ownerId }).filter(
				job => !awaited.has(job.id) && (options?.excludeSuppressed !== true || !this.isDeliverySuppressed(job.id)),
			);
			if (pending.length === 0) return true;
			for (const job of pending) awaited.add(job.id);
			if (
				!(await this.#waitForDeliveryPromise(
					Promise.all(pending.map(job => job.promise)).then(() => {}),
					deadline,
				))
			) {
				return false;
			}
		}
	}

	async cancelAndReapOwnerJobs(ownerId: string, deadlineAt: number): Promise<AsyncJobReapResult> {
		this.cancelAll({ ownerId });
		if (await this.waitForOwnerJobs(ownerId, { timeoutMs: Math.max(0, deadlineAt - Date.now()) })) {
			return { settled: true, pendingJobIds: [], completion: Promise.resolve() };
		}
		const pendingJobIds = this.#filterJobs({ ownerId })
			.filter(job => job.status === "running" || job.status === "cancelled")
			.map(job => job.id);
		return { settled: false, pendingJobIds, completion: this.waitForOwnerJobs(ownerId).then(() => {}) };
	}

	async drainDeliveries(options?: { timeoutMs?: number; filter?: AsyncJobFilter }): Promise<boolean> {
		const filter = options?.filter;
		const deadline =
			options?.timeoutMs === undefined ? Number.POSITIVE_INFINITY : Date.now() + Math.max(options.timeoutMs, 0);
		while (this.hasPendingDeliveries(filter)) {
			if (filter) {
				if (!(await this.#deliverNextFiltered(filter, deadline))) return false;
				continue;
			}
			const inFlight = this.#filterPending(this.#inFlightDeliveries);
			if (inFlight.length > 0 && this.#filterPending(this.#deliveries).length === 0) {
				if (!(await this.#waitForDeliveryPromise(inFlight[0]?.promise, deadline))) return false;
				continue;
			}
			this.#ensureDeliveryLoop();
			if (!this.#deliveryLoop) continue;
			if (!(await this.#waitForDeliveryPromise(this.#deliveryLoop, deadline))) return false;
			if (Date.now() >= deadline && this.hasPendingDeliveries(filter)) return false;
		}
		return true;
	}

	async dispose(options?: { timeoutMs?: number }): Promise<boolean> {
		this.#disposed = true;
		this.#clearEvictionTimers();
		this.cancelAll(undefined, ASYNC_JOB_MANAGER_SHUTDOWN_REASON);
		const deadline = Date.now() + Math.max(options?.timeoutMs ?? 3_000, 0);
		const jobsSettled = await this.#waitForDeliveryPromise(
			this.#jobs.size > 0 ? this.waitForAll() : undefined,
			deadline,
		);
		const drained = await this.drainDeliveries({ timeoutMs: Math.max(deadline - Date.now(), 0) });
		this.#clearEvictionTimers();
		// Deliveries are already drained/cancelled, so skip the grace sleep on teardown.
		for (const job of this.#jobs.values()) this.#runRetainedArtifactsCleanup(job, { bypassGrace: true });
		this.#jobs.clear();
		this.#deliveries.length = 0;
		this.#notifyDeliveryQueueChanged();
		this.#inFlightDeliveries.length = 0;
		this.#suppressedDeliveries.clear();
		this.#supersededDeliveries.clear();
		this.#watchedJobs.clear();
		this.#consumedJobResults.clear();
		this.#releasedForegroundJobs.clear();
		this.#usedAutoIds.clear();
		this.#deliverySinks.clear();
		this.widgets?.dispose();
		this.widgets = undefined;
		return jobsSettled && drained;
	}

	#consumeJobResult(jobId: string): boolean {
		const job = this.#jobs.get(jobId);
		if (!job || job.status === "running" || this.#consumedJobResults.has(jobId)) return false;
		if (job.resultText === undefined && job.errorText === undefined) return false;
		this.#consumedJobResults.add(jobId);
		this.#notifyJobsChanged(jobId);
		// Keep rows with a pending/parked delivery until it settles so `#suppressedDeliveries` stays intact.
		if (!this.isDeliveryPending(jobId)) this.#scheduleEviction(jobId, this.#consumedResultEvictionMs);
		return true;
	}

	#discardForegroundJob(jobId: string): void {
		this.#releasedForegroundJobs.delete(jobId);
		this.#evictJob(jobId);
	}

	#claimJobId(request: {
		preferredId?: string;
		slug?: string;
		type: AsyncJobType;
		label: string;
		command?: string;
		foreground?: boolean;
	}): string {
		const preferredId = request.preferredId?.trim();
		const id = preferredId
			? uniqueSuffixId(preferredId, candidate => this.#jobs.has(candidate))
			: uniqueSuffixId(
					sanitizeJobSlug(request.slug) ?? deriveJobSlug(request.type, request.label, request.command),
					candidate => this.#jobs.has(candidate) || this.#usedAutoIds.has(candidate),
				);
		if (!request.foreground) this.#usedAutoIds.add(id);
		this.#suppressedDeliveries.delete(id);
		this.#supersededDeliveries.delete(id);
		this.#consumedJobResults.delete(id);
		this.#releasedForegroundJobs.delete(id);
		return id;
	}

	#runRetainedArtifactsCleanup(job: AsyncJob, options?: { bypassGrace?: boolean }): void {
		const cleanup = job.retainedArtifactsCleanup;
		if (!cleanup) return;
		job.retainedArtifactsCleanup = undefined;
		const jobId = job.id;
		const bypassGrace = options?.bypassGrace === true;
		void this.#waitForJobDeliverySettledBounded(jobId)
			.then(() =>
				!bypassGrace && this.#retainedArtifactsCleanupGraceMs > 0
					? Bun.sleep(this.#retainedArtifactsCleanupGraceMs)
					: undefined,
			)
			.then(cleanup)
			.catch(error => {
				logger.warn("Async job retained artifacts cleanup failed", { jobId, error: errorMessage(error) });
			});
	}

	async #waitForJobDeliverySettledBounded(jobId: string): Promise<void> {
		if (!(await raceDeadline(this.#waitForJobDeliverySettled(jobId), this.#retainedArtifactsCleanupMaxWaitMs))) {
			logger.warn(
				"Async job delivery did not settle before the retained artifacts cleanup bound; running cleanup anyway",
				{ jobId, maxWaitMs: this.#retainedArtifactsCleanupMaxWaitMs },
			);
		}
	}

	async #waitForJobDeliverySettled(jobId: string): Promise<void> {
		for (;;) {
			const inFlight = this.#inFlightDeliveries.find(delivery => delivery.jobId === jobId);
			if (inFlight) {
				await inFlight.promise?.catch(() => {});
				continue;
			}
			const queued = this.#deliveries.find(delivery => delivery.jobId === jobId);
			if (!queued) return;
			this.#ensureDeliveryLoop();
			await this.#waitForDeliveryQueueChange(Math.max(50, queued.nextAttemptAt - Date.now()));
		}
	}

	#evictJob(jobId: string, reason?: EvictedJob["reason"]): boolean {
		clearTimeout(this.#evictionTimers.get(jobId));
		this.#evictionTimers.delete(jobId);
		this.#suppressedDeliveries.delete(jobId);
		this.#supersededDeliveries.delete(jobId);
		this.#watchedJobs.delete(jobId);
		const delivered = this.#consumedJobResults.delete(jobId);
		const job = this.#jobs.get(jobId);
		if (job) this.#runRetainedArtifactsCleanup(job);
		if (job && reason && !job.foreground) {
			this.#evicted.delete(jobId);
			this.#evicted.set(jobId, {
				id: jobId,
				type: job.type,
				label: job.label,
				ownerId: job.ownerId,
				status: job.status,
				endTime: job.endTime,
				evictedAt: Date.now(),
				delivered,
				reason,
			});
			if (this.#evicted.size > EVICTED_JOB_LIMIT) {
				const oldest = this.#evicted.keys().next().value;
				if (oldest !== undefined) this.#evicted.delete(oldest);
			}
		}
		this.widgets?.forget(jobId);
		const removed = this.#jobs.delete(jobId);
		if (removed) this.#notifyJobsChanged(jobId);
		return removed;
	}

	#scheduleEviction(jobId: string, delayMs: number = this.#retentionMs): void {
		if (this.#disposed) return;
		if (this.#retentionMs <= 0) {
			this.#evictJob(jobId, "expired");
			return;
		}
		const delay = Math.max(0, Math.min(this.#retentionMs, delayMs));
		clearTimeout(this.#evictionTimers.get(jobId));
		const timer = setTimeout(() => {
			// Defer eviction while a suppressed job's delivery is parked on a yield queue
			// so its `isStale` check still sees the suppression marker.
			const inFlight = this.#inFlightDeliveries.find(delivery => delivery.jobId === jobId)?.promise;
			if (!inFlight || !this.isDeliverySuppressed(jobId)) {
				this.#evictJob(jobId, "expired");
				return;
			}
			void inFlight.then(() => {
				if (this.#evictionTimers.get(jobId) === timer) this.#evictJob(jobId, "expired");
			});
		}, delay);
		timer.unref();
		this.#evictionTimers.set(jobId, timer);
	}

	#clearEvictionTimers(): void {
		for (const timer of this.#evictionTimers.values()) clearTimeout(timer);
		this.#evictionTimers.clear();
	}

	#filterPending(list: readonly AsyncJobDelivery[], filter?: AsyncJobFilter): AsyncJobDelivery[] {
		return list.filter(
			delivery => (!filter || delivery.ownerId === filter.ownerId) && !this.isDeliverySuppressed(delivery.jobId),
		);
	}

	async #deliverNextFiltered(filter: AsyncJobFilter, deadline: number): Promise<boolean> {
		for (;;) {
			let selected: AsyncJobDelivery | undefined;
			for (const delivery of this.#deliveries) {
				if (delivery.ownerId !== filter.ownerId || this.isDeliverySuppressed(delivery.jobId)) continue;
				if (!selected || delivery.nextAttemptAt < selected.nextAttemptAt) selected = delivery;
			}
			if (!selected) {
				const inFlight = this.#filterPending(this.#inFlightDeliveries, filter);
				return inFlight.length === 0 || this.#waitForDeliveryPromise(inFlight[0]?.promise, deadline);
			}
			const now = Date.now();
			if (selected.nextAttemptAt > now) {
				if (selected.nextAttemptAt > deadline) return false;
				await this.#waitForDeliveryQueueChange(selected.nextAttemptAt - now);
				continue;
			}
			const index = this.#deliveries.indexOf(selected);
			if (index === -1) continue;
			this.#deliveries.splice(index, 1);
			this.#notifyDeliveryQueueChanged();
			if (this.isDeliverySuppressed(selected.jobId)) continue;
			return this.#waitForDeliveryPromise(this.#deliverDelivery(selected), deadline);
		}
	}

	isDeliverySuppressed(jobId: string): boolean {
		return this.#suppressedDeliveries.has(jobId) || this.#watchedJobs.has(jobId);
	}

	isDeliveryPending(jobId: string): boolean {
		return (
			this.#deliveries.some(delivery => delivery.jobId === jobId) ||
			this.#inFlightDeliveries.some(delivery => delivery.jobId === jobId)
		);
	}

	isDeliverySuperseded(jobId: string): boolean {
		return this.#supersededDeliveries.has(jobId);
	}

	#enqueueDelivery(jobId: string, text: string): void {
		if (this.isDeliverySuppressed(jobId)) return;
		const job = this.#jobs.get(jobId);
		this.#queueDelivery({
			jobId,
			text,
			attempt: 0,
			nextAttemptAt: Date.now(),
			ownerId: job?.ownerId,
			jobSnapshot: job
				? {
						type: job.type,
						status: job.status,
						startTime: job.startTime,
						endTime: job.endTime,
						label: job.label,
						intent: job.intent,
						structured: job.structured,
						agentId: job.agentId,
						agentOutputPublished: job.agentOutputPublished,
						latestDetails: job.latestDetails,
					}
				: undefined,
		});
		this.#ensureDeliveryLoop();
	}

	#ensureDeliveryLoop(): void {
		if (this.#deliveryLoop) return;
		this.#deliveryLoop = this.#runDeliveryLoop()
			.catch(error => {
				logger.error("Async job delivery loop crashed", { error: String(error) });
			})
			.finally(() => {
				this.#deliveryLoop = undefined;
				if (this.#deliveries.length > 0) this.#ensureDeliveryLoop();
			});
	}

	async #runDeliveryLoop(): Promise<void> {
		while (this.#deliveries.length > 0) {
			const delivery = this.#deliveries[0];
			if (this.isDeliverySuppressed(delivery.jobId)) {
				this.#deliveries.shift();
				continue;
			}
			const waitMs = delivery.nextAttemptAt - Date.now();
			if (waitMs > 0) {
				await this.#waitForDeliveryQueueChange(waitMs);
				continue;
			}
			if (this.#deliveries[0] !== delivery) continue;
			if (this.isDeliverySuppressed(delivery.jobId)) {
				this.#deliveries.shift();
				continue;
			}
			this.#deliveries.shift();
			void this.#deliverDelivery(delivery);
		}
	}

	#resolveDeliverySink(ownerId: string | undefined): AsyncJobDeliverySink | undefined {
		// Owned deliveries route only to their owner's sink so a dead owner never leaks into another session.
		return ownerId !== undefined ? this.#deliverySinks.get(ownerId) : this.#onJobComplete;
	}

	#deliverDelivery(delivery: AsyncJobDelivery): Promise<void> {
		const sink = this.#resolveDeliverySink(delivery.ownerId);
		if (!sink) {
			logger.warn("Async job delivery dead-lettered: no delivery sink", {
				jobId: delivery.jobId,
				ownerId: delivery.ownerId,
			});
			delivery.promise = Promise.resolve();
			return delivery.promise;
		}
		const promise = (async () => {
			this.#inFlightDeliveries.push(delivery);
			let delivered = false;
			try {
				await sink(
					delivery.jobId,
					delivery.text,
					this.#jobs.get(delivery.jobId) ?? this.#reconstructEvictedJob(delivery),
				);
				delivered = true;
				if (this.#consumedJobResults.has(delivery.jobId) && this.#jobs.has(delivery.jobId)) {
					this.#scheduleEviction(delivery.jobId, this.#consumedResultEvictionMs);
				}
			} catch (error) {
				delivery.attempt += 1;
				delivery.lastError = errorMessage(error);
				delivery.nextAttemptAt = Date.now() + this.#getRetryDelay(delivery.attempt);
				const suppressed = this.isDeliverySuppressed(delivery.jobId);
				const retrying = !suppressed && this.#jobs.has(delivery.jobId);
				if (retrying) this.#queueDelivery(delivery);
				if (suppressed && delivery.lastError === STALE_ASYNC_RESULT_ERROR) {
					logger.debug("Async job completion delivery superseded", {
						jobId: delivery.jobId,
						error: delivery.lastError,
					});
				} else {
					logger.warn("Async job completion delivery failed", {
						jobId: delivery.jobId,
						attempt: delivery.attempt,
						nextRetryAt: retrying ? delivery.nextAttemptAt : undefined,
						error: delivery.lastError,
					});
				}
			} finally {
				const index = this.#inFlightDeliveries.indexOf(delivery);
				if (index !== -1) this.#inFlightDeliveries.splice(index, 1);
				if (this.#deliveries.length > 0) this.#ensureDeliveryLoop();
			}
			if (delivered && !this.#consumedJobResults.has(delivery.jobId)) {
				this.#consumeJobResult(delivery.jobId);
			}
		})();
		delivery.promise = promise;
		return promise;
	}

	#reconstructEvictedJob(delivery: AsyncJobDelivery): AsyncJob | undefined {
		const snapshot = delivery.jobSnapshot;
		if (!snapshot) return undefined;
		return {
			id: delivery.jobId,
			type: snapshot.type,
			status: snapshot.status,
			startTime: snapshot.startTime,
			endTime: snapshot.endTime,
			label: snapshot.label,
			intent: snapshot.intent,
			abortController: new AbortController(),
			promise: Promise.resolve(),
			resultText: delivery.text,
			structured: snapshot.structured,
			agentId: snapshot.agentId,
			agentOutputPublished: snapshot.agentOutputPublished,
			latestDetails: snapshot.latestDetails,
		};
	}

	#queueDelivery(delivery: AsyncJobDelivery): void {
		const index = this.#deliveries.findIndex(candidate => candidate.nextAttemptAt > delivery.nextAttemptAt);
		if (index === -1) this.#deliveries.push(delivery);
		else this.#deliveries.splice(index, 0, delivery);
		this.#notifyDeliveryQueueChanged();
	}

	async #waitForDeliveryQueueChange(delayMs: number): Promise<void> {
		// Direct race (no extra .then()/async hop) keeps delivery wakeup ahead of same-turn eviction.
		const timerElapsed = Promise.withResolvers<void>();
		const timer = setTimeout(timerElapsed.resolve, delayMs);
		timer.unref();
		try {
			await Promise.race([timerElapsed.promise, this.#deliveryQueueChanged.promise]);
		} finally {
			clearTimeout(timer);
		}
	}

	#notifyDeliveryQueueChanged(): void {
		this.#deliveryQueueChanged.resolve();
		this.#deliveryQueueChanged = Promise.withResolvers<void>();
	}

	async #waitForDeliveryPromise(promise: Promise<void> | undefined, deadline: number): Promise<boolean> {
		if (!promise) return true;
		if (deadline === Number.POSITIVE_INFINITY) {
			await promise;
			return true;
		}
		const remainingMs = deadline - Date.now();
		return remainingMs > 0 && raceDeadline(promise, remainingMs);
	}

	#getRetryDelay(attempt: number): number {
		const backoffMs = DELIVERY_RETRY_BASE_MS * 2 ** Math.min(Math.max(attempt - 1, 0), 8);
		return Math.min(DELIVERY_RETRY_MAX_MS, backoffMs + Math.floor(Math.random() * DELIVERY_RETRY_JITTER_MS));
	}
}
