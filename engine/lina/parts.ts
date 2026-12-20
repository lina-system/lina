import type { AssistantMessage } from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";
import { extractRetryHint, prompt, sleepLong } from "@lina-agent-runtime/utils";
import type { SingleResult, TaskSize } from "../packages/coding-agent/src/task/task-details";
import { type HostedParts, type PartPlan, PartRefused, type PartSpot } from "../packages/coding-agent/src/task/types";
import { failureKind, recordedKind } from "./failure";
import type { AgentRoute, EngineFrame, RetryReason, SubagentLimits } from "./frames";
import againBrief from "./part-again.md" with { type: "text" };
import refused from "./part-refused.md" with { type: "text" };

interface Part {
	agent: string;
	task: string;
	output: string;
	model: string;
	closed?: "declined" | "limited";
	/** Present once the part's one rerun is taken; `output` is set when that rerun ends. */
	rerun?: { output?: string };
}

interface Run {
	agent: string;
	task: string;
	model: string;
	/** The id the run's frames carry. A run that starts over on the fallback keeps the id of its first subagent. */
	frameId?: string;
	rerunOf?: { part: Part; reason: RetryReason };
	/** What the run's subagents start with: a retry on the same model starts the same way. */
	plan: PartPlan | undefined;
	startedOver: boolean;
	/** Tries again on the first model after a transient failure. */
	tries: number;
	/** When the part first started, on the tracker's clock: every try and the fallback share one budget from here. */
	startedAt: number;
	tokens: number;
	/** The declared long commands that still run, by call, each with its deadline on the tracker's clock. */
	commands: Map<string, number>;
	answers: number;
	/** How the subagent's first request failed, while it had produced nothing. */
	failure?: Failure;
	closed?: Part["closed"];
}

/** How a part's failed request is met (lina#166): each kind has one action. */
export type Failure = { kind: "not_served" } | { kind: "transient"; wait?: number } | { kind: "final" };

const TRIES = 2;
const MOST_WAIT_MS = 60_000;
const FIRST_WAIT_MS = 500;
const LAST_WAIT_MS = 8_000;

/**
 * The action a part's failed request is met with: only a model not served or a transient failure moves the part.
 * Whether the model is served is the gateway's own answer, which the core's relay passes on beside the `502` it
 * gives for it (lina#1421); every other kind keeps the relay's answer.
 */
export function sortFailure(message: AssistantMessage): Failure {
	const wait = extractRetryHint(undefined, message.errorMessage);
	if (recordedKind(message, wait) === "not_served") return { kind: "not_served" };
	switch (failureKind(message, wait)) {
		case "transient":
			return { kind: "transient", wait };
		default:
			return { kind: "final" };
	}
}

/** The time budget of a part, which the engine's `task.maxRuntimeMs` sets (0: none), and the clock and the wait it is read on. */
export interface PartTime {
	budget: number;
	now?: () => number;
	sleep?: (ms: number, signal?: AbortSignal) => Promise<void>;
}

/** The wait before try `n` (1 or 2) when the provider named none: 0.5 s doubling to 8 s, jittered down to half. */
function backoff(n: number): number {
	const most = Math.min(LAST_WAIT_MS, FIRST_WAIT_MS * 2 ** (n - 1));
	return most / 2 + (Math.random() * most) / 2;
}

export class Parts implements HostedParts {
	readonly #routes: ReadonlyMap<string, AgentRoute>;
	readonly #own: string;
	readonly #sizes: SubagentLimits["models"];
	readonly #selector: (model: string) => string;
	readonly #send: ((frame: EngineFrame) => void) | undefined;
	readonly #runsBySpot = new Map<string, Run>();
	readonly #runsBySubagent = new Map<string, Run>();
	/** A part by the id of its first run and, once it ran again, by the id of the rerun too. */
	readonly #partsByRunId = new Map<string, Part>();
	readonly #budget: number;
	readonly #now: () => number;
	readonly #sleep: (ms: number, signal?: AbortSignal) => Promise<void>;

	constructor(
		routes: ReadonlyMap<string, AgentRoute>,
		own: string,
		sizes: SubagentLimits["models"],
		selector: (model: string) => string,
		send?: (frame: EngineFrame) => void,
		time: PartTime = { budget: 0 },
	) {
		this.#budget = time.budget;
		this.#now = time.now ?? (() => performance.now());
		this.#sleep = time.sleep ?? sleepLong;
		this.#routes = routes;
		this.#own = own;
		this.#sizes = sizes;
		this.#selector = selector;
		this.#send = send;
	}

	plan(item: { agent?: string; task: string; again?: string; size?: TaskSize }, spot: PartSpot): PartPlan | undefined {
		const key = `${spot.call}:${spot.index}`;
		const fresh = { startedOver: false, tries: 0, tokens: 0, commands: new Map<string, number>(), answers: 0, startedAt: this.#now() };
		if (item.again === undefined) {
			const agent = item.agent ?? "";
			const route = this.#routes.get(agent);
			const model = route?.model ?? (item.size && this.#sizes?.[item.size]?.model) ?? this.#own;
			const plan = route ? { model: this.#selector(model) } : undefined;
			this.#runsBySpot.set(key, { agent, task: item.task, model, plan, ...fresh });
			return plan;
		}
		const part = this.#partsByRunId.get(item.again);
		const refuse = (why: Record<string, unknown>) => new PartRefused(prompt.render(refused, why).trim());
		if (part === undefined) throw refuse({ unknown: true });
		if (part.closed) throw refuse({ [part.closed]: true, first: part.output });
		if (part.rerun)
			throw refuse(
				part.rerun.output === undefined
					? { running: true }
					: { twice: true, first: part.output, second: part.rerun.output },
			);
		part.rerun = {};
		const reason: RetryReason = /^confidence:\s*low\b/im.test(part.output) ? "low_confidence" : "check_failed";
		const plan = {
			agent: part.agent,
			model: this.#selector(this.#own),
			assignment: prompt.render(againBrief, { task: part.task, result: part.output, wrong: item.task }).trim(),
		};
		this.#runsBySpot.set(key, {
			agent: part.agent,
			task: part.task,
			model: this.#own,
			plan,
			rerunOf: { part, reason },
			...fresh,
		});
		return plan;
	}

	started(id: string, spot: PartSpot): void {
		const run = this.#runsBySpot.get(`${spot.call}:${spot.index}`);
		if (run === undefined) return;
		this.#runsBySubagent.set(id, run);
		run.answers = 0;
		run.commands.clear();
		run.failure = undefined;
		run.closed = undefined;
		if (run.frameId !== undefined) return;
		run.frameId = id;
		if (run.rerunOf)
			this.#send?.({ type: "retry", id, from: run.rerunOf.part.model, to: run.model, reason: run.rerunOf.reason });
		this.#send?.({ type: "subagent", id, agent: run.agent, state: "start", model: run.model, tokens: 0 });
	}

	answered(id: string, message: AssistantMessage): void {
		const run = this.#runsBySubagent.get(id);
		if (run === undefined) return;
		run.answers++;
		run.tokens += message.usage.input + message.usage.output;
		const failed = message.stopReason === "error";
		const flagged = (flag: AIError.Flag) => AIError.is(message.errorId, flag);
		if (
			message.stopDetails?.type === "refusal" ||
			message.stopDetails?.type === "sensitive" ||
			flagged(AIError.Flag.ContentBlocked) ||
			flagged(AIError.Flag.AccountPolicy)
		) {
			run.closed = "declined";
		} else if (message.errorStatus === 429 || flagged(AIError.Flag.UsageLimit)) {
			run.closed = "limited";
		}
		run.failure =
			failed && run.closed !== "declined" && run.answers === 1 && message.content.length === 0
				? sortFailure(message)
				: undefined;
		if (!failed) this.progressed(id);
	}

	/**
	 * The part's own progress (lina#1660): an answer, or the tool `call` finished. The core reads each part's quiet time
	 * from these, apart from its siblings', and `until` tells it how long the part may stay quiet: to the end of its budget,
	 * or without one to the last deadline of the commands it declared that still run.
	 */
	progressed(id: string, call?: string): void {
		const run = this.#runsBySubagent.get(id);
		if (run?.frameId === undefined) return;
		if (call !== undefined) run.commands.delete(call);
		const left = this.#budget > 0 ? this.#left(run) : Math.max(0, ...run.commands.values()) - this.#now();
		this.#send?.({
			type: "subagent_progress",
			id: run.frameId,
			tokens: run.tokens,
			...(left > 0 && { until: Math.ceil((Date.now() + left) / 1000) }),
		});
	}

	/** The part declared the shell command `call` a long one, which the tool limit ends after `seconds`. */
	declared(id: string, call: string, seconds: number): void {
		this.#runsBySubagent.get(id)?.commands.set(call, this.#now() + seconds * 1000);
		this.progressed(id);
	}

	async settled(result: SingleResult | undefined, spot: PartSpot, signal?: AbortSignal): Promise<PartPlan | undefined> {
		const key = `${spot.call}:${spot.index}`,
			run = this.#runsBySpot.get(key);
		if (run === undefined) return undefined;
		const rerun = run.rerunOf?.part;
		if (result === undefined) {
			this.#runsBySpot.delete(key);
			if (run.frameId === undefined) {
				if (rerun) delete rerun.rerun;
				return undefined;
			}
			this.#runsBySubagent.delete(run.frameId);
			this.#send?.({
				type: "subagent",
				id: run.frameId,
				agent: run.agent,
				state: "failed",
				model: run.model,
				tokens: run.tokens,
			});
			if (rerun?.rerun) rerun.rerun.output ??= "";
			return undefined;
		}
		this.#runsBySubagent.delete(result.id);
		const frameId = run.frameId ?? result.id,
			fallback = rerun ? undefined : this.#routes.get(run.agent)?.fallback,
			failure = result.aborted ? undefined : run.failure;
		const again =
			failure?.kind === "transient" &&
			!run.startedOver &&
			run.tries < TRIES &&
			(failure.wait === undefined || failure.wait <= MOST_WAIT_MS);
		const move = !again && failure !== undefined && failure.kind !== "final" && !run.startedOver && fallback !== undefined;
		if (again || move) {
			const wait = again ? (failure.wait ?? backoff(run.tries + 1)) : 0;
			if (wait < this.#left(run)) {
				if (wait > 0) await this.#sleep(wait, signal);
				const left = this.#left(run);
				if (left > 0) {
					const limit = Number.isFinite(left) ? { maxRuntimeMs: Math.ceil(left) } : {};
					if (again) {
						run.tries++;
						return { ...run.plan, ...limit };
					}
					this.#send?.({ type: "retry", id: frameId, from: run.model, to: fallback!, reason: "unavailable" });
					run.startedOver = true;
					run.model = fallback!;
					run.plan = { model: this.#selector(fallback!) };
					return { ...run.plan, ...limit };
				}
			}
		}
		this.#runsBySpot.delete(key);
		const ended = result.exitCode === 0 && !result.aborted;
		this.#send?.({
			type: "subagent",
			id: frameId,
			agent: run.agent,
			state: ended ? "end" : "failed",
			model: run.model,
			tokens: run.tokens,
		});
		if (rerun?.rerun) {
			rerun.rerun.output = result.output;
			this.#partsByRunId.set(result.id, rerun);
		} else if (ended || run.closed) {
			this.#partsByRunId.set(result.id, {
				agent: run.agent,
				task: run.task,
				output: result.output,
				model: run.model,
				closed: run.closed,
			});
		}
		return undefined;
	}

	/** What is left of the part's budget: unbounded when the engine sets none. */
	#left(run: Run): number {
		return this.#budget > 0 ? this.#budget - (this.#now() - run.startedAt) : Number.POSITIVE_INFINITY;
	}
}
