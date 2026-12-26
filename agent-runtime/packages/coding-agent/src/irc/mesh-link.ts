/**
 * Instance side of the agent mesh (see `mesh-protocol.ts`).
 *
 * Daemon room attachment is currently inactive, so the mesh stays empty and
 * remote sends fail immediately with a clear receipt.
 */
import type { AgentSession } from "../session/agent-session";
import type { IrcDeliveryReceipt } from "./irc-types";
import { formatPeerAddress, type MeshPeer, type PeerAddress } from "./mesh-protocol";

/** Wakes one remote instance may cause here per {@link WAKE_WINDOW_MS}; beyond it, sends are refused. */
const WAKE_BUDGET = 20;
const WAKE_WINDOW_MS = 10 * 60_000;

/**
 * Per-peer wake budget. Bounds how long two instances can keep waking each
 * other unattended: ping-pong between models stops at the budget instead of
 * running forever. A person typing here attends the conversations this
 * instance took part in, so those peers' budgets start over.
 */
export class WakeBudget {
	readonly #wakes = new Map<number, number[]>();
	readonly #sentTo = new Map<number, number>();

	/** Count one message from `pid`; false once its budget for the window is spent. */
	spend(pid: number, now = Date.now()): boolean {
		const recent = (this.#wakes.get(pid) ?? []).filter(at => now - at < WAKE_WINDOW_MS);
		if (recent.length >= WAKE_BUDGET) {
			this.#wakes.set(pid, recent);
			return false;
		}
		recent.push(now);
		this.#wakes.set(pid, recent);
		return true;
	}

	/** Record a message from this instance to `pid`. */
	sent(pid: number, now = Date.now()): void {
		this.#sentTo.set(pid, now);
	}

	/** User input arrived here: reset the budgets of peers this instance messaged within the window. */
	attended(now = Date.now()): void {
		for (const [pid, at] of this.#sentTo) {
			if (now - at < WAKE_WINDOW_MS) this.#wakes.delete(pid);
			else this.#sentTo.delete(pid);
		}
	}
}

/** The mesh link of this process (no-op while daemon attachment is inactive). */
export class AgentMesh {
	constructor(_projectDir: string, _session: AgentSession) {}

	/** Canonical project directory this instance advertises; undefined until it first joins. */
	get project(): string | undefined {
		return undefined;
	}

	/** Live instances in this project, or in every project with `allProjects`; this one excluded. */
	peers(_options?: { allProjects?: boolean }): MeshPeer[] {
		return [];
	}

	/** A live instance by pid, whatever its project. */
	peer(_pid: number): MeshPeer | undefined {
		return undefined;
	}

	/** Display name of a remote agent, or undefined while unavailable. */
	label(_address: PeerAddress): string | undefined {
		return undefined;
	}

	/** Deliver `body` from local agent `from` to a remote agent; resolves with the recipient's receipt. */
	send(to: PeerAddress, _from: string, _body: string, _progress?: boolean): Promise<IrcDeliveryReceipt> {
		return Promise.resolve({
			to: formatPeerAddress(to),
			outcome: "failed",
			error: "Not connected to the agent mesh.",
		});
	}

	/** Leave the room and dispose subscriptions and pending deliveries. */
	stop(): void {}
}
