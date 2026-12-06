/**
 * `lina-engine lina`: the engine as one process of the core's session (docs/core/engine.md).
 * Frames come in on stdin and go out on stdout; settings, prompt, tools and models all arrive in
 * the `open` frame, so nothing is read from the user's home folder.
 *
 * The engine's modules are imported only after the agent directory points at LINA_ENGINE_HOME:
 * some of them read a `.env` from the agent directory when they load.
 */
import * as path from "node:path";
import { setAgentDir } from "@oh-my-pi/pi-utils/dirs";
import { setTransports } from "@oh-my-pi/pi-utils/logger";
import { readLines } from "@oh-my-pi/pi-utils/stream";
import { FrameError, PROTOCOL_VERSION, parseCoreFrame, sendFrame } from "./frames";
import type { Engine } from "./host";

/** Stdout is the protocol channel: whatever else prints goes to stderr, which is not read as frames. */
function keepStdoutForFrames(): void {
	process.env.PI_NOTIFICATIONS = "off";
	const toStderr = (chunk: string | Uint8Array): boolean => process.stderr.write(chunk);
	process.stdout.write = toStderr as typeof process.stdout.write;
	console.log = console.info = console.debug = console.error;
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
	keepStdoutForFrames();
	sendFrame({ type: "hello", version: PROTOCOL_VERSION });
	try {
		const home = process.env.LINA_ENGINE_HOME;
		if (!home) throw new FrameError("failed", "LINA_ENGINE_HOME is not set");
		setAgentDir(home);
		// The logger's default folder is under the user's home; its records stay with the rest of the state.
		setTransports({ file: path.join(home, "logs") });
		const { Engine: EngineClass } = await import("./host");
		let engine: Engine | undefined;
		for await (const bytes of readLines(Bun.stdin.stream())) {
			const frame = parseCoreFrame(new TextDecoder().decode(bytes));
			if (frame.type === "open") {
				if (engine) throw new FrameError("malformed", "a session is already open");
				engine = await EngineClass.start(frame, home);
			} else if (engine) {
				engine.handle(frame);
			} else {
				throw new FrameError("malformed", `frame "${frame.type}" came before open`);
			}
		}
		await engine?.close();
	} catch (error) {
		fail(error);
	}
	process.exit(0);
}
