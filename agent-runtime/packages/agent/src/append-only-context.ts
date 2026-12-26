/**
 * Append-only context mode — stabilizes system prompt + tool specs (StablePrefix)
 * and keeps message history byte-stable up to the first diverged entry (AppendOnlyLog).
 */

import type { Context, Message, Tool } from "@lina-agent-runtime/ai";
import { toolWireSchema } from "@lina-agent-runtime/ai";
import { normalizeTools } from "./agent-loop";
import { messageEstimateVersion } from "./compaction/message-cache";
import type { InheritedToolDescriptions } from "./inherited-tool-descriptions";
import type { AgentContext, AgentMessage, AgentTool } from "./types";

interface ToolPrefixKey {
	name: string;
	description: string;
	strict: boolean | undefined;
	customWireName: string | undefined;
	intent: AgentTool["intent"];
	params: unknown;
	customFormat: unknown;
	examples: unknown;
}

export interface StablePrefixSnapshot {
	systemPrompt: string[];
	tools: Tool[];
	fingerprint: string;
}

export interface BuildOptions {
	intentTracing: boolean;
	intentDescription?: string;
	pruneToolDescriptions?: boolean;
	inheritedToolDescriptions?: InheritedToolDescriptions;
}

function hashPayload(payload: string): string {
	let hash = 0;
	for (let i = 0; i < payload.length; i++) hash = ((hash << 5) - hash + payload.charCodeAt(i)) | 0;
	return (hash >>> 0).toString(36);
}

function normalizeWireTools(tools: AgentContext["tools"], options: BuildOptions): Tool[] {
	return (
		normalizeTools(tools, {
			injectIntent: options.intentTracing,
			intentDescription: options.intentDescription,
			pruneDescriptions: options.pruneToolDescriptions,
			inheritedDescriptions: options.inheritedToolDescriptions,
		}) ?? []
	);
}

function wireToolFields(t: Tool) {
	return { n: t.name, d: t.description, p: t.parameters, s: t.strict, cf: t.customFormat, cw: t.customWireName };
}

export function wireToolsFingerprint(tools: AgentContext["tools"], options: BuildOptions): string {
	return hashPayload(JSON.stringify(normalizeWireTools(tools, options).map(wireToolFields)));
}

export class StablePrefix {
	#snapshot: StablePrefixSnapshot | null = null;
	#version = 0;
	// Segment-level prompt check: the caller's prompt array is mutable in place,
	// so reference equality cannot prove unchanged bytes.
	#lastPrompt: readonly string[] | undefined;
	#lastTools: ToolPrefixKey[] | undefined;
	#lastOptions: BuildOptions | undefined;

	get fingerprint(): string {
		return this.#snapshot?.fingerprint ?? "<unbuilt>";
	}
	get version(): number {
		return this.#version;
	}
	get built(): boolean {
		return this.#snapshot !== null;
	}

	build(context: AgentContext, options: BuildOptions): boolean {
		const tools = context.tools ?? [];
		const livePrompt = context.systemPrompt;
		const prev = this.#snapshot;
		// Compare resolved fields directly (zero array/string allocations on steady-state hits).
		// Reading `toolWireSchema(tool)` catches getter-backed schema swaps under stable references.
		if (prev !== null && this.#matchesCache(livePrompt, tools, options)) {
			return false;
		}
		const recordedTools: ToolPrefixKey[] = new Array(tools.length);
		for (let i = 0; i < tools.length; i++) {
			const t = tools[i]!;
			recordedTools[i] = {
				name: t.name ?? "",
				description: t.description ?? "",
				strict: t.strict,
				customWireName: t.customWireName,
				intent: t.intent,
				params: toolWireSchema(t),
				customFormat: t.customFormat,
				examples: (t as { examples?: unknown }).examples,
			};
		}
		const systemPrompt = [...livePrompt];
		const normalized = normalizeWireTools(tools, options);
		const fingerprint = hashPayload(
			JSON.stringify({
				s: systemPrompt,
				t: normalized.map(wireToolFields),
				i: options.intentTracing,
				pd: options.pruneToolDescriptions,
			}),
		);
		this.#lastPrompt = systemPrompt;
		this.#lastTools = recordedTools;
		this.#lastOptions = { ...options };
		if (prev && prev.fingerprint === fingerprint) return false;
		this.#snapshot = { systemPrompt, tools: normalized, fingerprint };
		this.#version++;
		return true;
	}

	#matchesCache(livePrompt: readonly string[], tools: readonly AgentTool[], options: BuildOptions): boolean {
		const lastOpts = this.#lastOptions;
		const lastPrompt = this.#lastPrompt;
		const lastTools = this.#lastTools;
		if (!lastOpts || !lastPrompt || !lastTools) return false;
		if (
			lastOpts.intentTracing !== options.intentTracing ||
			lastOpts.intentDescription !== options.intentDescription ||
			lastOpts.pruneToolDescriptions !== options.pruneToolDescriptions ||
			lastOpts.inheritedToolDescriptions !== options.inheritedToolDescriptions
		) {
			return false;
		}
		if (lastPrompt.length !== livePrompt.length || lastTools.length !== tools.length) return false;
		for (let i = 0; i < lastPrompt.length; i++) {
			if (lastPrompt[i] !== livePrompt[i]) return false;
		}
		for (let i = 0; i < lastTools.length; i++) {
			const c = lastTools[i]!;
			const t = tools[i]!;
			if (
				c.name !== (t.name ?? "") ||
				c.description !== (t.description ?? "") ||
				c.strict !== t.strict ||
				c.customWireName !== t.customWireName ||
				c.intent !== t.intent ||
				c.params !== toolWireSchema(t) ||
				c.customFormat !== t.customFormat ||
				c.examples !== (t as { examples?: unknown }).examples
			) {
				return false;
			}
		}
		return true;
	}

	invalidate(): void {
		this.#snapshot = null;
		this.#lastPrompt = undefined;
		this.#lastTools = undefined;
		this.#lastOptions = undefined;
	}

	toContext(): { systemPrompt: string[]; tools: Tool[] } {
		if (!this.#snapshot) throw new Error("StablePrefix.toContext() called before build()");
		return { systemPrompt: this.#snapshot.systemPrompt, tools: this.#snapshot.tools };
	}
}

export class AppendOnlyLog {
	#entries: Message[] = [];

	get length(): number {
		return this.#entries.length;
	}
	append(message: any): void {
		this.#entries.push(message);
	}
	extend(messages: any[]): void {
		for (const m of messages) this.#entries.push(m);
	}
	replaceTail(replacement: any): void {
		if (this.#entries.length > 0) this.#entries[this.#entries.length - 1] = replacement;
	}
	toMessages(): Message[] {
		return this.#entries.slice();
	}
	entries(): readonly Message[] {
		return this.#entries;
	}
	truncate(count: number): void {
		const n = Math.max(0, count);
		if (n < this.#entries.length) this.#entries.length = n;
	}
	clear(): void {
		this.#entries = [];
	}
}

export class AppendOnlyContextManager {
	readonly prefix = new StablePrefix();
	readonly log = new AppendOnlyLog();
	#lastSyncCount = 0;
	#digests: number[] = [];
	/**
	 * Owner-side rewrites (prune/shake/strip-images) mutate messages IN PLACE under
	 * stable identity, so `#digestMemo` validates `messageEstimateVersion` on every
	 * hit. Owners mutating a synced message MUST call `invalidateMessageCache`
	 * (shared cache-coherence contract in `compaction/message-cache.ts`).
	 */
	#digestMemo = new WeakMap<object, { version: number; digest: number }>();

	build(context: AgentContext, options: BuildOptions): Context {
		this.prefix.build(context, options);
		const { systemPrompt, tools } = this.prefix.toContext();
		return { systemPrompt, messages: this.log.toMessages(), tools };
	}

	/**
	 * Sync normalized messages into the append-only log, keeping the longest
	 * byte-stable prefix on in-place rewrites so local backends (e.g. llama.cpp)
	 * keep their KV cache warm up to the divergence point instead of forcing a
	 * full re-prefill on every rewrite (#3406).
	 */
	syncMessages(normalizedMessages: any[]): void {
		if (normalizedMessages.length < this.#lastSyncCount) this.resetSyncCursor();
		if (this.#lastSyncCount > 0) {
			const bound = Math.min(this.#lastSyncCount, normalizedMessages.length);
			let stable = bound;
			for (let i = 0; i < bound; i++) {
				if (this.#digest(normalizedMessages[i]) !== this.#digests[i]) {
					stable = i;
					break;
				}
			}
			// Bound by `log.length` because `log.clear()` is public and can leave the
			// sync cursor ahead of the physical log.
			stable = Math.min(stable, this.log.length);
			if (stable < this.#lastSyncCount) {
				this.log.truncate(stable);
				this.#lastSyncCount = stable;
				this.#digests.length = stable;
			}
		}
		for (let i = this.#lastSyncCount; i < normalizedMessages.length; i++) {
			const msg = normalizedMessages[i];
			this.log.append(msg);
			this.#digests.push(this.#digest(msg));
		}
		this.#lastSyncCount = normalizedMessages.length;
	}

	invalidateForModelChange(): void {
		this.prefix.invalidate();
		this.resetSyncCursor();
	}

	resetSyncCursor(): void {
		this.log.clear();
		this.#lastSyncCount = 0;
		this.#digests = [];
	}

	appendMessage(message: any): void {
		this.log.append(message);
	}
	replaceTailMessage(message: any): void {
		this.log.replaceTail(message);
	}
	invalidate(): void {
		this.prefix.invalidate();
	}
	reset(context: AgentContext, options: BuildOptions): void {
		this.invalidateForModelChange();
		this.prefix.build(context, options);
	}

	#digest(msg: unknown): number {
		if (!msg || typeof msg !== "object") return 0;
		const m = msg as Record<string, unknown>;
		const version = messageEstimateVersion(msg as AgentMessage);
		const cached = this.#digestMemo.get(m);
		if (cached && cached.version === version) return cached.digest;
		const payload = JSON.stringify({
			r: m.role ?? null,
			c: m.content ?? null,
			pp: m.providerPayload ?? null,
			tc: m.toolCalls ?? m.tool_calls ?? null,
			tcid: m.toolCallId ?? m.tool_call_id ?? null,
			tn: m.toolName ?? m.name ?? null,
			err: m.isError ?? null,
			id: m.id ?? null,
		});
		let hash = 0;
		for (let i = 0; i < payload.length; i++) hash = ((hash << 5) - hash + payload.charCodeAt(i)) | 0;
		const digest = hash >>> 0;
		this.#digestMemo.set(m, { version, digest });
		return digest;
	}
}
