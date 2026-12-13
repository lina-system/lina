import type { AssistantMessage } from "@lina-engine/ai";
import * as AIError from "@lina-engine/ai/error";
import { prompt } from "@lina-engine/utils";
import type { SingleResult, TaskSize } from "../packages/coding-agent/src/task/task-details";
import { type HostedParts, type PartPlan, PartRefused, type PartSpot } from "../packages/coding-agent/src/task/types";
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
	startedOver: boolean;
	tokens: number;
	answers: number;
	firstAnswerNotServed: boolean;
	closed?: Part["closed"];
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

	constructor(
		routes: ReadonlyMap<string, AgentRoute>,
		own: string,
		sizes: SubagentLimits["models"],
		selector: (model: string) => string,
		send?: (frame: EngineFrame) => void,
	) {
		this.#routes = routes;
		this.#own = own;
		this.#sizes = sizes;
		this.#selector = selector;
		this.#send = send;
	}

	plan(item: { agent?: string; task: string; again?: string; size?: TaskSize }, spot: PartSpot): PartPlan | undefined {
		const key = `${spot.call}:${spot.index}`;
		const fresh = { startedOver: false, tokens: 0, answers: 0, firstAnswerNotServed: false };
		if (item.again === undefined) {
			const agent = item.agent ?? "";
			const route = this.#routes.get(agent);
			const model = route?.model ?? (item.size && this.#sizes?.[item.size]?.model) ?? this.#own;
			this.#runsBySpot.set(key, { agent, task: item.task, model, ...fresh });
			return route ? { model: this.#selector(model) } : undefined;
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
		this.#runsBySpot.set(key, {
			agent: part.agent,
			task: part.task,
			model: this.#own,
			rerunOf: { part, reason },
			...fresh,
		});
		return {
			agent: part.agent,
			model: this.#selector(this.#own),
			assignment: prompt.render(againBrief, { task: part.task, result: part.output, wrong: item.task }).trim(),
		};
	}

	started(id: string, spot: PartSpot): void {
		const run = this.#runsBySpot.get(`${spot.call}:${spot.index}`);
		if (run === undefined) return;
		this.#runsBySubagent.set(id, run);
		run.answers = 0;
		run.firstAnswerNotServed = false;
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
		run.firstAnswerNotServed =
			failed &&
			!run.closed &&
			run.answers === 1 &&
			message.content.length === 0 &&
			message.errorStatus === 404 &&
			message.errorCode === "model_not_found";
	}

	settled(result: SingleResult | undefined, spot: PartSpot): PartPlan | undefined {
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
			fallback = this.#routes.get(run.agent)?.fallback;
		if (!result.aborted && run.firstAnswerNotServed && !run.startedOver && !rerun && fallback !== undefined) {
			this.#send?.({ type: "retry", id: frameId, from: run.model, to: fallback, reason: "unavailable" });
			run.startedOver = true;
			run.model = fallback;
			return { model: this.#selector(fallback) };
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
}
