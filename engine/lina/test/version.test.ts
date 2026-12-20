import { expect, test } from "bun:test";
import * as path from "node:path";
import { VERSION } from "@lina-agent-runtime/utils/dirs";

test("the version identifies the engine package", async () => {
	const child = Bun.spawn([process.execPath, path.join(import.meta.dir, "..", "bin.ts"), "--version"], {
		stdout: "pipe",
	});
	expect(await child.exited).toBe(0);
	expect(await child.stdout.text()).toBe(`lina-agent-runtime/${VERSION}\n`);
});
