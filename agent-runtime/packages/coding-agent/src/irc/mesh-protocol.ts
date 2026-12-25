/**
 * Wire protocol types and peer-address helpers for the agent mesh.
 */
import type { AgentStatus } from "../registry/agent-hub-types";

/** Status and transcript location published by a subagent's owning process. */
export interface MeshSubagent {
	id: string;
	status: AgentStatus;
	sessionFile: string;
}

/** Current registry state advertised by an instance. */
export interface MeshState {
	/** Canonical project directory (`canonicalProjectDir`) the instance runs in. */
	project: string;
	/** Root transcript; its artifact directory holds the published outputs. */
	sessionFile: string | null;
	sessionId?: string;
	/** Runtime cwd of the root session; differs from {@link project} after `/move`. */
	cwd?: string;
	status: AgentStatus | "unknown";
	lastActivity?: number;
	agents: MeshSubagent[];
	/** Title of the root session; peers show it in place of the pid. */
	title?: string;
}

/** One instance in the room, as the roster shows it. */
export interface MeshPeer extends MeshState {
	pid: number;
}

/** A remote mesh address: `<pid>` (its main agent) or `<pid>/<id>`. */
export interface PeerAddress {
	pid: number;
	/** Agent id inside that instance; undefined means its main agent. */
	id?: string;
}

/** Parse `<pid>` / `<pid>/<id>`; undefined for a local id. */
export function parsePeerAddress(address: string): PeerAddress | undefined {
	const match = /^(\d+)(?:\/([A-Za-z0-9_.-]+))?$/.exec(address);
	if (!match) return undefined;
	return { pid: Number(match[1]), ...(match[2] ? { id: match[2] } : {}) };
}

/** Text form of a {@link PeerAddress}, as used for `IrcMessage.from`/`to`. */
export function formatPeerAddress(address: PeerAddress): string {
	return address.id ? `${address.pid}/${address.id}` : String(address.pid);
}
