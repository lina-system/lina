/**
 * Code kernels: one program per language that keeps a session's objects between cells.
 *
 * A kernel is started through the embedded shell like any command of the bash tool, so it has the command's
 * confinement, environment and teardown. Requests reach it over a socket. A cell's own output comes back over the same
 * socket; what a child process or a C library writes straight to the process's output comes through the shell, where a
 * mark the kernel writes after each cell says that the cell's part of it is complete.
 */
import * as fs from "node:fs/promises";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import type { OutputSink, OutputSummary } from "../tools/streaming-output";
import { quotePosixArgv } from "../utils/shell-quote";
import { type BashResult, drainAbortedShells, executeBash } from "./bash-executor";
import javascriptKernel from "./code-kernel.js.txt" with { type: "text" };
import pythonKernel from "./code-kernel.py" with { type: "text" };
import type { StreamMask } from "./stream-mask";

export type KernelLanguage = "python" | "javascript";

/** What a cell is doing or how it ended. `lost`: its kernel ended under it. */
export type CellExecution = "queued" | "running" | "completed" | "failed" | "timed_out" | "cancelled" | "lost";

/**
 * Where a cell's result is: a call waits for it (`attached`), none does (`detached`), it is on its way to the model as
 * a background result (`queued`), or the model has it (`delivered`).
 */
export type CellDelivery = "attached" | "detached" | "queued" | "delivered";

/** Cells of one session that run at the same time, over all its kernels; later ones wait their turn. */
export const MAX_RUNNING_CELLS = 4;
/** Delivered cells whose record is kept for a listing. */
const KEPT_CELLS = 50;
/** How long a kernel may take to start. Provisional. */
const START_LIMIT_MS = 30_000;
/** How long an interrupted cell may take to end before its kernel is ended instead. Provisional. */
const INTERRUPT_GRACE_MS = 2_000;
const PROCESS_OUTPUT_TAIL = 4_096;
/** 128 + SIGXCPU: the shell's status for a program the CPU limit ended. */
const CPU_LIMIT_EXIT = 152;

export interface KernelLimits {
	/** Memory each kernel process may allocate. */
	memoryMb: number;
	/** Processor time each kernel process may use before it is ended. */
	cpuSeconds: number;
}

/** What a later process of the session has to know to use no generation and no cell number twice. */
export interface KernelState {
	generations: Record<KernelLanguage, number>;
	/** Number of the newest cell. */
	cells: number;
}

export interface KernelHost {
	limits: KernelLimits;
	/** Working directory and environment of a kernel that starts now. */
	place(): { cwd: string; env: Record<string, string>; sessionId: string };
	/** Masks the run's secrets in one stream: a kernel process's output, or a cell's own; undefined without any. */
	mask(): StreamMask | undefined;
	/** Where an earlier process of the session left off. */
	resumed: KernelState | undefined;
	/** Keeps the state for a later process: before a cell's code is sent, and when a generation ends. */
	record(state: KernelState): void;
}

export interface KernelCell {
	readonly id: string;
	/** Submission order over the session's kernels. */
	readonly order: number;
	readonly language: KernelLanguage;
	readonly code: string;
	readonly timeoutMs: number;
	readonly sink: OutputSink;
	/** Masks what the cell itself prints: what its process prints in between must not part a secret. */
	readonly mask: StreamMask | undefined;
	readonly settled: PromiseWithResolvers<void>;
	/** It waits for earlier work of its message, such as a file it reads. */
	held: boolean;
	execution: CellExecution;
	delivery: CellDelivery;
	generation: number;
	/** The first cell of a generation that replaced another. */
	fresh: boolean;
	/** Its kernel has its code. */
	sent: boolean;
	startedAt?: number;
	endedAt?: number;
	/** Why the kernel ended under the cell, or could not start for it. */
	reason?: string;
	/** What it printed, from its end on. */
	output?: OutputSummary;
	/** How the cell is to be recorded once it ends, when something other than its own code ends it. */
	ending?: "timed_out" | "cancelled";
	deadline?: NodeJS.Timeout;
}

interface KernelEvents {
	output(cell: string, text: string): void;
	done(cell: string, ok: boolean): void;
	/** Output of the process itself, which no cell's own stream carried. */
	processOutput(text: string): void;
}

const PREFIX: Record<KernelLanguage, string> = { python: "py", javascript: "js" };

function program(language: KernelLanguage): { argv: string[]; env: Record<string, string> } {
	return language === "python"
		? { argv: ["python3", "-u", "-c", pythonKernel], env: {} }
		: // The runtime is a Bun program, so its own binary runs JavaScript wherever a run has no other.
			{ argv: [process.execPath, "-e", javascriptKernel], env: { BUN_BE_BUN: "1" } };
}

/**
 * Sets the limits on itself, then becomes the kernel. A limit the machine already holds lower stays. The soft limit of
 * processor time ends a program with a status that says so; the hard one follows for a program that ignores it.
 */
const LIMITED = 'ulimit -c 0; ulimit -S -t "$1"; ulimit -H -t "$(($1 + 60))"; ulimit -d "$2"; shift 2; exec "$@"';

/** One kernel process and its connection: one generation. */
class KernelProcess {
	readonly ready = Promise.withResolvers<void>();
	/** Settles once the program is gone, with why. */
	readonly ended: Promise<string>;
	/** It is up and takes cells; the ones before that wait for {@link ready}. */
	up = false;
	/** Why it takes no more cells. */
	ending: string | undefined;
	#socket: net.Socket | undefined;
	#pid: number | undefined;
	readonly #abort = new AbortController();
	readonly #events: KernelEvents;
	readonly #token = `lina-kernel-${crypto.randomUUID()}`;
	/**
	 * Ends a cell's part of the process's output. The kernel writes it on a line of its own, behind a CAN
	 * character: that ends a control sequence the cell left unfinished, which would take the mark along. Another
	 * follows, so that no secret that begins with a newline holds the mark's last one back.
	 */
	readonly #mark = `${this.#token}:`;
	/** Cells whose `done` came and whose mark did not, or the other way round. */
	readonly #half = new Map<string, boolean | undefined>();
	#held = "";
	/** Whether {@link #held} begins a line. */
	#lineStart = true;
	/** End of the process's output, masked. */
	#tail = "";
	readonly #mask: StreamMask | undefined;

	constructor(language: KernelLanguage, generation: number, host: KernelHost, events: KernelEvents) {
		this.#events = events;
		this.#mask = host.mask();
		this.ended = this.#run(language, generation, host);
	}

	async #run(language: KernelLanguage, generation: number, host: KernelHost): Promise<string> {
		const folder = await fs.mkdtemp(path.join(os.tmpdir(), "lina-kernel-"));
		const server = net.createServer(socket => {
			// The kernel is the one client: nothing else in the run gets to speak for it.
			server.close();
			this.#connected(socket);
		});
		const late = setTimeout(() => this.end("it did not start in time"), START_LIMIT_MS);
		void this.ready.promise.finally(() => clearTimeout(late)).catch(() => {});
		try {
			const listening = Promise.withResolvers<void>();
			server.once("error", listening.reject);
			server.listen(path.join(folder, "socket"), listening.resolve);
			await listening.promise;
			const { argv, env } = program(language);
			const { cwd, env: commandEnv, sessionId } = host.place();
			const { cpuSeconds, memoryMb } = host.limits;
			const command = quotePosixArgv([
				"/bin/sh",
				"-c",
				LIMITED,
				"kernel",
				String(cpuSeconds),
				String(memoryMb * 1024),
				...argv,
				path.join(folder, "socket"),
				this.#token,
			]);
			const result = await executeBash(`${command} 2>&1`, {
				cwd,
				env: { ...commandEnv, ...env },
				sessionKey: `${sessionId}:async:kernel-${language}-${generation}`,
				timeout: 0,
				signal: this.#abort.signal,
				resident: true,
				minimize: false,
				// Keeps the clean-up of control characters from taking the start of a secret along. The secret itself is masked
				// here, once the marks are out: one can hold the text of a short secret.
				mask: host.mask()?.unmasked,
				onChunk: text => this.#processOutput(text),
				chunkThrottleMs: 0,
			});
			// What looked like the start of a mark was the program's own.
			this.#told(this.#mask?.push(this.#held) ?? this.#held);
			this.#told(this.#mask?.pause() ?? "");
			return this.#cause(result, cpuSeconds);
		} finally {
			// The program is gone; what its cells started in its process group goes with it.
			this.#killGroup();
			server.close();
			this.ready.reject(new Error("the kernel did not start"));
			await fs.rm(folder, { recursive: true, force: true });
		}
	}

	#cause(result: BashResult, cpuSeconds: number): string {
		if (result.exitCode === undefined) return this.ending!;
		if (result.exitCode === CPU_LIMIT_EXIT) return `it used its ${cpuSeconds}s of processor time`;
		const said = this.#tail.trim();
		return `it exited with status ${result.exitCode}${said ? `:\n${said}` : ""}`;
	}

	#connected(socket: net.Socket): void {
		this.#socket = socket;
		let pending = "";
		socket.setEncoding("utf8");
		socket.on("data", (chunk: string) => {
			const lines = (pending + chunk).split("\n");
			pending = lines.pop()!;
			// Cells share the kernel's process, so one can write to this connection too.
			try {
				for (const line of lines) this.#frame(JSON.parse(line));
			} catch {
				// The error would quote what was written.
				this.end("its connection to the engine was corrupted");
			}
		});
		socket.on("error", () => {});
		// The connection says first that the kernel ended. The shell then gives its status, unless a process that left the
		// kernel's group holds the output open.
		socket.on("close", () => {
			this.ending ??= "its process ended";
			this.#killGroup();
			const held = setTimeout(() => this.#abort.abort(), INTERRUPT_GRACE_MS);
			void this.ended.catch(() => {}).then(() => clearTimeout(held));
		});
	}

	#frame(
		frame:
			| { type: "ready"; pid: number }
			| { type: "out"; id: string; text: string }
			| { type: "done"; id: string; ok: boolean },
	): void {
		if (frame.type === "ready") {
			this.#pid = frame.pid;
			this.up = true;
			this.ready.resolve();
		} else if (frame.type === "out") this.#events.output(frame.id, frame.text);
		else this.#part(frame.id, frame.ok);
	}

	/** A cell is done once both its `done` frame (`ok`) and the mark in the process's output have come. */
	#part(cell: string, ok: boolean | undefined): void {
		if (!this.#half.has(cell)) {
			this.#half.set(cell, ok);
			return;
		}
		const other = this.#half.get(cell);
		this.#half.delete(cell);
		this.#events.done(cell, (ok ?? other)!);
	}

	#processOutput(chunk: string): void {
		this.#held += chunk;
		for (;;) {
			const mark = this.#held.indexOf(this.#mark);
			const end = mark < 0 ? -1 : this.#held.indexOf("\n", mark);
			// Held back: a mark, or the start of one, whose rest is in a later chunk.
			const whole = mark < 0 ? this.#markStart() : mark;
			// The newline before a mark is the mark's. One that ended an earlier chunk is out already: a program's last line
			// must not wait, or what the cell prints next would join it.
			const text = this.#held.slice(0, mark > 0 && this.#held[mark - 1] === "\n" ? mark - 1 : whole);
			this.#told(this.#mask?.push(text) ?? text);
			if (end < 0) {
				if (whole > 0) this.#lineStart = this.#held[whole - 1] === "\n";
				this.#held = this.#held.slice(whole);
				return;
			}
			// The cell's part is complete, so nothing of it may wait for more.
			this.#told(this.#mask?.pause() ?? "");
			this.#part(this.#held.slice(mark + this.#mark.length, end), undefined);
			this.#held = this.#held.slice(end + 1);
			this.#lineStart = true;
		}
	}

	/** Where the start of a mark at the end of the held text begins, or its length. A mark stands on a line of its own. */
	#markStart(): number {
		const start = this.#held.length - overlap(this.#held, this.#mark);
		const atLineStart = start > 0 ? this.#held[start - 1] === "\n" : this.#lineStart;
		return atLineStart ? start : this.#held.length;
	}

	#told(text: string): void {
		if (text === "") return;
		this.#tail = (this.#tail + text).slice(-PROCESS_OUTPUT_TAIL);
		this.#events.processOutput(text);
	}

	run(cell: KernelCell): void {
		this.#socket!.write(`${JSON.stringify({ type: "run", id: cell.id, code: cell.code })}\n`);
	}

	interrupt(cell: KernelCell): void {
		this.#socket!.write(`${JSON.stringify({ type: "interrupt", id: cell.id })}\n`);
	}

	end(why: string): void {
		this.ending ??= why;
		this.#abort.abort();
	}

	/**
	 * Ends what is left in the group of a kernel that ended by itself. An aborted one is the shell's to end: it finds the
	 * children that left the group through their parent, so the kernel must not die before the shell has looked.
	 */
	#killGroup(): void {
		if (this.#pid === undefined || this.#abort.signal.aborted) return;
		try {
			process.kill(-this.#pid, "SIGKILL");
		} catch {
			// Nothing is left in the group.
		}
	}
}

/** Length of the longest end of `text` that starts `mark`. */
function overlap(text: string, mark: string): number {
	for (let length = Math.min(text.length, mark.length - 1); length > 0; length--) {
		if (mark.startsWith(text.slice(-length))) return length;
	}
	return 0;
}

/** The kernels of one session, and its cells. */
export class CodeKernels {
	readonly #host: KernelHost;
	readonly #processes = new Map<KernelLanguage, { process: KernelProcess; gone: Promise<void> }>();
	readonly #generations: Record<KernelLanguage, number>;
	/** Languages whose current generation replaced another and has run no cell yet. */
	readonly #replaced = new Set<KernelLanguage>();
	#cells: KernelCell[] = [];
	#count: number;
	#disposed = false;

	constructor(host: KernelHost) {
		this.#host = host;
		const { resumed } = host;
		this.#count = resumed?.cells ?? 0;
		this.#generations = { python: 1, javascript: 1 };
		if (!resumed) return;
		for (const language of ["python", "javascript"] as const) {
			this.#generations[language] = resumed.generations[language] + 1;
			this.#replaced.add(language);
		}
	}

	get cells(): readonly KernelCell[] {
		return this.#cells;
	}

	/** The generation the language's kernel is at: the one that runs, or the one the next cell starts. */
	generation(language: KernelLanguage): number {
		return this.#generations[language];
	}

	running(language: KernelLanguage): boolean {
		return this.#processes.has(language);
	}

	/** Takes a cell in. It starts when there is room and `after`, if given, has settled. */
	submit(
		language: KernelLanguage,
		code: string,
		timeoutMs: number,
		sink: OutputSink,
		after?: Promise<void>,
	): KernelCell {
		if (this.#disposed) throw new Error("the session is ending");
		const order = ++this.#count;
		const cell: KernelCell = {
			id: `${PREFIX[language]}-${order}`,
			order,
			language,
			code,
			timeoutMs,
			sink,
			mask: this.#host.mask(),
			settled: Promise.withResolvers<void>(),
			held: after !== undefined,
			execution: "queued",
			delivery: "attached",
			generation: this.#generations[language],
			fresh: false,
			sent: false,
		};
		const delivered = this.#cells.filter(other => other.delivery === "delivered");
		const dropped = new Set(delivered.slice(0, -KEPT_CELLS));
		this.#cells = [...this.#cells.filter(other => !dropped.has(other)), cell];
		after?.then(
			() => {
				cell.held = false;
				this.#startNext();
			},
			() => this.cancel(cell),
		);
		this.#startNext();
		return cell;
	}

	/** Ends a cell. A kernel that does not let go of it in time is ended with it. */
	async cancel(cell: KernelCell, ending: "timed_out" | "cancelled" = "cancelled"): Promise<void> {
		if (cell.execution === "queued") {
			cell.ending = ending;
			await this.#settle(cell, ending);
		} else if (cell.execution === "running") {
			cell.ending ??= ending;
			const { process } = this.#processes.get(cell.language)!;
			// A cell the kernel has not been sent yet is just not sent. JavaScript has no way to interrupt a function, so
			// only the end of its kernel ends a cell.
			if (!cell.sent) await this.#settle(cell, ending);
			else if (cell.language === "javascript") process.end(`${cell.id} had to be stopped`);
			else {
				process.interrupt(cell);
				const late = setTimeout(() => process.end(`${cell.id} did not stop when interrupted`), INTERRUPT_GRACE_MS);
				void cell.settled.promise.then(() => clearTimeout(late));
			}
		}
		await cell.settled.promise;
	}

	/** Ends the language's kernel, with its running cells, so the next cell starts a new generation. */
	async restart(language: KernelLanguage): Promise<number> {
		const current = this.#processes.get(language);
		if (current) {
			current.process.end("it was restarted");
			await current.gone;
		} else this.#replace(language);
		return this.#generations[language];
	}

	/** Ends every kernel and cell. Settles once the shell has ended what they started: the engine must not exit before. */
	async dispose(): Promise<void> {
		this.#disposed = true;
		const open = [...this.#processes.values()];
		for (const { process } of open) process.end("the session ended");
		for (const cell of this.#cells) if (cell.execution === "queued") void this.cancel(cell);
		if (open.length === 0) return;
		await Promise.all(open.map(({ gone }) => gone));
		await drainAbortedShells(this.#host.place().sessionId);
	}

	#on(language: KernelLanguage): KernelCell[] {
		return this.#cells.filter(cell => cell.language === language && cell.execution === "running");
	}

	#startNext(): void {
		if (this.#disposed) return;
		let room = MAX_RUNNING_CELLS - this.#cells.filter(cell => cell.execution === "running").length;
		for (const cell of this.#cells) {
			if (room === 0) return;
			if (cell.execution !== "queued" || cell.held || this.#processes.get(cell.language)?.process.ending) continue;
			room--;
			this.#start(cell);
		}
	}

	#start(cell: KernelCell): void {
		const { language } = cell;
		cell.execution = "running";
		cell.startedAt = Date.now();
		cell.generation = this.#generations[language];
		cell.fresh = this.#replaced.delete(language);
		this.#record();
		cell.deadline = setTimeout(() => void this.cancel(cell, "timed_out"), cell.timeoutMs);
		const { process } = this.#processes.get(language) ?? this.#open(language);
		process.ready.promise.then(
			() => {
				if (cell.execution !== "running" || process.ending) return;
				cell.sent = true;
				process.run(cell);
			},
			// The kernel's end settles the cell.
			() => {},
		);
	}

	#open(language: KernelLanguage): { process: KernelProcess; gone: Promise<void> } {
		const process = new KernelProcess(language, this.#generations[language], this.#host, {
			output: (id, text) => {
				const cell = this.#cells.find(printing => printing.id === id);
				cell?.sink.push(cell.mask?.push(text) ?? text);
			},
			done: (id, ok) => {
				const cell = this.#on(language).find(running => running.id === id);
				if (cell) void this.#settle(cell, cell.ending ?? (ok ? "completed" : "failed"));
			},
			// Only the kernel's oldest running cell can be taken for its writer, and it is the writer when it is alone.
			processOutput: text => this.#on(language)[0]?.sink.push(text),
		});
		const gone = process.ended
			.catch(error => (error instanceof Error ? error.message : String(error)))
			.then(reason => this.#ended(language, reason));
		const opened = { process, gone };
		this.#processes.set(language, opened);
		return opened;
	}

	#ended(language: KernelLanguage, reason: string): void {
		this.#processes.delete(language);
		this.#replace(language);
		for (const cell of this.#on(language)) {
			cell.reason = reason;
			void this.#settle(cell, cell.ending ?? "lost");
		}
		this.#startNext();
	}

	#replace(language: KernelLanguage): void {
		this.#generations[language]++;
		this.#replaced.add(language);
		// The end of the session ends its kernels too; the process that takes it up counts that one itself.
		if (!this.#disposed) this.#record();
	}

	#record(): void {
		this.#host.record({ generations: { ...this.#generations }, cells: this.#count });
	}

	async #settle(cell: KernelCell, execution: CellExecution): Promise<void> {
		clearTimeout(cell.deadline);
		cell.execution = execution;
		cell.endedAt = Date.now();
		this.#startNext();
		cell.sink.push(cell.mask?.pause() ?? "");
		cell.output = await cell.sink.dump();
		await cell.sink.dispose();
		cell.settled.resolve();
	}
}
