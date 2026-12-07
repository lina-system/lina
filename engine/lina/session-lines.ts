/**
 * The core is the only store of a session's lines. The engine keeps the session in memory so the
 * session code can read it, and hands every change to the core as a frame before it applies it.
 */
import {
	MemorySessionStorage,
	SessionWriteConflictError,
	type SessionStorageWriteOptions,
} from "../packages/coding-agent/src/session/session-storage";
import { overlayTitleSlotContent, type SessionTitleUpdate } from "../packages/coding-agent/src/session/session-title-slot";
import { type EngineFrame, sendFrame } from "./frames";

/** The text of each line in `chunk`, without its newline. */
function linesOf(chunk: string): string[] {
	return chunk.split("\n").filter(line => line.length > 0);
}

function contentOf(lines: readonly string[]): string {
	return lines.map(line => `${line}\n`).join("");
}

/** Bytes of the session as the core counts them: each line and its newline. */
function sizeOf(lines: readonly string[]): number {
	return lines.reduce((size, line) => size + Buffer.byteLength(line, "utf8") + 1, 0);
}

/** The session is the journal; the storage also holds the files the session code keeps beside it (a draft, a marker). */
function isSessionFile(path: string): boolean {
	return path.endsWith(".jsonl");
}

export class FrameSessionStorage extends MemorySessionStorage {
	/** The lines the core holds, in order: what was written to the pipe, and the authority for what to send next. */
	#held: string[] = [];
	readonly #send: (frame: EngineFrame) => void;

	/** `send` is where the frames go; a test reads them without a pipe. */
	constructor(send: (frame: EngineFrame) => void = sendFrame) {
		super();
		this.#send = send;
	}

	/** Makes `lines`, which the core sent, the session at `path`. Nothing goes back to the core. */
	seed(path: string, lines: readonly string[]): void {
		this.#held = [...lines];
		super.writeTextSync(path, contentOf(lines));
	}

	override appendSync(path: string, chunk: string): void {
		if (!isSessionFile(path)) {
			super.appendSync(path, chunk);
			return;
		}
		const sent: string[] = [];
		try {
			for (const line of linesOf(chunk)) {
				this.#send({ type: "line", line });
				this.#held.push(line);
				sent.push(line);
			}
		} finally {
			super.appendSync(path, contentOf(sent));
		}
	}

	/**
	 * Every whole-content write of the session, whatever path it takes (an atomic write, a title update,
	 * a write at the path a move chose): the core is told the lines from the first one that differs.
	 * Any other file stays in memory: an empty marker sent as a rewrite would delete every row.
	 */
	override writeTextSync(path: string, content: string, options?: SessionStorageWriteOptions): void {
		if (!isSessionFile(path)) {
			super.writeTextSync(path, content, options);
			return;
		}
		const actualSize = this.existsSync(path) ? this.statSync(path).size : null;
		if (options?.expectedSize !== undefined && actualSize !== options.expectedSize) {
			throw new SessionWriteConflictError(path, options.expectedSize, actualSize);
		}
		const lines = linesOf(content);
		let from = 0;
		while (from < lines.length && from < this.#held.length && lines[from] === this.#held[from]) from++;
		if (from < lines.length || from < this.#held.length) {
			this.#send({ type: "rewrite", from, lines: lines.slice(from), size: sizeOf(lines) });
			this.#held = lines;
		}
		super.writeTextSync(path, contentOf(lines));
	}

	override async updateSessionTitle(path: string, update: SessionTitleUpdate): Promise<void> {
		this.writeTextSync(path, overlayTitleSlotContent(this.readTextSync(path), update));
	}
}
