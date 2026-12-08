/**
 * The core is the only store of a session's lines. The engine keeps the session in memory so the
 * session code can read it, and hands every change to the core as a frame before it applies it.
 *
 * The engine's session code writes a long image as a `blob:` reference to a file in the engine's home. The core
 * must not depend on that folder, so the lines it gets hold the bytes. The copy in memory stays as the session
 * code wrote it: the session code counts its bytes.
 */
import { BLOB_PREFIX } from "@oh-my-pi/pi-ai/utils/blob-ref";
import { getBlobsDir } from "@oh-my-pi/pi-utils";
import { BlobStore } from "../packages/coding-agent/src/session/blob-store";
import type { FileEntry } from "../packages/coding-agent/src/session/session-entries";
import { resolveBlobRefsInEntriesSync } from "../packages/coding-agent/src/session/session-loader";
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
	/** What the core got for each line that held a reference, so a later write needs no file again. */
	readonly #inlined = new Map<string, string>();
	readonly #blobs = new BlobStore(getBlobsDir());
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

	/** `line` as the core gets it. */
	#inline(line: string): string {
		if (!line.includes(BLOB_PREFIX)) return line;
		let inlined = this.#inlined.get(line);
		if (inlined === undefined) {
			const entry = JSON.parse(line) as FileEntry;
			resolveBlobRefsInEntriesSync([entry], this.#blobs);
			inlined = JSON.stringify(entry);
			this.#inlined.set(line, inlined);
		}
		return inlined;
	}

	override appendSync(path: string, chunk: string): void {
		if (!isSessionFile(path)) {
			super.appendSync(path, chunk);
			return;
		}
		const sent: string[] = [];
		try {
			for (const line of linesOf(chunk)) {
				const inlined = this.#inline(line);
				this.#send({ type: "line", line: inlined });
				this.#held.push(inlined);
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
		const inlined = lines.map(line => this.#inline(line));
		let from = 0;
		while (from < inlined.length && from < this.#held.length && inlined[from] === this.#held[from]) from++;
		if (from < inlined.length || from < this.#held.length) {
			this.#send({ type: "rewrite", from, lines: inlined.slice(from), size: sizeOf(inlined) });
			this.#held = inlined;
		}
		super.writeTextSync(path, contentOf(lines));
	}

	override async updateSessionTitle(path: string, update: SessionTitleUpdate): Promise<void> {
		this.writeTextSync(path, overlayTitleSlotContent(this.readTextSync(path), update));
	}
}
