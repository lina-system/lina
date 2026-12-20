/** In-memory session storage that mirrors every `.jsonl` append or rewrite to core frames. */
import { BLOB_PREFIX } from "@lina-agent-runtime/ai/utils/blob-ref";
import { getBlobsDir } from "@lina-agent-runtime/utils";
import { BlobStore } from "../packages/coding-agent/src/session/blob-store";
import type { FileEntry } from "../packages/coding-agent/src/session/session-entries";
import { resolveBlobRefsInEntriesSync } from "../packages/coding-agent/src/session/session-loader";
import { MemorySessionStorage, SessionWriteConflictError, type SessionStorageWriteOptions } from "../packages/coding-agent/src/session/session-storage";
import { overlayTitleSlotContent, type SessionTitleUpdate } from "../packages/coding-agent/src/session/session-title-slot";
import { type EngineFrame, sendFrame } from "./frames";

const linesOf = (chunk: string) => chunk.split("\n").filter(line => line.length > 0);
const contentOf = (lines: readonly string[]) => lines.map(line => `${line}\n`).join("");

export class FrameSessionStorage extends MemorySessionStorage {
	#held: string[] = [];
	readonly #inlined = new Map<string, string>();
	readonly #blobs = new BlobStore(getBlobsDir());
	readonly #send: (frame: EngineFrame) => void;
	constructor(send: (frame: EngineFrame) => void = sendFrame) { super(); this.#send = send; }

	seed(path: string, lines: readonly string[]): void { this.#held = [...lines]; super.writeTextSync(path, contentOf(lines)); }

	#inline(line: string): string {
		if (!line.includes(BLOB_PREFIX)) return line;
		let inlined = this.#inlined.get(line);
		if (inlined === undefined) {
			const entry = JSON.parse(line) as FileEntry;
			resolveBlobRefsInEntriesSync([entry], this.#blobs);
			this.#inlined.set(line, (inlined = JSON.stringify(entry)));
		}
		return inlined;
	}

	override appendSync(path: string, chunk: string): void {
		if (!path.endsWith(".jsonl")) return super.appendSync(path, chunk);
		const sent: string[] = [];
		try {
			for (const line of linesOf(chunk)) {
				const inlined = this.#inline(line);
				this.#send({ type: "line", line: inlined });
				this.#held.push(inlined);
				sent.push(line);
			}
		} finally { super.appendSync(path, contentOf(sent)); }
	}

	override writeTextSync(path: string, content: string, options?: SessionStorageWriteOptions): void {
		if (!path.endsWith(".jsonl")) return super.writeTextSync(path, content, options);
		const actualSize = this.existsSync(path) ? this.statSync(path).size : null;
		if (options?.expectedSize !== undefined && actualSize !== options.expectedSize) throw new SessionWriteConflictError(path, options.expectedSize, actualSize);
		const lines = linesOf(content);
		const inlined = lines.map(line => this.#inline(line));
		let from = 0;
		while (from < inlined.length && from < this.#held.length && inlined[from] === this.#held[from]) from++;
		if (from < inlined.length || from < this.#held.length) {
			const size = inlined.reduce((acc, line) => acc + Buffer.byteLength(line, "utf8") + 1, 0);
			this.#send({ type: "rewrite", from, lines: inlined.slice(from), size });
			this.#held = inlined;
		}
		super.writeTextSync(path, contentOf(lines));
	}

	override async updateSessionTitle(path: string, update: SessionTitleUpdate): Promise<void> {
		this.writeTextSync(path, overlayTitleSlotContent(this.readTextSync(path), update));
	}
}
