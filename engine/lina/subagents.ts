/** The core's limits on the subagents of one turn, held before each of their model requests (lina#582). */
import type { Agent, AgentMessage, AgentPreModelCallStop } from "@oh-my-pi/pi-agent-core";
import { prompt } from "@oh-my-pi/pi-utils";
import type { SubagentLimits } from "./frames";
import subagentStopped from "./subagent-stopped.md" with { type: "text" };

export class SubagentGate {
	readonly limits: SubagentLimits;
	/** Set by a hold of the turn: each subagent ends at its next request, so the `task` call settles and the session reaches its own gate. */
	paused = false;
	#requests = 0;
	readonly #answers = new Map<string, number>();
	// Subagents the gate stopped: the stop is an answer with no request behind it, so it is no usage.
	readonly #stopped = new Set<string>();

	constructor(limits: SubagentLimits) { this.limits = limits; }

	// A stop before a subagent's first request sends no answer, so its id would stay in #stopped past the turn.
	newTurn(): void { this.paused = false; this.#requests = 0; this.#answers.clear(); this.#stopped.clear(); }

	get spent(): boolean { return this.#requests >= this.limits.turn_requests; }

	/** Each model request of subagent `id` passes here first; every limit is a hard stop whose reason is the subagent's result. */
	before(id: string, agent: Agent): AgentPreModelCallStop | undefined {
		const answers = this.#answers.get(id) ?? 0, ranOut = answers >= this.limits.answers;
		if (!this.paused && !ranOut && !this.spent) {
			this.#answers.set(id, answers + 1);
			this.#requests++;
			return undefined;
		}
		this.#stopped.add(id);
		const reason = prompt.render(subagentStopped, {
			paused: this.paused, ranOut, sofar: writtenSoFar(agent.state.messages), answers: this.limits.answers, turnRequests: this.limits.turn_requests,
		});
		return { stop: true, reason: reason.trim() };
	}

	/** Whether an answer of subagent `id` with `stopReason` is the gate's stop rather than a model request. */
	stopped(id: string, stopReason: string): boolean { return stopReason === "aborted" && this.#stopped.delete(id); }
}

function writtenSoFar(messages: readonly AgentMessage[]): string {
	return messages.flatMap(m => (m.role === "assistant" ? m.content : []))
		.flatMap(p => (p.type === "text" && p.text.trim() ? [p.text.trim()] : [])).join("\n\n");
}
