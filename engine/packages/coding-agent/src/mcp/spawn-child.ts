/**
 * Child process spawning over native raw fds so MCP servers stay in the engine's process group
 * and clean up deterministically when the session ends.
 */
import * as os from "node:os";
import { FdStream, Process, reapChild, spawnRaw } from "@lina-agent-runtime/natives";
import { logger } from "@lina-agent-runtime/utils";

/** Exit of a child process. */
export interface ChildExit {
	exitCode?: number;
	signal?: number;
}

export interface ManagedChildState {
	pid: number;
	startedAt: number;
	stdin: number;
	stdout: number;
	stderr: number;
}

export interface ChildSpawn {
	application: string;
	args: string[];
	env: Record<string, string>;
	cwd: string;
}

export interface ManagedChild {
	readonly pid: number;
	/** False once more than 1 MiB is unwritten. */
	write(data: string | Uint8Array): boolean;
	drained(): Promise<void>;
	/** Close the child's stdin: end-of-input, the graceful stop signal of stdio protocols. Idempotent; later writes are dropped. */
	closeInput(): void;
	/** Call each at most once; output produced earlier is buffered. */
	onStdout(sink: (chunk: Uint8Array) => void): void;
	onStderr(sink: (chunk: Uint8Array) => void): void;
	readonly exited: Promise<ChildExit>;
	/** Signal the process group. */
	kill(signal?: NodeJS.Signals): void;
	/**
	 * Stop reading stdout and stderr without closing them; resolves once every
	 * chunk read so far reached its sink. Unread output stays in the pipes.
	 */
	pauseOutput(): Promise<void>;
	/** Read again after {@link pauseOutput}; no-op when not paused. */
	resumeOutput(): void;
	state(): ManagedChildState;
}

/** How long a reaped child's pipes get to deliver output written right before its exit. */
const OUTPUT_DRAIN_GRACE_MS = 2_000;

/** Allowed skew between a recorded and an observed process start time. */
const START_TIME_TOLERANCE_MS = 1_000;

/** Start time of a live `pid` (ms since epoch), or undefined when it is gone or unknown. */
export function processStartTime(pid: number): number | undefined {
	return Process.fromPid(pid)?.startTime() ?? undefined;
}

/** Whether `pid` is alive and is still the process that started at `startedAt`. */
export function isSameProcess(pid: number, startedAt: number | undefined): boolean {
	const process = Process.fromPid(pid);
	if (!process || process.status() !== "running") return false;
	if (startedAt === undefined) return true;
	const observed = process.startTime();
	return observed !== null && Math.abs(observed - startedAt) <= START_TIME_TOLERANCE_MS;
}

/** Output delivered to a sink, buffered until the sink is attached. */
class OutputChannel {
	#sink: ((chunk: Uint8Array) => void) | undefined;
	#pending: Uint8Array[] = [];

	push(chunk: Uint8Array): void {
		if (this.#sink) this.#sink(chunk);
		else this.#pending.push(chunk);
	}

	attach(sink: (chunk: Uint8Array) => void): void {
		if (this.#sink) throw new Error("Output sink already attached");
		this.#sink = sink;
		const pending = this.#pending;
		this.#pending = [];
		for (const chunk of pending) sink(chunk);
	}
}

// The pause pair is Unix-only in the natives; Windows never re-execs, so there is nothing to pause.
function pauseStream(stream: FdStream): Promise<void> {
	return typeof stream.pause === "function" ? stream.pause() : Promise.resolve();
}

function resumeStream(stream: FdStream): void {
	if (typeof stream.resume === "function") stream.resume();
}

class RawManagedChild implements ManagedChild {
	readonly pid: number;
	readonly exited: Promise<ChildExit>;
	readonly #startedAt: number;
	readonly #fds: { stdin: number; stdout: number; stderr: number };
	readonly #stdin: FdStream;
	readonly #stdoutStream: FdStream;
	readonly #stderrStream: FdStream;
	readonly #stdout = new OutputChannel();
	readonly #stderr = new OutputChannel();
	#done = false;
	#inputClosed = false;
	// LINA: a child left in this process's group has no group to signal, so what it started is found by parent.
	readonly #sharesGroup: boolean;
	readonly #started = new Map<number, Process>();

	constructor(state: ManagedChildState, sharesGroup = false) {
		this.#sharesGroup = sharesGroup;
		this.pid = state.pid;
		this.#startedAt = state.startedAt;
		this.#fds = { stdin: state.stdin, stdout: state.stdout, stderr: state.stderr };
		const { pid, startedAt } = state;
		const stdin = new FdStream(state.stdin);
		this.#stdin = stdin;
		const stdout = new FdStream(state.stdout);
		const stderr = new FdStream(state.stderr);
		this.#stdoutStream = stdout;
		this.#stderrStream = stderr;
		const stdoutClosed = Promise.withResolvers<void>();
		const stderrClosed = Promise.withResolvers<void>();
		stdout.start(
			chunk => this.#stdout.push(chunk),
			() => stdoutClosed.resolve(),
		);
		stderr.start(
			chunk => this.#stderr.push(chunk),
			() => stderrClosed.resolve(),
		);
		this.exited = (async (): Promise<ChildExit> => {
			let exit: ChildExit;
			try {
				const result = await reapChild(pid);
				exit = { exitCode: result.exitCode ?? undefined, signal: result.signal ?? undefined };
			} catch (error) {
				logger.debug("reapChild failed; polling the process instead", {
					pid,
					error: error instanceof Error ? error.message : String(error),
				});
				while (isSameProcess(pid, startedAt)) await Bun.sleep(250);
				exit = {};
			}
			// LINA: what a stopped child started may ignore SIGTERM, and no group sweep reaches it.
			for (const started of this.#started.values()) started.signal(os.constants.signals.SIGKILL);
			// Output written right before exit is still in the pipes. The grace timer is cleared
			// once they close: left pending it would hold an in-process host's exit for its full length.
			const grace = Promise.withResolvers<void>();
			const graceTimer = setTimeout(grace.resolve, OUTPUT_DRAIN_GRACE_MS);
			try {
				await Promise.race([Promise.all([stdoutClosed.promise, stderrClosed.promise]), grace.promise]);
			} finally {
				clearTimeout(graceTimer);
			}
			this.#done = true;
			this.closeInput();
			stdout.close();
			stderr.close();
			return exit;
		})();
	}

	write(data: string | Uint8Array): boolean {
		if (this.#done || this.#inputClosed) return false;
		return this.#stdin.write(data);
	}

	closeInput(): void {
		if (this.#inputClosed) return;
		this.#inputClosed = true;
		// LINA: noted while the child lives: once it exits, what it started has another parent.
		if (this.#sharesGroup && !this.#done) this.#noteStarted(Process.fromPid(this.pid));
		this.#stdin.close();
	}

	drained(): Promise<void> {
		return this.#stdin.drained();
	}

	onStdout(sink: (chunk: Uint8Array) => void): void {
		this.#stdout.attach(sink);
	}

	onStderr(sink: (chunk: Uint8Array) => void): void {
		this.#stderr.attach(sink);
	}

	async pauseOutput(): Promise<void> {
		await Promise.all([pauseStream(this.#stdoutStream), pauseStream(this.#stderrStream)]);
	}

	resumeOutput(): void {
		resumeStream(this.#stdoutStream);
		resumeStream(this.#stderrStream);
	}

	kill(signal: NodeJS.Signals = "SIGTERM"): void {
		if (this.#done) return;
		if (this.#sharesGroup) {
			this.#noteStarted(Process.fromPid(this.pid));
			for (const started of this.#started.values()) started.signal(os.constants.signals[signal]);
		}
		try {
			if (process.platform === "win32") Process.fromPid(this.pid)?.killTree();
			else process.kill(this.#sharesGroup ? this.pid : -this.pid, signal);
		} catch {
			try {
				process.kill(this.pid, signal);
			} catch {
				// Already gone.
			}
		}
	}

	#noteStarted(parent: Process | null): void {
		for (const child of parent?.children() ?? []) {
			this.#started.set(child.pid, child);
			this.#noteStarted(child);
		}
	}

	state(): ManagedChildState {
		return { pid: this.pid, startedAt: this.#startedAt, ...this.#fds };
	}
}

/**
 * Spawn `spec` with three raw pipes, in its own process group unless `ownProcessGroup` is false. The env is used
 * exactly as given.
 */
export function spawnManagedChild(spec: ChildSpawn, { ownProcessGroup = true } = {}): ManagedChild {
	const raw = spawnRaw({
		application: spec.application,
		args: spec.args,
		env: spec.env,
		cwd: spec.cwd,
		ownProcessGroup,
	});
	return new RawManagedChild(
		{
			pid: raw.pid,
			startedAt: processStartTime(raw.pid) ?? Date.now(),
			stdin: raw.stdin,
			stdout: raw.stdout,
			stderr: raw.stderr,
		},
		!ownProcessGroup && process.platform !== "win32",
	);
}

/** Re-attach to a child that survived a re-exec; undefined when the pid is gone or now names another process. */
export function adoptChild(state: ManagedChildState): ManagedChild | undefined {
	if (!isSameProcess(state.pid, state.startedAt)) return undefined;
	return new RawManagedChild(state);
}
