/** `lina-agent-runtime lina` frame loop entry point (docs/core/engine.md). */
import * as fs from "node:fs";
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
	sendFrame({
		type: "error",
		name: error instanceof FrameError ? error.errorName : "failed",
		message: error instanceof Error ? error.message : String(error),
	});
	process.exit(1);
}

const HASH_CHUNK_BYTES = 1024 * 1024;

function engineBuild(): string | undefined {
	if (!isCompiledBinary()) return undefined;
	// On Linux the installation path may already point at the next release; hash the running fd directly with no cache.
	const executable = process.platform === "linux" ? "/proc/self/exe" : process.execPath;
	const hash = new Bun.CryptoHasher("sha256");
	const buf = Buffer.allocUnsafe(HASH_CHUNK_BYTES);
	const fd = fs.openSync(executable, "r");
	try {
		for (;;) {
			const n = fs.readSync(fd, buf, 0, HASH_CHUNK_BYTES, null);
			if (n === 0) break;
			hash.update(n === HASH_CHUNK_BYTES ? buf : buf.subarray(0, n));
		}
	} finally {
		fs.closeSync(fd);
	}
	return `${VERSION}+sha256:${hash.digest("hex")}`;
}

export async function runLinaAgentRuntime(): Promise<void> {
	let engine: Engine | undefined;
	try {
		process.env.PI_NOTIFICATIONS = "off";
		sendFramesTo(moveFramesOffStdout());
		// Run home setup and eager imports before `hello` so no startup work or cold RSS shifts into turn 1;
		// defer throwing setup errors until after `hello` to preserve the baseline frame sequence.
		const home = launchedHome();
		let setupError: unknown;
		let hasSetupError = false;
		try {
			if (!home) throw new FrameError("failed", "LINA_AGENT_RUNTIME_HOME is not set");
			setLogsDir(path.join(home, "logs"));
			process.env.XDG_STATE_HOME = prepareState(home);
			setAgentDir(home);
			disableDocumentCache();
			logRejectedRequestMetadataOnly();
			useOwnBlobsDir(home);
		} catch (error) {
			setupError = error;
			hasSetupError = true;
		}
		const build = engineBuild();
		// Cold compiled starts decompress the embedded native addon into a large temporary buffer;
		// reclaim it once before `hello` when RSS spiked above warm size.
		if (isCompiledBinary() && process.memoryUsage.rss() > 200 * 1024 * 1024) Bun.gc(true);
		sendFrame({ type: "hello", version: PROTOCOL_VERSION, build });
		if (hasSetupError) throw setupError;
		const readyHome = home!;
		const decoder = new TextDecoder();
		const stored: string[] = [];
		for await (const bytes of readLines(Bun.stdin.stream())) {
			const frame = parseCoreFrame(decoder.decode(bytes));
			if (frame.type === "line") {
				if (engine) throw new FrameError("malformed", "a line came after open");
				stored.push(frame.line);
			} else if (frame.type === "open") {
				if (engine) throw new FrameError("malformed", "a session is already open");
				engine = await Engine.start(frame, readyHome, stored);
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
