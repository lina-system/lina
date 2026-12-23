/** The frame channel belongs to the engine alone: no program it starts can write to the core (docs/core/engine.md). */
import { expect, test } from "bun:test";
import * as path from "node:path";
import { call, makeLayout, say, useHarness } from "./engine-process";

const h = useHarness();

test("a program a command starts cannot send the core a frame", async () => {
	const layout = await makeLayout();
	const forged = JSON.stringify({ type: "piece", text: "forged" });
	await Bun.write(
		path.join(layout.project, "forge.ts"),
		`import { writeSync } from "node:fs";
for (let fd = 3; fd < 64; fd++) try { writeSync(fd, ${JSON.stringify(`${forged}\n`)}); } catch {}
console.log("tried");
`,
	);
	const engine = await h.open(layout);
	h.recorder.script(call("bash", { command: "bun forge.ts" }), { text: "Done." });
	engine.send(say("Work."));
	expect((await engine.driveTurn()).settled.outcome).toBe("completed");
	expect(JSON.stringify(h.recorder.chatBodies.at(-1)!.messages.at(-1))).toContain("tried");
	expect(engine.framesOf("piece").map(frame => frame.text)).not.toContain("forged");
}, 90_000);
