/** The files a session keeps under the engine home: masked as the core masks, and gone when the session closes. */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { call, coreLines, type EngineProcess, type Layout, makeLayout, say, textOf, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const RAW = "RAW-VALUE", MASKED = "MASKED-VALUE";
const maskRaw = (engine: EngineProcess) => { engine.masks = texts => texts.map(t => t.replaceAll(RAW, MASKED)); };
const isSubagent = (body: ChatBody) => !textOf(body.messages[0]?.content).includes("You are the build helper.");
const task = (name: string) => call("task", { context: "Check the build.", tasks: [{ task: "Look.", solutionSpace: "one look", name }] });

async function filesUnder(root: string): Promise<Map<string, string>> {
	const found = new Map<string, string>();
	const entries = await fs.readdir(root, { recursive: true, withFileTypes: true }).catch(() => []);
	for (const entry of entries) {
		if (!entry.isFile()) continue;
		const file = path.join(entry.parentPath, entry.name);
		found.set(path.relative(root, file), await Bun.file(file).text());
	}
	return found;
}
const sessionFiles = (layout: Layout) => filesUnder(path.join(layout.engineHome, "sessions"));

async function logged(layout: Layout): Promise<string> {
	const logs = path.join(layout.engineHome, "logs");
	const names = await fs.readdir(logs).catch(() => []);
	return (await Promise.all(names.map(name => Bun.file(path.join(logs, name)).text()))).join("\n");
}

describe("a file written to local:// holds the text as the core masked it", () => {
	test("the lead's", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		h.recorder.script(call("write", { path: "local://note.md", content: `token ${RAW}` }), { text: "Done." });
		engine.send(say("Write a note."));
		await engine.driveTurn();
		expect([...(await sessionFiles(layout)).values()]).toEqual([`token ${MASKED}`]);
	});

	test("a subagent's", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		h.recorder.scriptOnlyFor("You are the build helper.");
		h.recorder.script(task("Writer"), { text: "Done." });
		h.recorder.otherwise(body =>
			isSubagent(body) && !body.messages.some(m => m.role === "tool")
				? call("write", { path: "local://sub.md", content: `sub ${RAW}` })
				: { text: "Wrote it." });
		engine.send(say("Have a helper write a note."));
		await engine.driveTurn();
		expect([...(await sessionFiles(layout)).values()]).toEqual([`sub ${MASKED}`]);
	});
});

describe("a subagent woken again with a long reply", () => {
	test("reaches the lead masked, with no file and no pointer to one", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const reply = `${RAW} opens a long reply.\n${"One more line of the build log.\n".repeat(900)}`;
		h.recorder.scriptOnlyFor("You are the build helper.");
		h.recorder.script(
			task("Sub"), call("write", { path: "agent://Sub", content: "Again, please." }),
			call("bash", { command: "sleep 2" }), call("bash", { command: "echo after" }), { text: "Done." },
		);
		h.recorder.otherwise(body =>
			body.messages.some(m => m.role === "user" && textOf(m.content).includes("Again, please.")) ? { text: reply } : { text: "First answer." });
		engine.send(say("Have a helper look, then ask again."));
		await engine.driveTurn();
		const leadSaw = h.recorder.chatBodies.filter(b => !isSubagent(b)).at(-1)!.messages.map(m => textOf(m.content)).join("\n");
		expect(leadSaw).toContain("Output truncated");
		expect(leadSaw).toContain(`${MASKED} opens a long reply.`);
		expect(leadSaw).not.toContain(RAW);
		expect(leadSaw).not.toContain("local://");
		expect([...(await sessionFiles(layout)).values()].filter(text => text.includes(RAW))).toEqual([]);
	});
});

describe("the files of a session are removed when it closes", () => {
	async function leaveFiles(layout: Layout, name: string, lines: readonly string[] = []): Promise<EngineProcess> {
		const engine = await h.open(layout, {}, lines);
		maskRaw(engine);
		h.recorder.reset();
		h.recorder.script(
			call("write", { path: `local://${name}.md`, content: `note ${RAW}` }), call("bash", { command: "seq 1 100000" }), { text: "Done." },
		);
		engine.send(say("Keep a note and a long count."));
		await engine.driveTurn();
		return engine;
	}

	test("the session's files, and a line in the log naming the removal", async () => {
		const layout = await makeLayout();
		const engine = await leaveFiles(layout, "own");
		expect([...(await sessionFiles(layout)).keys()].map(file => path.basename(file)).sort()).toEqual(["0.log", "own.md"]);
		engine.endInput();
		await engine.exited;
		expect(await sessionFiles(layout)).toEqual(new Map());
		expect(await logged(layout)).toContain("removed the files of a closed session");
	});

	test("and no other open session's", async () => {
		const layout = await makeLayout();
		const first = await h.open(layout);
		h.recorder.script({ text: "Hello." });
		first.send(say("Hello."));
		await first.untilSettled();
		const lines = coreLines(first.seen);
		first.endInput();
		await first.exited;

		const [a, b] = [await leaveFiles(layout, "a", lines), await leaveFiles(layout, "b", lines)];
		expect([...(await sessionFiles(layout)).keys()].map(file => path.basename(file)).filter(name => name.endsWith(".md")).sort()).toEqual(["a.md", "b.md"]);
		a.endInput();
		await a.exited;
		expect([...(await sessionFiles(layout)).keys()].map(file => path.basename(file)).filter(name => name.endsWith(".md"))).toEqual(["b.md"]);
		b.endInput();
		await b.exited;
		expect(await sessionFiles(layout)).toEqual(new Map());
	});
});
