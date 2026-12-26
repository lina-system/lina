/**
 * Lifecycle control for async background jobs (bash scripts,
 * subagents) owned by the calling agent: wait/cancel/snapshot plus the
 * running-agents roster for activity with no job entry.
 */

import type { AgentToolResult } from "@lina-agent-runtime/agent-core";
import { formatDuration, formatNumber } from "@lina-agent-runtime/utils";
import { renderStructuredJson, structuredStatusLabel, taskAgentHandles } from "../session/async-job-delivery";
import { AGENT_KILL_LABEL, type InterruptReason } from "../session/messages";
import type { StructuredSubagentOutput } from "../task/task-details";
import { parseConfiguredThinkingLevel } from "../thinking/levels";
import type { ToolSession } from "../tools";
import {
	type AgentActivitySnapshot,
	type CancelOutcome,
	type CoordinationDetails,
	isWaitingPollDetails,
	type JobSnapshot,
} from "../tools/details/wait";
import {
	type AsyncJob,
	type AsyncJobDetails,
	type AsyncJobManagerApi,
	type AsyncJobType,
	agentProgress,
	type EvictedJob,
} from "./job-manager";

const trimmedString = (value: unknown): string | undefined =>
	typeof value === "string" ? value.trim() || undefined : undefined;

const finiteNumber = (value: unknown): number | undefined =>
	typeof value === "number" && Number.isFinite(value) ? value : undefined;

/**
 * Resolve job ids visible to `ownerId`, dropping missing or foreign-owned jobs.
 * An unowned caller (`ownerId` undefined) sees only unowned jobs.
 */
export function visibleJobs(manager: AsyncJobManagerApi, ids: string[], ownerId: string | undefined): AsyncJob[] {
	const out: AsyncJob[] = [];
	for (const id of ids) {
		const job = manager.getJob(id);
		if (job && job.ownerId === ownerId) out.push(job);
	}
	return out;
}

/** Settled jobs owned by `ownerId` whose completion has not been consumed or suppressed. */
export function undeliveredJobs(manager: AsyncJobManagerApi, ownerId: string | undefined): AsyncJob[] {
	return manager
		.getAllJobs({ ownerId })
		.filter(
			job =>
				(job.status === "completed" || job.status === "failed") &&
				!manager.isJobResultConsumed(job.id) &&
				!manager.isDeliverySuppressed(job.id),
		);
}

/**
 * Running subagents not covered by one of the caller's running jobs (e.g.
 * woken via peer messaging or owned by another agent). Uses claimed `status`
 * rather than session-corroborated `isRunning` so stale registrations stay
 * visible to cancel (#8634).
 */
export function runningAgentsOutsideJobs(session: ToolSession): AgentActivitySnapshot[] {
	const registry = session.agentRegistry;
	if (!registry) return [];
	const selfId = session.getAgentId?.() ?? undefined;
	// Cover only RUNNING jobs so a settled job in retention cannot hide a re-woken agent.
	const covered = new Set<string>();
	for (const job of session.asyncJobManager?.getRunningJobs({ ownerId: selfId }) ?? []) {
		covered.add(job.id);
		if (job.agentId) covered.add(job.agentId);
	}
	const now = Date.now();
	const staleAccepted = new Set(registry.staleAcceptedRuns().map(ref => ref.id));
	const out: AgentActivitySnapshot[] = [];
	for (const ref of registry.list()) {
		if (ref.kind !== "sub" || ref.status !== "running" || ref.id === selfId || covered.has(ref.id)) continue;
		const acceptedAt = staleAccepted.has(ref.id) ? ref.lifecycle?.acceptedAt : undefined;
		out.push({
			id: ref.id,
			...(ref.parentId ? { parentId: ref.parentId } : {}),
			...(ref.activity ? { activity: ref.activity } : {}),
			ageMs: Math.max(0, now - ref.createdAt),
			live: registry.isRunning(ref),
			...(acceptedAt !== undefined ? { acceptedAt } : {}),
		});
	}
	return out;
}

/** Suffix flagging a claimed-running agent with no turn in flight; empty for a live one. */
export function agentStaleNote(agent: AgentActivitySnapshot): string {
	if (agent.live) return "";
	return agent.acceptedAt !== undefined
		? ` — final result accepted ${formatDuration(Math.max(0, Date.now() - agent.acceptedAt))} ago but still running; clear it with \`write proc://${agent.id}/kill\``
		: " — no turn in flight (stale registration?)";
}

function describeAgents(agents: AgentActivitySnapshot[]): string[] {
	const lines = [`## Running Agents (${agents.length}) — not job-backed\n`];
	for (const agent of agents) {
		const parent = agent.parentId ? ` (spawned by \`${agent.parentId}\`)` : "";
		const activity = agent.activity ? ` — ${agent.activity}` : "";
		lines.push(`- \`${agent.id}\`${parent} — up ${formatDuration(agent.ageMs)}${activity}${agentStaleNote(agent)}`);
	}
	lines.push(
		"",
		"These agents have no job entry; message them via `write agent://<id>`, transcripts at `history://<id>`.",
	);
	if (agents.some(agent => !agent.live)) {
		lines.push(
			"An agent with no turn in flight cannot answer a message and never satisfies `wait`; clear it with `write proc://<id>/kill`.",
		);
	}
	return lines;
}

interface TrackedJobLike {
	id: string;
	type: AsyncJobType;
	status: string;
	label: string;
	intent?: string;
	startTime: number;
	endTime?: number;
	latestDetails?: AsyncJobDetails;
	resultText?: string;
	errorText?: string;
	structured?: StructuredSubagentOutput;
	agentOutputPublished?: boolean;
}

export function snapshotJobs(session: ToolSession, jobs: TrackedJobLike[], live = false): JobSnapshot[] {
	const now = Date.now();
	const manager = session.asyncJobManager;
	return jobs.map(j => {
		const current = manager?.getJob(j.id);
		const latest = current ?? j;
		const resultConsumed = manager?.isJobResultConsumed(latest.id) === true;
		const exitCode = typeof latest.latestDetails?.exitCode === "number" ? latest.latestDetails.exitCode : undefined;
		const agentUrlId = latest.type === "task" ? (current?.agentId ?? latest.id) : undefined;
		// A collided job id is suffixed (`Foo-2`) while its agent id stays `Foo`.
		const progress = agentUrlId !== undefined ? agentProgress(latest.latestDetails, agentUrlId) : undefined;
		const resolvedModel = trimmedString(progress?.resolvedModel);
		const resolvedModelIdentity = trimmedString(progress?.resolvedModelIdentity);
		const resolvedThinkingLevel =
			typeof progress?.resolvedThinkingLevel === "string"
				? parseConfiguredThinkingLevel(progress.resolvedThinkingLevel)
				: undefined;
		const completionPercent = finiteNumber(progress?.completionPercent);
		const stage = trimmedString(progress?.stage);
		const requests = finiteNumber(progress?.requests);
		const cost = finiteNumber(progress?.cost);
		const contextTokens = finiteNumber(progress?.contextTokens);
		const contextWindow = finiteNumber(progress?.contextWindow);
		const running = latest.status === "running";
		const widget = current ? manager?.widgets?.view(current) : undefined;
		return {
			id: latest.id,
			type: latest.type,
			status: latest.status as JobSnapshot["status"],
			label: latest.label,
			...(latest.intent ? { intent: latest.intent } : {}),
			durationMs: Math.max(0, (latest.endTime ?? now) - latest.startTime),
			...(live && running ? { startedAtMs: latest.startTime } : {}),
			...(latest.endTime !== undefined ? { settledAtMs: latest.endTime } : {}),
			...(exitCode !== undefined ? { exitCode } : {}),
			...(resolvedModel ? { resolvedModel } : {}),
			...(resolvedModelIdentity ? { resolvedModelIdentity } : {}),
			...(resolvedThinkingLevel !== undefined ? { resolvedThinkingLevel } : {}),
			...(progress?.advisor === true ? { advisor: true } : {}),
			...(completionPercent !== undefined && running ? { completionPercent } : {}),
			...(stage ? { stage } : {}),
			...(requests !== undefined && running ? { requests } : {}),
			...(cost !== undefined && running ? { cost } : {}),
			...(contextTokens !== undefined && running ? { contextTokens } : {}),
			...(contextWindow !== undefined && running ? { contextWindow } : {}),
			...(widget ? { widget } : {}),
			...(!resultConsumed && latest.resultText ? { resultText: latest.resultText } : {}),
			...(!resultConsumed && latest.errorText ? { errorText: latest.errorText } : {}),
			...(!resultConsumed && latest.latestDetails?.meta ? { meta: latest.latestDetails.meta } : {}),
			...(!resultConsumed && latest.structured ? { structured: latest.structured } : {}),
			...(agentUrlId !== undefined ? { agentUrlId } : {}),
			...(latest.agentOutputPublished !== undefined ? { agentOutputPublished: latest.agentOutputPublished } : {}),
		};
	});
}

/** Progress suffix for a running task row; returns `""` when no progress fields are set. */
export function runningTaskProgressSuffix(job: JobSnapshot, options: { duration: boolean }): string {
	if (job.type !== "task" || job.status !== "running") return "";
	const parts: string[] = [];
	if (job.requests !== undefined && job.requests > 0) parts.push(`${job.requests} req`);
	if (job.cost !== undefined && job.cost > 0) parts.push(job.cost < 0.005 ? "<$0.01" : `$${job.cost.toFixed(2)}`);
	if (job.contextTokens !== undefined && job.contextTokens > 0) {
		parts.push(
			job.contextWindow !== undefined && job.contextWindow > 0
				? `ctx ${formatNumber(job.contextTokens)}/${formatNumber(job.contextWindow)}`
				: `ctx ${formatNumber(job.contextTokens)}`,
		);
	}
	if (job.completionPercent !== undefined) parts.push(`~${job.completionPercent}%`);
	if (job.stage) parts.push(`stage: ${job.stage.replace(/\s+/g, " ")}`);
	if (parts.length === 0) return "";
	if (options.duration) parts.unshift(formatDuration(job.durationMs));
	return ` — ${parts.join(" · ")}`;
}

/** Ids of `ownerId`'s jobs that have already settled — a call's entry state. */
export function settledJobIds(manager: AsyncJobManagerApi, ownerId: string | undefined): Set<string> {
	return new Set(
		manager
			.getAllJobs({ ownerId })
			.filter(job => job.status !== "running")
			.map(job => job.id),
	);
}

/** Inputs that let a snapshot describe how a settled result reached its owner. */
export interface JobResultOptions {
	/** Ids already settled when this call started; membership avoids same-ms clock ambiguity (#16052). */
	settledAtEntry?: ReadonlySet<string>;
	/** Epoch ms when this call started, for reporting how long before the call a late result settled. */
	startedAtMs?: number;
}

function describeDelivery(
	job: JobSnapshot,
	op: "wait" | "cancel" | "jobs",
	options: JobResultOptions,
	alreadyConsumed: boolean,
	deliverySuperseded: boolean,
	watchedByWait: boolean,
): string {
	if (alreadyConsumed) return "Delivery: already delivered or recovered.";
	if (options.settledAtEntry === undefined) {
		if (watchedByWait) return "Delivery: delivered directly to wait.";
	} else if (!options.settledAtEntry.has(job.id)) {
		return `Delivery: delivered by ${op === "wait" ? "this wait" : "this call"} — ${
			op === "wait" ? "it finished while you were waiting" : "it finished as the call ran"
		}.`;
	}
	const age =
		job.settledAtMs !== undefined && options.startedAtMs !== undefined && options.startedAtMs > job.settledAtMs
			? formatDuration(options.startedAtMs - job.settledAtMs)
			: undefined;
	if (deliverySuperseded) {
		const before = age === undefined ? "" : ` (it finished ${age} before this call)`;
		return `Delivery: handed over by this snapshot${before} — this snapshot superseded its queued completion push.`;
	}
	return `Delivery: not auto-delivered; recovered by this snapshot${
		age === undefined ? "" : ` — it had already finished ${age} before this call`
	}.`;
}

export function buildJobResult(
	session: ToolSession,
	manager: AsyncJobManagerApi,
	op: "wait" | "cancel",
	jobs: TrackedJobLike[],
	cancelOutcomes: CancelOutcome[],
	agents: AgentActivitySnapshot[] = [],
	options: JobResultOptions = {},
): AgentToolResult<CoordinationDetails> {
	// Deduplicate by id (cancelled jobs may also appear in the watched set).
	const seen = new Set<string>();
	const uniqueJobs = jobs.filter(j => (seen.has(j.id) ? false : (seen.add(j.id), true)));
	const jobResults = snapshotJobs(session, uniqueJobs);
	const alreadyConsumed = new Set(jobResults.filter(j => manager.isJobResultConsumed(j.id)).map(j => j.id));
	const watchedByWait = new Set(
		op === "wait"
			? jobResults.filter(j => !alreadyConsumed.has(j.id) && manager.isDeliverySuppressed(j.id)).map(j => j.id)
			: [],
	);
	manager.consumeJobResults(jobResults.filter(j => j.status !== "running").map(j => j.id));
	// Read AFTER `consumeJobResults`: that call is what supersedes a queued push (#16135 review).
	const deliverySuperseded = new Set(jobResults.filter(j => manager.isDeliverySuperseded(j.id)).map(j => j.id));

	const completed = jobResults.filter(j => j.status !== "running");
	const running = jobResults.filter(j => j.status === "running");
	const lines: string[] = [];

	if (cancelOutcomes.length > 0) {
		lines.push(`## Cancelled (${cancelOutcomes.length})\n`);
		for (const o of cancelOutcomes) lines.push(`- ${o.message}`);
		lines.push("");
	}
	if (completed.length > 0) {
		lines.push(`## Completed (${completed.length})\n`);
		for (const j of completed) {
			lines.push(`### ${j.id} [${j.type}] — ${j.status}`);
			if (j.intent) lines.push(`Intent: ${j.intent}`);
			lines.push(`Label: ${j.label}`);
			const handles = taskAgentHandles(j.id, j, j.agentUrlId);
			if (handles) {
				lines.push(
					handles === "agent"
						? `Agent: agent://${j.agentUrlId}, history://${j.agentUrlId}`
						: `Agent: history://${j.agentUrlId}`,
				);
			}
			if (j.status !== "cancelled") {
				lines.push(
					describeDelivery(
						j,
						op,
						options,
						alreadyConsumed.has(j.id),
						deliverySuperseded.has(j.id),
						watchedByWait.has(j.id),
					),
				);
			}
			if (j.resultText) lines.push("```", j.resultText, "```");
			if (j.errorText) lines.push(`Error: ${j.errorText}`);
			if (j.structured) {
				let header = `Structured output: ${structuredStatusLabel(j.structured.status)}`;
				if (j.structured.error) header += `: ${j.structured.error}`;
				// Valid results point to `agent://<id>` rather than inlining duplicate JSON (PR #10625 review).
				if (Object.hasOwn(j.structured, "data"))
					header += `; full payload at agent://${j.agentUrlId}, fields via agent://${j.agentUrlId}/<field>`;
				lines.push(header);
				if (j.structured.status !== "valid") {
					const block = renderStructuredJson(j.structured);
					if (block) lines.push("```json", block, "```");
				}
			}
			lines.push("");
		}
	}
	if (running.length > 0) {
		lines.push(`## Still Running (${running.length})\n`);
		for (const j of running) {
			const intent = j.intent ? `${j.intent} — ` : "";
			lines.push(
				`- \`${j.id}\` [${j.type}] — ${intent}${j.label}${runningTaskProgressSuffix(j, { duration: true })}`,
			);
		}
	}
	if (agents.length > 0) {
		if (lines.length > 0) lines.push("");
		lines.push(...describeAgents(agents));
	}
	if (lines.length === 0) lines.push("No background jobs.");

	const details: CoordinationDetails = {
		op,
		meta: { source: { type: "report", value: "background jobs snapshot" } },
		jobs: jobResults,
		...(cancelOutcomes.length ? { cancelled: cancelOutcomes.map(({ id, status }) => ({ id, status })) } : {}),
		...(agents.length ? { agents } : {}),
	};
	return {
		content: [{ type: "text", text: lines.join("\n").trimEnd() }],
		details,
		...(isWaitingPollDetails(details) ? { useless: true } : {}),
	};
}

/** `cancel`: kill the named jobs; returns immediately with outcomes + snapshots. */
export async function executeCancel(
	session: ToolSession,
	manager: AsyncJobManagerApi,
	ownerId: string | undefined,
	ids: string[],
	options: { startedAtMs?: number; settledAtEntry?: ReadonlySet<string> } = {},
): Promise<AgentToolResult<CoordinationDetails>> {
	const callStartedAt = options.startedAtMs ?? Date.now();
	const settledAtEntry = options.settledAtEntry ?? settledJobIds(manager, ownerId);
	const cancelOutcomes: CancelOutcome[] = [];
	for (const id of ids) {
		const existing = manager.getJob(id);
		if (!existing || existing.ownerId !== ownerId) {
			cancelOutcomes.push(await cancelAgentRegistration(session, ownerId, id, AGENT_KILL_LABEL));
			continue;
		}
		if (existing.status !== "running") {
			// The agent registration behind a settled row may still outlive it as an idle/parked zombie.
			const regOutcome = await cancelAgentRegistration(session, ownerId, id, AGENT_KILL_LABEL);
			cancelOutcomes.push(
				regOutcome.status === "cancelled"
					? regOutcome
					: { id, status: "already_completed", message: `Background job ${id} is already ${existing.status}.` },
			);
			continue;
		}
		// Kill the agent before aborting its job so queued messages cannot restart it.
		const runAgent = agentRunOf(existing);
		const agentKill = runAgent
			? await cancelAgentRegistration(session, ownerId, runAgent, AGENT_KILL_LABEL)
			: undefined;
		cancelOutcomes.push(
			manager.cancel(id, { ownerId })
				? {
						id,
						status: "cancelled",
						message:
							agentKill?.status === "cancelled"
								? `Cancelled background job ${id}. ${agentKill.message}`
								: `Cancelled background job ${id}.`,
					}
				: { id, status: "already_completed", message: `Background job ${id} is already completed.` },
		);
	}
	return buildJobResult(session, manager, "cancel", visibleJobs(manager, ids, ownerId), cancelOutcomes, [], {
		startedAtMs: callStartedAt,
		settledAtEntry,
	});
}

/** One-line summary of an evicted job's outcome and why its row is gone. */
export function describeEvictedJob(record: EvictedJob, now: number = Date.now()): string {
	const settled = record.endTime === undefined ? "" : ` ${formatDuration(Math.max(0, now - record.endTime))} ago`;
	const result = record.delivered
		? "its result reached you then (a follow-up message or a wait result)"
		: record.reason === "cleared"
			? "its undelivered result was dropped"
			: "its result was never read";
	const gone =
		record.reason === "cleared"
			? "its row was cleared when your session was reset, replaced, or switched"
			: "its row has since expired";
	return `${record.id} [${record.type}] ${record.status}${settled} — ${record.label.replace(/\s+/g, " ")}; ${result}; ${gone}.`;
}

/** The agent whose run `job` is (matching exact id or `-N` collision suffix); undefined for pool batches. */
export function agentRunOf(job: AsyncJob): string | undefined {
	const agentId = job.agentId;
	if (job.type !== "task" || !agentId) return undefined;
	if (job.id === agentId) return agentId;
	return job.id.startsWith(`${agentId}-`) && /^\d+$/.test(job.id.slice(agentId.length + 1)) ? agentId : undefined;
}

/** What killing an agent registration reaches: the registry it lives in and the lifecycle that releases it. */
export type AgentKillScope = Pick<ToolSession, "agentRegistry" | "agentLifecycle">;

/**
 * Abort and tombstone a subagent owned by `ownerId`, keeping its transcript at
 * `history://<id>`. Scope blocks self-kills, cross-agent kills, and Main/advisor targets.
 */
export async function cancelAgentRegistration(
	session: AgentKillScope,
	ownerId: string | undefined,
	id: string,
	reason: InterruptReason,
): Promise<CancelOutcome> {
	const registry = session.agentRegistry;
	const ref = registry?.get(id);
	if (ref?.kind !== "sub") {
		return { id, status: "not_found", message: `Background job not found: ${id}` };
	}
	if (id === ownerId) {
		return { id, status: "not_found", message: `Cannot cancel yourself (${id}).` };
	}
	if (ref.parentId !== ownerId) {
		return { id, status: "not_found", message: `Agent ${id} was not spawned by you and cannot be cancelled.` };
	}
	const lifecycle = session.agentLifecycle?.();
	try {
		if (ref.status === "running" && ref.session) await ref.session.abort({ reason });
		if (lifecycle) await lifecycle.release(id, undefined, { tombstone: true });
		else {
			await ref.session?.dispose();
			registry?.unregister(id);
		}
	} catch (error) {
		return {
			id,
			status: "already_completed",
			message: `Agent ${id} could not be fully cancelled: ${error instanceof Error ? error.message : String(error)}.`,
		};
	}
	return { id, status: "cancelled", message: `Killed agent ${id}; its transcript stays at history://${id}.` };
}
