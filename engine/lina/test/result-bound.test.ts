/** The bound `open` sets on one tool result (`result_max`, docs/core/engine.md): a larger result reaches the model as the core's block. */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { call, HOST_SEARCH, makeLayout, say, textOf, toolResult, useHarness } from "./engine-process";

const h = useHarness();
const shown = () => h.recorder.chatBodies.at(-1)!.messages.filter(m => m.role === "tool").map(m => textOf(m.content));

describe("a result over result_max", () => {
	test("is a block of its first lines, and a file under the engine's TMPDIR holds all of it", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { result_max: 1000 });
		h.recorder.script(call("bash", { command: "seq 1 5000" }), { text: "Done." });
		engine.send(say("Count."));
		await engine.driveTurn();
		const [block] = shown();
		expect(Buffer.byteLength(block!)).toBeLessThanOrEqual(1000);
		expect(block).toStartWith("<lina-saved-result>\nThis tool result was too large to show whole (");
		const file = /LINA saved all of it to: (\S+)/.exec(block!)![1]!;
		expect(path.dirname(file)).toBe(path.join(layout.tmp, "tool-results"));
		expect((await fs.stat(file)).mode & 0o777).toBe(0o600);
		const lines = (await Bun.file(file).text()).trimEnd().split("\n");
		expect(lines.slice(-2)).toEqual(["4999", "5000"]);
		expect(lines).toContain("1");
	});

	test("is a block when the core's own tool failed with it, and a small one arrives whole", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { tools: [HOST_SEARCH], result_max: 1000 });
		h.recorder.script(call("search", { query: "big" }), call("search", { query: "small" }), { text: "Done." });
		engine.send(say("Search twice."));
		await engine.driveTurn({ onCall: f => toolResult(f.id, (f.arguments as { query: string }).query === "big" ? "e".repeat(5000) : "three hits", true) });
		const [big, small] = shown();
		expect(big).toContain("LINA saved all of it to: ");
		expect(Buffer.byteLength(big!)).toBeLessThanOrEqual(1000);
		expect(small).toBe("three hits");
	});

	test("is a block when the loop refused the call's arguments itself, which quote what the model sent", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { tools: [HOST_SEARCH], result_max: 1000 });
		// No `query`, which `search` requires: the call fails its schema, and the error quotes every field it was sent.
		const many = Object.fromEntries(Array.from({ length: 300 }, (_, i) => [`field_${i}`, i]));
		h.recorder.script(call("search", many), { text: "Done." });
		engine.send(say("Search."));
		await engine.driveTurn({ onCall: () => { throw new Error("a call that failed its schema reached the core"); } });
		const [refused] = shown();
		expect(refused).toStartWith("<lina-saved-result>\n");
		expect(Buffer.byteLength(refused!)).toBeLessThanOrEqual(1000);
		const file = /LINA saved all of it to: (\S+)/.exec(refused!)![1]!;
		expect(await Bun.file(file).text()).toContain("field_299");
	});

	test("counts bytes: 400 three-byte characters are 1,200 bytes", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { tools: [HOST_SEARCH], result_max: 1000 });
		h.recorder.script(call("search", { query: "wide" }), { text: "Done." });
		engine.send(say("Search."));
		await engine.driveTurn({ onCall: f => toolResult(f.id, "가".repeat(400)) });
		expect(shown()[0]).toContain("LINA saved all of it to: ");
	});
});
