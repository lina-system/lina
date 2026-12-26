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
import { type CoreFrame, FrameError, PROTOCOL_VERSION, parseCoreFrame, sendFrame, sendFramesTo } from "./frames";
import { Engine } from "./host";
import { prepareState } from "./state";

type FollowingFrame = Exclude<CoreFrame, { type: "open" | "line" }>;

export function stopStartupQueue(queued: readonly FollowingFrame[]): {
	dropped: number;
	steeredAcks: string[];
	kept: FollowingFrame[];
} {
	let dropped = 0;
	const steeredAcks: string[] = [];
	const kept: FollowingFrame[] = [];
	for (const pending of queued) {
		if (pending.type === "say" || pending.type === "retry" || pending.type === "note") {
			dropped++;
			if (pending.type === "say" && pending.ack !== undefined) {
				steeredAcks.push(pending.ack);
			}
		} else {
			kept.push(pending);
		}
	}
	return { dropped, steeredAcks, kept };
}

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
		const lines = readLines(Bun.stdin.stream())[Symbol.asyncIterator]();
		let openFrame: Extract<CoreFrame, { type: "open" }> | undefined;
		for (;;) {
			const next = await lines.next();
			if (next.done) return process.exit(0);
			const frame = parseCoreFrame(decoder.decode(next.value));
			if (frame.type === "line") {
				stored.push(frame.line);
			} else if (frame.type === "open") {
				openFrame = frame;
				break;
			} else {
				throw new FrameError("malformed", `frame "${frame.type}" came before open`);
			}
		}

		const startAbort = new AbortController();
		const queued: FollowingFrame[] = [];
		let startupEof = false;
		let startupError: unknown;
		const reader = (async () => {
			try {
				for (;;) {
					const next = await lines.next();
					if (next.done) {
						if (!engine) {
							startupEof = true;
							startAbort.abort(new Error("input closed"));
						}
						return;
					}
					const frame = parseCoreFrame(decoder.decode(next.value));
					if (frame.type === "line") {
						throw new FrameError("malformed", "a line came after open");
					}
					if (frame.type === "open") {
						throw new FrameError("malformed", "a session is already open");
					}
					if (!engine) {
						if (frame.type === "stop") {
							const { dropped, steeredAcks, kept } = stopStartupQueue(queued);
							queued.length = 0;
							queued.push(...kept);
							for (const ack of steeredAcks) sendFrame({ type: "steered", ack });
							if (dropped > 0) sendFrame({ type: "settled", says: dropped, outcome: "stopped" });
							continue;
						}
						queued.push(frame);
					} else {
						engine.handle(frame);
					}
				}
			} catch (error) {
				if (!engine) {
					startupError = error;
					startAbort.abort(error);
					return;
				}
				throw error;
			}
		})();
		void reader.catch(() => {});

		try {
			engine = await Engine.start(openFrame, readyHome, stored, startAbort.signal);
		} catch (error) {
			if (startupError !== undefined) throw startupError;
			if (startupEof && startAbort.signal.aborted) {
				await reader.catch(() => {});
				process.exit(0);
			}
			throw error;
		}
		if (startupError !== undefined) throw startupError;
		if (startupEof) {
			await engine.close();
			process.exit(0);
		}
		for (const frame of queued.splice(0)) engine.handle(frame);
		await reader;
		await engine.close();
	} catch (error) {
		await engine?.endMcp();
		fail(error);
	}
	process.exit(0);
}
