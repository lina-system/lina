/**
 * The session lives in memory and every line it gains goes to the core at once as a `line` frame:
 * the core keeps the session, the engine keeps nothing on disk.
 */
import {
	MemorySessionStorage,
	type SessionStorageWriteOptions,
} from "../packages/coding-agent/src/session/session-storage";
import { sendFrame } from "./frames";

/** The text of each line in `chunk`, without its newline. */
function linesOf(chunk: string): string[] {
	return chunk.split("\n").filter(line => line.length > 0);
}

export class FrameSessionStorage extends MemorySessionStorage {
	override appendSync(path: string, chunk: string): void {
		super.appendSync(path, chunk);
		for (const line of linesOf(chunk)) sendFrame({ type: "line", line });
	}

	override writeTextSync(path: string, content: string, options?: SessionStorageWriteOptions): void {
		const hadLines = this.existsSync(path) && this.statSync(path).size > 0;
		super.writeTextSync(path, content, options);
		if (!hadLines) {
			// The session's first write: header and the entries so far, none of them sent yet.
			for (const line of linesOf(content)) sendFrame({ type: "line", line });
			return;
		}
		// Version 1 has no frame that replaces lines the core already holds. Stdout carries
		// frames only, so the divergence is reported on stderr.
		process.stderr.write("lina-engine: the session was rewritten in memory; the core's copy is not updated\n");
	}
}
