import type { Agent } from "@lina-agent-runtime/agent-core";
import type { Message } from "@lina-agent-runtime/ai";
import { formatDuration, logger, prompt } from "@lina-agent-runtime/utils";
import type { Settings } from "../config/settings";
import type { AsyncJobManagerApi } from "../async";
import { heldShellProcesses } from "../exec/bash-executor";
import { cfgBashReapBackground, cfgBashReapOrphans, cfgBashRemindBackground } from "../exec/settings";
import { killLeftoverProcesses, type LeftoverProcess, listLeftoverProcesses } from "../exec/session-processes";
import leftoverProcessesPrompt from "../prompts/system/leftover-processes.md" with { type: "text" };
import type { ToolSession } from "../tools";
import type { SessionManager } from "./session-manager";

/** Capabilities the leftover-process tracker borrows from its owning session. */
export interface LeftoverProcessHost {
	agent: Agent;
	sessionManager: SessionManager;
	settings: Settings;
	agentKind(): "main" | "sub";
	asyncJobManager(): AsyncJobManagerApi | undefined;
	/** Tool session the bash tool runs under; undefined when the session has none (no services). */
	toolSession(): ToolSession | undefined;
}

/**
 * Processes the session's bash calls left running (`cmd &`, `(cmd &)`, `nohup cmd &`) that this
 * omp process owns: its own, and those of an omp that ran the session and is gone. A reminder
 * when the main agent yields, and the `&` ones killed at session end. Another live omp holding
 * the same session id (a render of a live session's copy, a second resume) never touches them.
 * Both gated on `bash.reapBackground` (forced off in non-interactive runs and `omp render`); the
 * reminder alone also on `bash.remindBackground`. With `bash.reapOrphans` off, session end leaves those of a
 * gone omp to the next one.
 */
export class LeftoverProcessTracker {
	readonly #host: LeftoverProcessHost;
	/** `pid:startedAt` of leftovers a reminder already listed. */
	readonly #reported = new Set<string>();

	constructor(host: LeftoverProcessHost) {
		this.#host = host;
	}

	/**
	 * Appends a reminder listing leftovers not reported before. Main agent only.
	 * Returns whether one was appended (the caller schedules the continuation).
	 */
	async remind(): Promise<boolean> {
		if (this.#host.agentKind() !== "main" || !cfgBashReapBackground.get(this.#host.settings)) return false;
		if (!cfgBashRemindBackground.get(this.#host.settings)) return false;
		const leftovers = await this.#list();
		if (!leftovers) return false;
		const fresh = leftovers.filter(proc => !this.#reported.has(`${proc.pid}:${proc.startedAt}`));
		if (fresh.length === 0) return false;
		for (const proc of fresh) this.#reported.add(`${proc.pid}:${proc.startedAt}`);
		const now = Date.now();
		const text = prompt.render(leftoverProcessesPrompt, {
			count: fresh.length,
			plural: fresh.length !== 1,
			processes: fresh.map(proc => ({
				pid: proc.pid,
				kind: proc.kind,
				age: formatDuration(Math.max(0, now - proc.startedAt)),
				command: proc.command,
			})),
			hasAmpersand: fresh.some(proc => proc.kind === "&"),
			hasNohup: fresh.some(proc => proc.kind === "nohup"),
			servicesEnabled: false,
		});
		logger.debug("Leftover processes: sending reminder", { pids: fresh.map(proc => proc.pid) });
		const message: Message = {
			role: "developer",
			content: [{ type: "text", text }],
			attribution: "agent",
			timestamp: now,
		};
		this.#host.agent.appendMessage(message);
		this.#host.sessionManager.appendMessage(message);
		return true;
	}

	/**
	 * Session end: SIGKILLs the `&` leftovers' families; `nohup`'d ones survive. Runs before
	 * `releaseShellSessions` hands the session's shells off, while their held pids still count.
	 */
	async reap(): Promise<void> {
		if (!cfgBashReapBackground.get(this.#host.settings)) return;
		const leftovers = await this.#list();
		if (!leftovers || leftovers.length === 0) return;
		const orphans = cfgBashReapOrphans.get(this.#host.settings);
		const killed = killLeftoverProcesses(orphans ? leftovers : leftovers.filter(proc => !proc.orphan));
		if (killed > 0) logger.debug("Leftover processes: reaped at session end", { killed });
	}

	/** Leftover roots; undefined when they cannot be listed (nothing is safe to act on). */
	async #list(): Promise<LeftoverProcess[] | undefined> {
		try {
			return await this.#listRoots();
		} catch (error) {
			// Both callers run at run or session end: a throw would skip `session_stop` and the passes after it.
			logger.warn("Leftover processes: process listing failed; leaving processes alone", { error: String(error) });
			return undefined;
		}
	}

	/** Leftover roots; undefined when the service registry cannot be read. */
	async #listRoots(): Promise<LeftoverProcess[] | undefined> {
		const sessionId = this.#host.sessionManager.getSessionId();
		const excluded: number[] = [];
		for (const job of this.#host.asyncJobManager()?.getAllJobs() ?? []) {
			if (job.status === "running" && job.process) excluded.push(...job.process.pids());
		}
		const held = heldShellProcesses(sessionId);
		const leftovers = listLeftoverProcesses(sessionId, held, excluded);
		return leftovers;
	}
}
