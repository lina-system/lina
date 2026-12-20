/** `lina-agent-runtime lina` frame loop entry point (docs/core/engine.md). */
import * as path from "node:path";
import { logRejectedRequestMetadataOnly } from "@lina-agent-runtime/ai/utils/http-inspector";
import { VERSION, setAgentDir, setLogsDir } from "@lina-agent-runtime/utils/dirs";
import { isCompiledBinary, launchedHome } from "@lina-agent-runtime/utils/env";
import { readLines } from "@lina-agent-runtime/utils/stream";
import { disableDocumentCache } from "../packages/coding-agent/src/utils/markit";
import { useOwnBlobsDir } from "./blobs";
import { moveFramesOffStdout } from "./channel";
import { FrameError, PROTOCOL_VERSION, parseCoreFrame, sendFrame, sendFramesTo } from "./frames";
import { Engine } from "./host";
import { prepareState } from "./state";

function fail(error: unknown): never {
	sendFrame({ type: "error", name: error instanceof FrameError ? error.errorName : "failed", message: error instanceof Error ? error.message : String(error) });
	process.exit(1);
}

async function engineBuild(): Promise<string | undefined> {
	if (!isCompiledBinary()) return undefined;
	// On Linux the installation path may already point at the next release.
	const executable = process.platform === "linux" ? "/proc/self/exe" : process.execPath;
	const hash = new Bun.CryptoHasher("sha256");
	for await (const chunk of Bun.file(executable).stream()) hash.update(chunk);
	return `${VERSION}+sha256:${hash.digest("hex")}`;
}

export async function runLinaAgentRuntime(): Promise<void> {
	let engine: Engine | undefined;
	try {
		process.env.PI_NOTIFICATIONS = "off";
		sendFramesTo(moveFramesOffStdout());
		sendFrame({ type: "hello", version: PROTOCOL_VERSION, build: await engineBuild() });
		const home = launchedHome();
		if (!home) throw new FrameError("failed", "LINA_AGENT_RUNTIME_HOME is not set");
		setLogsDir(path.join(home, "logs"));
		process.env.XDG_STATE_HOME = prepareState(home);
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
