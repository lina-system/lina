import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { isEnoent } from "@lina-agent-runtime/utils";
import { HOST_SEARCH, makeLayout, say, useHarness } from "./engine-process";

const CANARY = "CANARY-245-USER-TEXT",
	SYSTEM = "SYSTEM-TEXT-245",
	TOOL = "TOOL-TEXT-245";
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
	test("logs the status and size under the engine home without saving the request", async () => {
		const layout = await makeLayout();
		const scratch = [path.basename(layout.engineHome), path.basename(layout.tmp)];
		const outsideBefore = await filesUnder(layout.root, layout.root, scratch);
		h.recorder.script({
			status: 400,
			body: JSON.stringify({ error: { message: "bad request", type: "invalid_request_error" } }),
		});
		const engine = await h.open(layout, { system_prompt: SYSTEM, tools: [{ ...HOST_SEARCH, description: TOOL }] });
		engine.send(say(CANARY));
		expect((await engine.untilSettled()).outcome).toBe("failed");
		expect(await filesUnder(layout.root, layout.root, scratch)).toEqual(outsideBefore);

		const kept = await filesUnder(layout.engineHome, layout.engineHome);
		const request = h.recorder.chatBodies[0]!;
		const body = JSON.stringify(request);
		const values = [CANARY, SYSTEM, TOOL];
		for (const text of values) expect(body).toContain(text);
		const logs: string[] = [];
		for (const rel of kept) {
			const bytes = await fs.readFile(path.join(layout.engineHome, rel));
			expect(values.filter(text => bytes.includes(text))).toEqual([]);
			if (rel.startsWith(`logs${path.sep}`) && rel.endsWith(".log")) logs.push(...bytes.toString().split("\n"));
		}
		const records = logs.filter(line => line.includes("rejected model request"));
		expect(records).toHaveLength(1);
		const record = JSON.parse(records[0]!);
		expect(record).toMatchObject({
			status: 400,
			model: request.model,
			api: "openai-completions",
			provider: "lina-0",
			bodyBytes: Buffer.byteLength(body),
			messageCount: request.messages.length,
			toolCount: request.tools!.length,
		});
		for (const field of ["body", "headers", "url"]) expect(record).not.toHaveProperty(field);
	}, 90_000);
});
