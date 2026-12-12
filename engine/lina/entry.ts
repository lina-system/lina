/** `lina-engine lina` frame loop entry point (docs/core/engine.md). */
import * as fs from "node:fs";
import * as path from "node:path";
import { logRejectedRequestMetadataOnly } from "@oh-my-pi/pi-ai/utils/http-inspector";
import { setAgentDir, setLogsDir } from "@oh-my-pi/pi-utils/dirs";
import { readLines } from "@oh-my-pi/pi-utils/stream";
import { disableDocumentCache } from "../packages/coding-agent/src/utils/markit";
import { useOwnBlobsDir } from "./blobs";
import { moveFramesOffStdout } from "./channel";
import { FrameError, PROTOCOL_VERSION, parseCoreFrame, sendFrame, sendFramesTo } from "./frames";
import { Engine } from "./host";

function fail(error: unknown): never {
	sendFrame({ type: "error", name: error instanceof FrameError ? error.errorName : "failed", message: error instanceof Error ? error.message : String(error) });
	process.exit(1);
}

export async function runLinaEngine(): Promise<void> {
	let engine: Engine | undefined;
	try {
		process.env.PI_NOTIFICATIONS = "off";
		sendFramesTo(moveFramesOffStdout());
		sendFrame({ type: "hello", version: PROTOCOL_VERSION });
		const home = process.env.LINA_ENGINE_HOME;
		if (!home) throw new FrameError("failed", "LINA_ENGINE_HOME is not set");
		setLogsDir(path.join(home, "logs"));
		const state = path.join(home, "state");
		fs.mkdirSync(path.join(state, "omp"), { recursive: true });
		process.env.XDG_STATE_HOME = state;
		setAgentDir(home);
		disableDocumentCache();
		logRejectedRequestMetadataOnly();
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
			} else if (engine) engine.handle(frame);
			else throw new FrameError("malformed", `frame "${frame.type}" came before open`);
		}
		await engine?.close();
	} catch (error) {
		await engine?.endMcp();
		fail(error);
	}
	process.exit(0);
}
