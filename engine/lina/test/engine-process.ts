/**
 * Drives the real `lina` entry as a child process over frames, the way the core does: a cleared
 * environment, a home folder of its own and LINA_ENGINE_HOME beside it.
 */
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { onTestFinished } from "bun:test";
import { readLines } from "@oh-my-pi/pi-utils/stream";
import { outboundAtRecorder, type Recorder } from "./recorder";

const CLI = path.join(import.meta.dir, "..", "..", "packages", "coding-agent", "src", "cli.ts");

export type Frame = { type: string } & Record<string, unknown>;

export interface Layout {
	root: string;
	home: string;
	engineHome: string;
	project: string;
	tmp: string;
}

export async function makeLayout(): Promise<Layout> {
	const root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-frames-")));
	// Left behind, these filled a temp disk.
	onTestFinished(() => fs.rm(root, { recursive: true, force: true, maxRetries: 3 }));
	const layout = {
		root,
		home: path.join(root, "home"),
		engineHome: path.join(root, "engine-home"),
		project: path.join(root, "project"),
		tmp: path.join(root, "tmp"),
	};
	for (const dir of [layout.home, layout.engineHome, layout.project, layout.tmp]) await fs.mkdir(dir);
	return layout;
}

export function modelSpec(recorder: Recorder, overrides: Record<string, unknown> = {}): Record<string, unknown> {
	return {
		id: "recorded-model",
		api: "openai-completions",
		base_url: `${recorder.origin}/v1`,
		api_key: "invented-key",
		context_window: 32000,
		max_output: 4096,
		reasoning: false,
		images: false,
		...overrides,
	};
}

export function openFrame(recorder: Recorder, overrides: Record<string, unknown> = {}): Frame {
	return {
		type: "open",
		version: 1,
		system_prompt: "You are the build helper.",
		tools: [],
		models: [modelSpec(recorder)],
		model: "recorded-model",
		effort: "none",
		session: "conversation-1",
		mcp_servers: [],
		...overrides,
	};
}

export class EngineProcess {
	readonly seen: Frame[] = [];
	/** What this stand-in for the core answers a `mask` with; unset, it answers none. By default the texts as they came. */
	masks: ((texts: string[]) => string[]) | undefined = texts => texts;
	readonly #child: Bun.Subprocess<"pipe", "pipe", "pipe">;
	readonly #waiting: Array<() => void> = [];
	#cursor = 0;
	#stderr = "";

	/** `env` entries override the defaults; an `undefined` value removes one. */
	constructor(
		layout: Layout,
		recorder: Recorder,
		env: Record<string, string | undefined> = {},
		options: { preload?: string } = {},
	) {
		const merged: Record<string, string | undefined> = {
			PATH: process.env.PATH,
			HOME: layout.home,
			TMPDIR: layout.tmp,
			// The bun runtime that runs the source caches under HOME; the shipped binary does not.
			BUN_INSTALL_CACHE_DIR: path.join(layout.tmp, "bun-install"),
			BUN_RUNTIME_TRANSPILER_CACHE_PATH: path.join(layout.tmp, "bun-transpiler"),
			LINA_ENGINE_HOME: layout.engineHome,
			...outboundAtRecorder(recorder),
			...env,
		};
		const child = Bun.spawn(["bun", ...(options.preload ? ["--preload", options.preload] : []), CLI, "lina"], {
			cwd: layout.project,
			env: Object.fromEntries(Object.entries(merged).filter(([, value]) => value !== undefined)) as Record<
				string,
				string
			>,
			stdin: "pipe",
			stdout: "pipe",
			stderr: "pipe",
		});
		this.#child = child;
		void this.#pump(child.stdout);
		void (async () => {
			for await (const chunk of child.stderr) this.#stderr += new TextDecoder().decode(chunk);
		})();
	}

	async #pump(stdout: ReadableStream<Uint8Array>): Promise<void> {
		for await (const bytes of readLines(stdout)) {
			const frame = JSON.parse(new TextDecoder().decode(bytes)) as Frame;
			this.seen.push(frame);
			if (frame.type === "mask" && this.masks) {
				this.send({ type: "masked", id: frame.id, texts: this.masks(frame.texts as string[]) });
			}
			for (const wake of this.#waiting.splice(0)) wake();
		}
		for (const wake of this.#waiting.splice(0)) wake();
	}

	get stderr(): string {
		return this.#stderr;
	}

	/** Writes one line, which need not be a frame. */
	sendLine(line: string): void {
		this.#child.stdin.write(`${line}\n`);
		this.#child.stdin.flush();
	}

	send(frame: Frame): void {
		this.sendLine(JSON.stringify(frame));
	}

	endInput(): void {
		this.#child.stdin.end();
	}

	get pid(): number {
		return this.#child.pid;
	}

	get exited(): Promise<number> {
		return this.#child.exited;
	}

	/** The next frame not yet taken, waiting for it. */
	async next(timeoutMs = 60_000): Promise<Frame> {
		const deadline = Date.now() + timeoutMs;
		while (this.#cursor >= this.seen.length) {
			const left = deadline - Date.now();
			if (left <= 0) {
				throw new Error(`no frame in ${timeoutMs} ms; seen ${JSON.stringify(this.seen)}\nstderr: ${this.#stderr}`);
			}
			const woke = Promise.withResolvers<void>();
			this.#waiting.push(woke.resolve);
			await Promise.race([woke.promise, Bun.sleep(left)]);
		}
		return this.seen[this.#cursor++]!;
	}

	/** Takes frames until one has this type and returns it; the frames before it stay in `seen`. */
	async nextOfType(type: string, timeoutMs = 60_000): Promise<Frame> {
		for (;;) {
			const frame = await this.next(timeoutMs);
			if (frame.type === type) return frame;
		}
	}

	/** Takes frames until `settled`, answering nothing. */
	async untilSettled(timeoutMs = 60_000): Promise<Frame> {
		return this.nextOfType("settled", timeoutMs);
	}

	kill(): void {
		this.#child.kill();
	}
}
