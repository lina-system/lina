#!/usr/bin/env bun
// Builds the lina-agent-runtime binary for this machine: the native add-on, then the binary that
// embeds it (docs/core/engine.md). Run from engine/ after `bun install`.
//   bun lina/build.ts            development build (cargo profile `local`, incremental)
//   bun lina/build.ts --release  release build (cargo profile `release`, the one that ships)
import * as path from "node:path";
import { minimumBun, bunIsRecentEnough } from "./checks/bun-version";

if (!bunIsRecentEnough(Bun.version)) throw new Error(`bun ${Bun.version} is older than ${minimumBun}, which the engine needs`);
const engineDir = path.resolve(import.meta.dir, "..");
const release = process.argv.includes("--release");

async function run(command: string[], env: Record<string, string> = {}): Promise<void> {
	const proc = Bun.spawn(command, { cwd: engineDir, env: { ...Bun.env, ...env }, stdout: "inherit", stderr: "inherit" });
	if ((await proc.exited) !== 0) throw new Error(`failed: ${command.join(" ")}`);
}

await run(["bun", "run", "build:native"], release ? { LINA_AGENT_RUNTIME_NATIVE_CARGO_PROFILE: "release" } : {});
await run(["bun", "--cwd=packages/coding-agent", "run", "build"]);
console.log(path.join(engineDir, "packages/coding-agent/dist/lina-agent-runtime"));
