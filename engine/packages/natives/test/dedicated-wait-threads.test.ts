import { describe, expect, it } from "bun:test";
import { FdStream, type RawExit, reapChild, spawnRaw } from "../native/index.js";

// A PTY control loop and a reapChild wait each last as long as their child. On Windows the addon caps Tokio's
// blocking pool at NAPI_TOKIO_MAX_BLOCKING_THREADS (8, crates/natives/src/lib.rs); with those waits on that
// pool, eight live children stop every later PTY or reap from even starting.
const BLOCKING_POOL_CAP = 8;
const EXIT_CODE = 7;
const HOLDER_ARGS = ["-n", "60", "127.0.0.1"];

/** Rejects when `promise` takes longer than 10 s: a starved pool never settles at all. */
function within<T>(promise: Promise<T>, label: string): Promise<T> {
	const { promise: timedOut, reject } = Promise.withResolvers<never>();
	const timer = setTimeout(() => reject(new Error(`${label} did not finish within 10000 ms`)), 10_000);
	return Promise.race([promise, timedOut]).finally(() => clearTimeout(timer));
}

describe.skipIf(process.platform !== "win32")("reapChild waits at the blocking-pool cap", () => {
	it("reaps a further child while eight reapChild waits are pending", async () => {
		const env: Record<string, string> = {};
		for (const key in process.env) if (process.env[key] !== undefined) env[key] = process.env[key];
		const cwd = process.cwd();
		const handles: number[] = [];
		const holders: { pid: number; reaped: Promise<RawExit> }[] = [];
		const spawn = (application: string, args: string[]) => {
			const child = spawnRaw({ application, args, env, cwd });
			handles.push(child.stdin, child.stdout, child.stderr);
			return child.pid;
		};
		try {
			for (let i = 0; i < BLOCKING_POOL_CAP; i++) {
				const pid = spawn("ping.exe", HOLDER_ARGS);
				holders.push({ pid, reaped: reapChild(pid) });
			}
			// Alive long enough for reapChild to open it: an exited child's pid no longer names a process.
			const probe = spawn("cmd.exe", ["/c", `ping -n 2 127.0.0.1 >NUL & exit ${EXIT_CODE}`]);
			expect(await within(reapChild(probe), "reaping the further child")).toEqual({
				exitCode: EXIT_CODE,
				signal: null,
			});
		} finally {
			for (const { pid } of holders) {
				try {
					process.kill(pid);
				} catch {}
			}
			await Promise.allSettled(holders.map(holder => holder.reaped));
			for (const handle of handles) new FdStream(handle).close();
		}
	}, 60_000);
});
