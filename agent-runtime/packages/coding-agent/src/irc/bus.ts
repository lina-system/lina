/**
 * IrcBus - Process-global mailbox bus for agent-to-agent messaging.
 *
 * Delivery resolves the recipient via AgentRegistry — parked/killed agents are
 * revived through AgentLifecycleManager, idle agents are woken with a turn, and
 * busy agents receive the message as a non-interrupting aside.
 */

import { logger, Snowflake } from "@lina-agent-runtime/utils";
import { type AgentLifecycleApi, AgentLifecycleManager } from "../registry/agent-lifecycle";
import { AgentRegistry, type AgentRegistryApi, MAIN_AGENT_ID } from "../registry/agent-registry";
import type { CustomMessage } from "../session/messages";
import type { IrcDeliveryReceipt, IrcMessage } from "./irc-types";
import { agentMesh } from "./mesh";
import { parsePeerAddress } from "./mesh-protocol";

interface IrcWaiter {
	filter: IrcWaitFilter;
	resolve: (msg: IrcMessage) => void;
	cancel: () => void;
}

export interface IrcWaitFilter {
	from?: string;
	/** Skip broadcast legs and progress notes; they reach the waiter via ordinary delivery. */
	directOnly?: boolean;
	/** With `directOnly`, still accept broadcasts from these agents without settling unanswered sends. */
	repliesFrom?: readonly string[];
}

function ircWaitAccepts(filter: IrcWaitFilter, msg: IrcMessage): boolean {
	if (filter.from !== undefined && msg.from !== filter.from) return false;
	if (!filter.directOnly || (!msg.broadcast && !msg.progress)) return true;
	return !msg.progress && (filter.repliesFrom?.includes(msg.from) ?? false);
}

interface SendMark {
	ts: number;
	seq: number;
	excerpt: string;
}

const MAILBOX_CAP = 100;
const EXCERPT_MAX_CHARS = 280;

function excerptOf(body: string): string {
	const text = body.replace(/\s+/g, " ").trim();
	return text.length <= EXCERPT_MAX_CHARS ? text : `${text.slice(0, EXCERPT_MAX_CHARS - 1)}…`;
}

export interface UnansweredSend {
	to: string;
	sentAt: number;
	promised: boolean;
	ask: string;
	promise?: string;
}

export type IrcSend = Omit<IrcMessage, "id" | "ts"> & { localOnly?: boolean };

export interface IrcBusApi {
	send(msg: IrcSend): Promise<IrcDeliveryReceipt>;
	sentSince(from: string, to: string, sinceTs: number): boolean;
	unansweredSends(from: string, sinceTs: number): UnansweredSend[];
	lastMessageAt(from: string, to: string): number | undefined;
	wait(
		agentId: string,
		filter: IrcWaitFilter,
		timeoutMs: number,
		signal?: AbortSignal,
		options?: { drainPending?: boolean },
	): Promise<IrcMessage | null>;
	take(agentId: string, from?: string): IrcMessage | undefined;
	park(msg: Omit<IrcMessage, "id" | "ts">): IrcMessage;
	recordReply(from: string, to: string): void;
}

function takeFromList<T>(map: Map<string, T[]>, key: string, matches: (item: T) => boolean): T | undefined {
	const list = map.get(key);
	if (!list) return undefined;
	const index = list.findIndex(matches);
	if (index === -1) return undefined;
	const [item] = list.splice(index, 1);
	if (list.length === 0) map.delete(key);
	return item;
}

const abortError = (signal: AbortSignal): Error =>
	signal.reason instanceof Error ? signal.reason : new Error("IRC wait aborted");

export class IrcBus implements IrcBusApi {
	static #global: IrcBusApi | undefined;
	static global(): IrcBusApi {
		return (IrcBus.#global ??= new IrcBus());
	}
	static existing(): IrcBusApi | undefined {
		return IrcBus.#global;
	}
	static installGlobal(api: IrcBusApi): void {
		IrcBus.#global = api;
	}
	static resetGlobalForTests(): void {
		IrcBus.#global = undefined;
	}
	static recordReply(from: string, to: string): void {
		IrcBus.#global?.recordReply(from, to);
	}

	readonly #registry: AgentRegistryApi;
	readonly #lifecycle: () => AgentLifecycleApi;
	readonly #mailboxes = new Map<string, IrcMessage[]>();
	readonly #waiters = new Map<string, IrcWaiter[]>();
	readonly #lastSent = new Map<string, Map<string, SendMark>>();
	readonly #lastReply = new Map<string, Map<string, SendMark>>();
	readonly #lastDirect = new Map<string, Map<string, SendMark>>();
	readonly #lastProgress = new Map<string, Map<string, SendMark>>();
	readonly #lastJobReply = new Map<string, Map<string, SendMark>>();
	#sendSeq = 0;

	constructor(registry: AgentRegistryApi = AgentRegistry.global(), lifecycle?: AgentLifecycleApi) {
		this.#registry = registry;
		// Lazy: lifecycle global self-constructs against the global registry.
		this.#lifecycle = () => lifecycle ?? AgentLifecycleManager.global();
	}

	#createMessage(msg: Omit<IrcMessage, "id" | "ts">): { message: IrcMessage; mark: SendMark } {
		const message: IrcMessage = { ...msg, id: Snowflake.next(), ts: Date.now() };
		// Stamp sequence before delivery so replies sent mid-delivery order after this send.
		return { message, mark: { ts: message.ts, seq: ++this.#sendSeq, excerpt: excerptOf(message.body) } };
	}

	#recordMessageMarks(message: IrcMessage, mark: SendMark, forceDirect: boolean): void {
		if (message.progress) {
			this.#record(this.#lastProgress, message.from, message.to, mark);
			return;
		}
		this.#record(this.#lastSent, message.from, message.to, mark);
		if (forceDirect || !message.broadcast) {
			this.#record(this.#lastReply, message.from, message.to, mark);
			if (forceDirect || !message.wakeRelay) this.#record(this.#lastDirect, message.from, message.to, mark);
		}
	}

	async send({ localOnly, ...msg }: IrcSend): Promise<IrcDeliveryReceipt> {
		const { message, mark } = this.#createMessage(msg);
		const receipt = await this.#deliver(message, { localOnly });
		if (receipt.outcome !== "failed") this.#recordMessageMarks(message, mark, false);
		return receipt;
	}

	park(msg: Omit<IrcMessage, "id" | "ts">): IrcMessage {
		const { message, mark } = this.#createMessage(msg);
		this.#enqueue(message);
		this.#recordMessageMarks(message, mark, true);
		return message;
	}

	#record(table: Map<string, Map<string, SendMark>>, from: string, to: string, mark: SendMark): void {
		let sent = table.get(from);
		if (!sent) table.set(from, (sent = new Map()));
		// Deliveries can settle out of order; keep the latest send.
		if ((sent.get(to)?.seq ?? 0) < mark.seq) sent.set(to, mark);
	}

	recordReply(from: string, to: string): void {
		this.#record(this.#lastJobReply, from, to, { ts: Date.now(), seq: ++this.#sendSeq, excerpt: "" });
	}

	sentSince(from: string, to: string, sinceTs: number): boolean {
		return [this.#lastSent, this.#lastProgress].some(table => (table.get(from)?.get(to)?.ts ?? -1) >= sinceTs);
	}

	unansweredSends(from: string, sinceTs: number): UnansweredSend[] {
		const sends = this.#lastDirect.get(from);
		if (!sends) return [];
		const unanswered: UnansweredSend[] = [];
		for (const [to, sent] of sends) {
			if (sent.ts < sinceTs) continue;
			const after = (table: Map<string, Map<string, SendMark>>) => (table.get(to)?.get(from)?.seq ?? 0) > sent.seq;
			const promised = after(this.#lastProgress);
			// Once progress promises a reply, only an explicit message (not a settling job) answers it.
			if (after(this.#lastReply) || (!promised && after(this.#lastJobReply))) continue;
			const promise = promised ? this.#lastProgress.get(to)?.get(from)?.excerpt : undefined;
			unanswered.push({
				to,
				sentAt: sent.ts,
				promised,
				ask: sent.excerpt,
				...(promise !== undefined ? { promise } : {}),
			});
		}
		return unanswered;
	}

	lastMessageAt(from: string, to: string): number | undefined {
		return this.#lastReply.get(from)?.get(to)?.ts;
	}

	async #deliver(message: IrcMessage, options: { localOnly?: boolean }): Promise<IrcDeliveryReceipt> {
		const ref = this.#registry.get(message.to);
		const mesh = ref || options.localOnly ? undefined : agentMesh();
		const peer = mesh && parsePeerAddress(message.to);
		if (mesh && peer && peer.pid !== process.pid) {
			return mesh.send(peer, message.from, message.body, message.progress);
		}
		if (!ref) {
			return {
				to: message.to,
				outcome: "failed",
				error: `Unknown agent "${message.to}" — check the subagent roster or read history:// for known peers.`,
			};
		}
		if (ref.kind === "advisor") {
			return {
				to: message.to,
				outcome: "failed",
				error: `Agent "${message.to}" is a read-only advisor transcript and cannot be messaged.`,
			};
		}
		const lifecycle = this.#lifecycle();
		// Query lifecycle state only when it owns this bus's registry so custom-registry buses stay isolated.
		const needsLifecycleGate =
			ref.status === "parked" ||
			ref.status === "aborted" ||
			(lifecycle.manages(this.#registry) && (lifecycle.isParking(message.to) || lifecycle.has(message.to)));

		const priorSession = ref.session;
		let revived = false;
		if (needsLifecycleGate) {
			try {
				const liveSession = await lifecycle.ensureLive(message.to);
				revived = !priorSession || liveSession !== priorSession;
			} catch (error) {
				return { to: message.to, outcome: "failed", error: error instanceof Error ? error.message : String(error) };
			}
		}

		const waiter = takeFromList(this.#waiters, message.to, candidate => ircWaitAccepts(candidate.filter, message));
		if (waiter) {
			waiter.resolve(message);
			this.#relayToMainUi(message);
			return { to: message.to, outcome: revived ? "revived" : "injected" };
		}

		const session = this.#registry.get(message.to)?.session;
		if (!session) {
			return { to: message.to, outcome: "failed", error: `Agent "${message.to}" has no live session.` };
		}
		try {
			const delivery = await session.deliverIrcMessage(message);
			this.#relayToMainUi(message);
			return { to: message.to, outcome: revived ? "revived" : delivery };
		} catch (error) {
			// Buffer failed live hand-offs so a later `wait`/`inbox` can still drain them.
			this.#enqueue(message);
			return { to: message.to, outcome: "failed", error: error instanceof Error ? error.message : String(error) };
		}
	}

	async wait(
		agentId: string,
		filter: IrcWaitFilter,
		timeoutMs: number,
		signal?: AbortSignal,
		options?: { drainPending?: boolean },
	): Promise<IrcMessage | null> {
		if (signal?.aborted) throw abortError(signal);
		if (options?.drainPending !== false) {
			const pending = takeFromList(this.#mailboxes, agentId, msg => ircWaitAccepts(filter, msg));
			if (pending) return pending;
		}
		const { promise, resolve, reject } = Promise.withResolvers<IrcMessage | null>();
		let timer: NodeJS.Timeout | undefined;
		let onAbort: (() => void) | undefined;
		const cleanup = (): void => {
			takeFromList(this.#waiters, agentId, candidate => candidate === waiter);
			clearTimeout(timer);
			if (signal && onAbort) signal.removeEventListener("abort", onAbort);
		};
		const waiter: IrcWaiter = {
			filter,
			resolve: msg => {
				cleanup();
				resolve(msg);
			},
			cancel: cleanup,
		};
		if (signal) {
			onAbort = () => {
				cleanup();
				reject(abortError(signal));
			};
			signal.addEventListener("abort", onAbort, { once: true });
		}
		if (timeoutMs > 0) {
			timer = setTimeout(() => {
				cleanup();
				resolve(null);
			}, timeoutMs);
			timer.unref?.();
		}
		let waiters = this.#waiters.get(agentId);
		if (!waiters) this.#waiters.set(agentId, (waiters = []));
		waiters.push(waiter);
		return promise;
	}

	take(agentId: string, from?: string): IrcMessage | undefined {
		return takeFromList(this.#mailboxes, agentId, msg => from === undefined || msg.from === from);
	}

	#enqueue(message: IrcMessage): void {
		let mailbox = this.#mailboxes.get(message.to);
		if (!mailbox) this.#mailboxes.set(message.to, (mailbox = []));
		mailbox.push(message);
		if (mailbox.length > MAILBOX_CAP) {
			const dropped = mailbox.shift();
			logger.debug("IrcBus: mailbox full, dropped oldest message", {
				agentId: message.to,
				droppedId: dropped?.id,
				droppedFrom: dropped?.from,
			});
		}
	}

	#relayToMainUi(message: IrcMessage): void {
		// Skip when Main is either endpoint: direct delivery/send already rendered it.
		if (message.to === MAIN_AGENT_ID || message.from === MAIN_AGENT_ID) return;
		const mainSession = this.#registry.get(MAIN_AGENT_ID)?.session;
		if (!mainSession) return;
		const record: CustomMessage = {
			role: "custom",
			customType: "irc:relay",
			content: `[IRC \`${message.from}\` → \`${message.to}\`]\n\n${message.body}`,
			display: true,
			details: {
				from: message.from,
				...(message.fromLabel ? { fromLabel: message.fromLabel } : {}),
				to: message.to,
				body: message.body,
			},
			attribution: "agent",
			timestamp: message.ts,
		};
		try {
			mainSession.emitIrcRelayObservation(record);
		} catch (error) {
			logger.debug("IrcBus: main UI relay failed", { to: message.to, error: String(error) });
		}
	}
}
