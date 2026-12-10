import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { isEnoent } from "@oh-my-pi/pi-utils";
import { makeLayout, say, useHarness } from "./engine-process";

const CANARY = "CANARY-245-USER-TEXT";
const h = useHarness();

async function filesUnder(root: string, dir: string, skipTopLevel: readonly string[] = []): Promise<string[]> {
	let entries;
	try {
		entries = await fs.readdir(dir, { recursive: true, withFileTypes: true });
	} catch (error) {
		if (isEnoent(error)) return [];
		throw error;
	}
	return entries
		.filter(e => e.isFile())
		.map(e => path.relative(root, path.join(e.parentPath, e.name)))
		.filter(rel => !skipTopLevel.includes(rel.split(path.sep)[0] ?? ""))
		.sort();
}

describe("a gateway 400 under the lina entry", () => {
	test("writes the rejected request under the engine home and nowhere else", async () => {
		const layout = await makeLayout();
		const scratch = [path.basename(layout.engineHome), path.basename(layout.tmp)];
		const outsideBefore = await filesUnder(layout.root, layout.root, scratch);
		h.recorder.script({ status: 400, body: JSON.stringify({ error: { message: "bad request", type: "invalid_request_error" } }) });
		const engine = await h.open(layout);
		engine.send(say(CANARY));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		expect(await filesUnder(layout.root, layout.root, scratch)).toEqual(outsideBefore);

		const kept = await filesUnder(layout.engineHome, layout.engineHome);
		const dumps = kept.filter(rel => rel.includes(`${path.sep}http-400-requests${path.sep}`));
		expect(dumps.length).toBeGreaterThan(0);
		const bodies = await Promise.all(dumps.map(rel => Bun.file(path.join(layout.engineHome, rel)).text()));
		expect(bodies.some(body => body.includes(CANARY))).toBe(true);
	}, 90_000);
});
