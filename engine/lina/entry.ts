/**
 * `lina-engine lina`: the engine as one process of the core's session (docs/core/engine.md).
 * Frames come in on stdin and go out on stdout; settings, prompt, tools and models all arrive in
 * the `open` frame, so nothing is read from the user's home folder.
 */
import * as fs from "node:fs";
import * as path from "node:path";
import { setAgentDir, setLogsDir } from "@oh-my-pi/pi-utils/dirs";
import { readLines } from "@oh-my-pi/pi-utils/stream";
import { useOwnBlobsDir } from "./blobs";
import { moveFramesOffStdout } from "./channel";
import { FrameError, PROTOCOL_VERSION, parseCoreFrame, sendFrame, sendFramesTo } from "./frames";
import { Engine } from "./host";

/** Whatever else prints, in this thread or any other, goes to stderr, which is not read as frames. */
function keepStdoutForFrames(): void {
	process.env.PI_NOTIFICATIONS = "off";
	sendFramesTo(moveFramesOffStdout());
}

function fail(error: unknown): never {
	if (error instanceof FrameError) {
		sendFrame({ type: "error", name: error.errorName, message: error.message });
	} else {
		sendFrame({ type: "error", name: "failed", message: error instanceof Error ? error.message : String(error) });
	}
	process.exit(1);
}

export async function runLinaEngine(): Promise<void> {
	let engine: Engine | undefined;
	try {
		keepStdoutForFrames();
		sendFrame({ type: "hello", version: PROTOCOL_VERSION });
		const home = process.env.LINA_ENGINE_HOME;
		if (!home) throw new FrameError("failed", "LINA_ENGINE_HOME is not set");
		setLogsDir(path.join(home, "logs"));
		// A session lease goes to `run/session-owners` under the home folder unless XDG_STATE_HOME holds an
		// `omp` folder, which the engine's own state folder does.
		const state = path.join(home, "state");
		fs.mkdirSync(path.join(state, "omp"), { recursive: true });
		process.env.XDG_STATE_HOME = state;
		setAgentDir(home);
		useOwnBlobsDir(home);
		const stored: string[] = [];
		for await (const bytes of readLines(Bun.stdin.stream())) {
			const frame = parseCoreFrame(new TextDecoder().decode(bytes));
			if (frame.type === "line") {
				if (engine) throw new FrameError("malformed", "a line came after open");
				stored.push(frame.line);
			} else if (frame.type === "open") {
				if (engine) throw new FrameError("malformed", "a session is already open");
				engine = await Engine.start(frame, home, stored);
			} else if (engine) {
				engine.handle(frame);
			} else {
				throw new FrameError("malformed", `frame "${frame.type}" came before open`);
			}
		}
		await engine?.close();
	} catch (error) {
		// Before the `error` frame: the core kills the engine as soon as it reads one.
		await engine?.endMcp();
		fail(error);
	}
	process.exit(0);
}
