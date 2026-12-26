import type { AssistantMessage } from "@lina-agent-runtime/ai";
import type {
	AgentToolCall,
	SpeculativeAuthorization,
	SpeculativeLaunchContext,
	SpeculativeToolExecutionConfig,
	ToolSpeculationStreamSession,
} from "./types";

const kCoordinator = Symbol("speculation.coordinator");
type TaggedMessage = AssistantMessage & { [kCoordinator]?: SpeculativeOperationCoordinator };

export function canonicalJson(value: unknown, ancestors = new Set<object>()): string {
	if (value === null || typeof value === "string" || typeof value === "boolean") return JSON.stringify(value);
	if (typeof value === "number") {
		if (!Number.isFinite(value)) throw new Error("Non-finite numbers are not JSON values");
		return JSON.stringify(value);
	}
	if (typeof value !== "object") throw new Error("Non-JSON value");
	if (ancestors.has(value)) throw new Error("Circular values are not JSON values");
	if (!Array.isArray(value) && Object.getPrototypeOf(value) !== Object.prototype) throw new Error("Non-JSON value");
	ancestors.add(value);
	try {
		if (Array.isArray(value)) {
			const entries: string[] = [];
			for (let i = 0; i < value.length; i++) {
				if (!(i in value)) throw new Error("Sparse arrays are not JSON values");
				entries.push(canonicalJson(value[i], ancestors));
			}
			return `[${entries.join(",")}]`;
		}
		const rec = value as Record<string, unknown>;
		return `{${Object.keys(rec)
			.sort()
			.map(k => `${JSON.stringify(k)}:${canonicalJson(rec[k], ancestors)}`)
			.join(",")}}`;
	} finally {
		ancestors.delete(value);
	}
}

class TrackedSession implements ToolSpeculationStreamSession {
	#closed = false;
	#finalized = false;
	constructor(readonly inner: ToolSpeculationStreamSession) {}

	update(toolCall: AgentToolCall, partialJson?: string): void | Promise<void> {
		if (!this.#closed) return this.inner.update(toolCall, partialJson);
	}
	async finalize(ctx: Parameters<ToolSpeculationStreamSession["finalize"]>[0]): Promise<void> {
		if (this.#closed || this.#finalized) return;
		await this.inner.finalize(ctx);
		this.#finalized = true;
	}
	async commit(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		await this.inner.commit();
	}
	async discard(reason: string): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		await this.inner.discard(reason);
	}
	matchesFinalArgs(args: Readonly<Record<string, unknown>>): boolean {
		return this.inner.matchesFinalArgs?.(args) ?? true;
	}
}

export class SpeculativeOperationCoordinator {
	#sessions = new Map<string, TrackedSession>();
	#closed = false;
	constructor(readonly config: SpeculativeToolExecutionConfig) {}

	registerStreamSession(toolCallId: string, session: ToolSpeculationStreamSession): boolean {
		if (this.#closed || this.#sessions.has(toolCallId)) return false;
		this.#sessions.set(toolCallId, new TrackedSession(session));
		return true;
	}
	streamSession(toolCallId: string): ToolSpeculationStreamSession | undefined {
		return this.#sessions.get(toolCallId);
	}
	takeStreamSession(toolCallId: string): ToolSpeculationStreamSession | undefined {
		const s = this.#sessions.get(toolCallId);
		if (s) this.#sessions.delete(toolCallId);
		return s;
	}
	async discardStreamSession(toolCallId: string, reason: string): Promise<void> {
		const s = this.takeStreamSession(toolCallId);
		try {
			await s?.discard(reason);
		} catch {
			// Cleanup cannot alter ordinary dispatch.
		}
	}
	attach(message: AssistantMessage): void {
		if (!this.#closed && this.#sessions.size > 0) {
			Object.defineProperty(message, kCoordinator, { value: this, configurable: true, writable: true });
		}
	}
	static take(message: AssistantMessage): SpeculativeOperationCoordinator | undefined {
		const t = message as TaggedMessage;
		const c = t[kCoordinator];
		if (c) delete t[kCoordinator];
		return c;
	}
	static discardForMessage(message: AssistantMessage, reason: string): void {
		void SpeculativeOperationCoordinator.take(message)?.close(reason);
	}
	async close(reason: string): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		await Promise.all([...this.#sessions.values()].map(s => s.discard(reason).catch(() => {})));
		this.#sessions.clear();
	}
	async reconcileFinalCalls(calls: ReadonlyMap<string, AgentToolCall>): Promise<void> {
		for (const id of [...this.#sessions.keys()]) {
			const finalCall = calls.get(id);
			if (!finalCall) {
				await this.discardStreamSession(id, "final outer tool call changed");
				continue;
			}
			const s = this.#sessions.get(id);
			if (
				s &&
				finalCall.arguments !== undefined &&
				!s.matchesFinalArgs(finalCall.arguments as Record<string, unknown>)
			) {
				await this.discardStreamSession(id, "final outer tool call arguments changed");
			}
		}
	}
	async authorizeLaunch(context: SpeculativeLaunchContext): Promise<SpeculativeAuthorization> {
		if (this.#closed) return { allowed: false, reason: "speculation coordinator is closed" };
		if (!this.config.host) return { allowed: false, reason: "host does not authorize speculative launches" };
		try {
			return await this.config.host.authorizeLaunch(context);
		} catch {
			return { allowed: false, reason: "host launch authorization failed" };
		}
	}
}
