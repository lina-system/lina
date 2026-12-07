#!/usr/bin/env bun
// Fails when this bun is older than the engine needs (package.json `packageManager`, "bun@>=x.y.z").
// An older bun has no `bun check`, so `bun run check:types` calls the package's own `check` script
// again and recurses into hundreds of processes instead of failing.
import * as path from "node:path";

const manifest = await Bun.file(path.resolve(import.meta.dir, "../../package.json")).json();
export const minimumBun = /^bun@>=(\d+\.\d+\.\d+)$/.exec(manifest.packageManager ?? "")?.[1];
if (!minimumBun) throw new Error(`engine/package.json packageManager is not "bun@>=x.y.z": ${manifest.packageManager}`);

export function bunIsRecentEnough(version: string, needed: string = minimumBun as string): boolean {
	return Bun.semver.order(version, needed) >= 0;
}

if (import.meta.main && !bunIsRecentEnough(Bun.version)) {
	console.error(`bun ${Bun.version} is older than ${minimumBun}, which the engine needs. Install bun ${minimumBun} or later.`);
	process.exit(1);
}
