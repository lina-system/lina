/** The \`kernel\` tool of a worker session: objects between cells, detached cells, limits and what ends it (lina#2002). */
import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { call, type EngineProcess, type Frame, coreLines, makeLayout, say, textOf, useHarness } from "./engine-process";

const h = useHarness();
/** Tests that detach set \`detach_ms\` low; the others leave it above every wait, so no machine is too slow for them. */
const code_kernel = { memory_mib: 1024, cpu_seconds: 600, detach_ms: 120_000 };
const DETACH_SOON = { code_kernel: { ...code_kernel, detach_ms: 50 } };

type Language = "python" | "javascript";
const cell = (language: Language, code: string, extra: Record<string, unknown> = {}) =>
	call("kernel", { language, code, ...extra });
const act = (action: string, extra: Record<string, unknown> = {}) => call("kernel", { action, ...extra });

interface KernelResult {
	text: string;
	first: string;
	isError: boolean;
	details: { generations: Record<Language, number>; cells: Array<Record<string, unknown>> };
}
const results = (engine: EngineProcess): KernelResult[] =>
	coreLines(engine.seen)
		.map(line => JSON.parse(line).message)
		.filter(message => message?.role === "toolResult" && message.toolName === "kernel")
		.map(message => {
			const text = textOf(message.content);
			return { text, first: text.split("\n")[0]!, isError: message.isError, details: message.details };
		});

/** One turn of these model answers; gives what its kernel calls returned. */
async function turn(engine: EngineProcess, ...answers: Parameters<typeof h.recorder.script>): Promise<KernelResult[]> {
	const before = results(engine).length;
	h.recorder.script(...answers, { text: "Done." });
	engine.send(say("Work."));
	expect((await engine.driveTurn()).settled.outcome).toBe("completed");
	return results(engine).slice(before);
}

/** The cell waits for a file of the project folder, which a later call makes, so no test depends on a cell's speed. */
const UNTIL_GO = "import os, time\nwhile not os.path.exists('go'): time.sleep(0.01)\n";
const GO = call("bash", { command: "touch go" });
const asked = (body: { messages: Array<{ content: unknown }> }, text: string): number =>
	body.messages.filter(message => textOf(message.content).includes(text)).length;

/** Starts a child in the kernel's group and one in a session of its own, writes the three numbers down and never ends. */
const HANGING: Record<Language, string> = {
	python: [
		"import os, subprocess, time",
		"started = [os.getpid()] + [subprocess.Popen(['sleep', '600'], start_new_session=away).pid for away in (False, True)]",
		"open('pids.new', 'w').write(' '.join(map(str, started)))",
		"os.rename('pids.new', 'pids')",
		"while True: time.sleep(0.01)",
	].join("\n"),
	javascript: [
		"const started = [process.pid, ...[false, true].map(detached => Bun.spawn(['sleep', '600'], { detached }).pid)]",
		"require('fs').writeFileSync('pids.new', started.join(' '))",
		"require('fs').renameSync('pids.new', 'pids')",
		"while (true) {}",
	].join("\n"),
};
const PIDS = call("bash", { command: "until [ -e pids ]; do sleep 0.02; done" });
/** Settles once none of the processes written down runs; one that stays fails the test at its time limit. */
async function noneLeft(project: string): Promise<void> {
	const pids = (await Bun.file(path.join(project, "pids")).text()).split(" ");
	expect(pids).toHaveLength(3);
	for (const pid of pids) {
		for (;;) {
			const stat = await fs.readFile(`/proc/${pid}/stat`, "utf8").catch(() => undefined);
			if (stat === undefined || stat.includes(") Z ")) break;
			await Bun.sleep(20);
		}
	}
}

test("a session whose open names no kernel has no kernel tool", async () => {
	const engine = await h.open(await makeLayout());
	h.recorder.script(cell("python", "1"), { text: "Done." });
	engine.send(say("Work."));
	const { asked: judged } = await engine.driveTurn();
	const offered = h.recorder.chatBodies.map(body => body.tools!.map(tool => tool.function.name));
	expect(offered[0]).toContain("bash");
	expect(offered.flat()).not.toContain("kernel");
	expect(judged).toEqual([]);
	expect(results(engine)).toMatchObject([{ isError: true }]);
}, 90_000);

test("an object of one cell is there in the next, until a restart raises the generation", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [py, js, pyNext, jsNext, restarted, lost, jsKept] = await turn(
		engine,
		cell("python", "rows = [1, 2, 3]"),
		cell("javascript", "const rows: number[] = [4, 5]"),
		cell("python", "sum(rows)"),
		cell("javascript", "rows.map(row => row * 2)"),
		act("restart", { language: "python" }),
		cell("python", "rows"),
		cell("javascript", "await Promise.resolve(rows.length)"),
	);
	expect([py!.isError, js!.isError]).toEqual([false, false]);
	expect(js!.details.generations).toEqual({ python: 1, javascript: 1 });
	expect(pyNext!.first).toBe("6");
	expect(jsNext!.first).toBe("[ 8, 10 ]");
	expect(restarted!.details.generations).toEqual({ python: 2, javascript: 1 });
	expect(lost!.text).toContain("NameError");
	expect(lost!.details.cells).toMatchObject([{ generation: 2, execution: "failed", delivery: "delivered" }]);
	expect(jsKept!.first).toBe("2");
}, 90_000);

test("an engine that takes the session up again starts a higher generation", async () => {
	const layout = await makeLayout();
	const first = await h.open(layout, { code_kernel });
	await turn(first, cell("python", "rows = [1]"));
	first.endInput();
	await first.exited;
	const second = await h.open(layout, { code_kernel }, coreLines(first.seen));
	const again = await turn(second, cell("python", "rows"));
	expect(again.at(-1)!.text).toContain("NameError");
	expect(again.at(-1)!.details).toMatchObject({ generations: { python: 2 }, cells: [{ id: "py-2", generation: 2 }] });
}, 90_000);

test("cells of one message run together and answer in the order they were sent", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	// All four must run at once to pass the gate, and the first ends last.
	const [, ...answers] = await turn(
		engine,
		cell("python", "import threading, time\ngate = threading.Barrier(4)\nended = []"),
		{
			parts: [
				cell("python", "gate.wait(60)\nwhile len(ended) < 3: time.sleep(0.01)\nprint('one')"),
				...["two", "three", "four"].map(name => cell("python", `gate.wait(60)\nprint('${name}')\nended.append(1)`)),
			],
		},
	);
	expect(answers.map(answer => answer.first)).toEqual(["one", "two", "three", "four"]);
}, 90_000);

test("a fifth cell waits for a free place", async () => {
	const engine = await h.open(await makeLayout(), DETACH_SOON);
	const held = cell("python", UNTIL_GO);
	const answers = await turn(
		engine,
		{ parts: [held, held, held, held, cell("javascript", "1 + 1")] },
		act("status"),
		GO,
	);
	const status = answers.at(-1)!.details.cells.map(({ execution, delivery }) => [execution, delivery]);
	expect(status).toEqual([...Array(4).fill(["running", "detached"]), ["queued", "detached"]]);
}, 90_000);

test("detached cells keep running, and each result arrives once at a tool boundary", async () => {
	const engine = await h.open(await makeLayout(), DETACH_SOON);
	h.recorder.script(cell("python", `print('begun')\n${UNTIL_GO}print('ended')`), GO);
	// The model goes on with other work until the result is in what it is asked.
	let step = 0;
	h.recorder.otherwise(body =>
		asked(body, "[py-1 completed;") > 0 ? { text: "Done." } : call("bash", { command: `echo step ${++step}` }),
	);
	engine.send(say("Work."));
	expect((await engine.driveTurn()).settled.outcome).toBe("completed");
	expect(results(engine)).toMatchObject([
		{ isError: false, details: { cells: [{ execution: "running", delivery: "detached" }] } },
	]);
	expect(engine.framesOf("background_delivered")).toHaveLength(1);
	const [status] = await turn(engine, act("status"));
	expect(status!.details.cells).toMatchObject([{ execution: "completed", delivery: "delivered" }]);
	expect(asked(h.recorder.chatBodies.at(-1)!, "begun\nended\n\n\n[py-1 completed;")).toBe(1);
}, 90_000);

test("\`wait\` takes a detached result, which then does not arrive a second time", async () => {
	const engine = await h.open(await makeLayout(), DETACH_SOON);
	h.recorder.script(cell("python", `${UNTIL_GO}print('ended')`), { parts: [act("wait"), GO] });
	h.recorder.otherwise(body => (asked(body, "[py-1 completed;") > 0 ? { text: "Done." } : act("wait")));
	engine.send(say("Work."));
	expect((await engine.driveTurn()).settled.outcome).toBe("completed");
	const [status] = await turn(engine, act("status"));
	expect(status!.details.cells).toMatchObject([{ execution: "completed", delivery: "delivered" }]);
	expect(asked(h.recorder.chatBodies.at(-1)!, "[py-1 completed;")).toBe(1);
}, 90_000);

test("cancel interrupts a Python cell and keeps the kernel; a JavaScript cell takes its kernel along", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, DETACH_SOON);
	const answers = await turn(
		engine,
		cell("python", "kept = 5\nimport time\nopen('up', 'w').close()\nwhile True: time.sleep(0.01)"),
		call("bash", { command: "until [ -e up ]; do sleep 0.02; done" }),
		act("cancel", { cell: "py-1" }),
		cell("python", "kept"),
		cell("javascript", HANGING.javascript),
		PIDS,
		act("cancel", { cell: "js-3" }),
	);
	const [, pyCancelled, kept, , jsCancelled] = answers;
	expect(pyCancelled!.details).toMatchObject({ generations: { python: 1 }, cells: [{ execution: "cancelled" }] });
	expect(kept!.text).toContain("5");
	expect(jsCancelled!.details).toMatchObject({ generations: { javascript: 2 }, cells: [{ execution: "cancelled" }] });
	await noneLeft(layout.project);
}, 90_000);

test.each([
	["the run ends", (engine: EngineProcess) => engine.endInput()],
	["the engine is killed", (engine: EngineProcess) => process.kill(engine.pid, "SIGKILL")],
] as const)("nothing a cell started is left when %s", async (_name, end) => {
	for (const language of ["python", "javascript"] as const) {
		const layout = await makeLayout();
		const engine = await h.open(layout, DETACH_SOON);
		await turn(engine, cell(language, HANGING[language]), PIDS);
		end(engine);
		await engine.exited;
		await noneLeft(layout.project);
	}
}, 90_000);

test("a cell cancelled before its kernel is up never runs, and the cells beside it keep the kernel", async () => {
	const layout = await makeLayout();
	// A `python3` that starts only once the project folder has the file `start`.
	const bin = path.join(layout.project, "bin");
	await fs.mkdir(bin);
	const late = `#!/bin/sh\nuntil [ -e start ]; do sleep 0.02; done\nexec '${Bun.which("python3")}' "$@"\n`;
	await fs.writeFile(path.join(bin, "python3"), late, { mode: 0o755 });
	const engine = await h.open(layout, { ...DETACH_SOON, env: { PATH: `${bin}:${process.env.PATH}` } });
	const [, , cancelled] = await turn(
		engine,
		cell("python", "first = 1"),
		cell("python", "second = 2"),
		act("cancel", { cell: "py-1" }),
		call("bash", { command: "touch start" }),
		act("wait", { cell: "py-2" }),
		cell("python", "print('first' in globals(), second)"),
		act("wait", { cell: "py-3" }),
	);
	expect(cancelled!.details).toMatchObject({ generations: { python: 1 }, cells: [{ execution: "cancelled" }] });
	const last = results(engine).at(-1)!;
	expect(last.details.generations.python).toBe(1);
	expect(JSON.stringify(engine.seen)).toContain("False 2");
}, 90_000);

test("a stopped turn ends the cell it waits for and the ones it left running", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, DETACH_SOON);
	h.recorder.script(cell("javascript", HANGING.javascript), PIDS, act("status"), { neverEnds: "Thinking" });
	engine.send(say("Work."));
	const settled = engine.driveTurn();
	while (h.recorder.chatBodies.length < 4) await Bun.sleep(20);
	engine.send({ type: "stop" });
	expect((await settled).settled.outcome).toBe("stopped");
	await noneLeft(layout.project);
}, 90_000);

test("a kernel is held to its time, memory and processor limits", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel: { ...code_kernel, cpu_seconds: 2 } });
	const [late, large, kept, burnt, next] = await turn(
		engine,
		cell("python", "kept = 7\nimport time\nwhile True: time.sleep(0.01)", { timeout: 1 }),
		cell("python", "block = b'1' * (2 << 30)"),
		cell("python", "kept"),
		cell("javascript", "while (true) {}"),
		cell("javascript", "1 + 1"),
	);
	expect(late!.details.cells).toMatchObject([{ execution: "timed_out" }]);
	expect(large!.text).toContain("MemoryError");
	expect(kept!.first).toBe("7");
	expect(burnt!.text).toContain("processor time");
	expect(burnt!.details).toMatchObject({ generations: { javascript: 2 }, cells: [{ execution: "lost", generation: 1 }] });
	expect(next!.text).toContain("2\n");
}, 90_000);

test("a kernel that crashes loses its cells, and the next cell starts a new generation", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [crashed, next] = await turn(
		engine,
		// Raised in the cell's own thread: a signal to the process may end it only after the cell has reported itself done.
		cell("python", "import signal\nprint('last words')\nsignal.raise_signal(signal.SIGSEGV)"),
		cell("python", "1"),
	);
	expect(crashed).toMatchObject({ isError: true, details: { cells: [{ execution: "lost", generation: 1 }] } });
	expect(crashed!.first).toBe("last words");
	expect(next!.details.cells).toMatchObject([{ execution: "completed", generation: 2 }]);
}, 90_000);

test("cell output is masked and bounded as command output is", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: "invented-token-value" } });
	const [masked, bounded] = await turn(
		engine,
		cell("python", "import os\nassert len(os.environ['DEPLOY_TOKEN']) == 20\nprint(os.environ['DEPLOY_TOKEN'])"),
		cell("python", "print('invented-token-value')\nfor n in range(20000): print('row', n)"),
	);
	expect(masked!.isError).toBe(false);
	expect(JSON.stringify(engine.seen) + JSON.stringify(h.recorder.chatBodies)).toContain("row 19999");
	for (const answer of [masked!, bounded!]) expect(answer.first).not.toContain("invented-token-value");
	expect(Buffer.byteLength(bounded!.text)).toBeLessThan(60_000);
}, 90_000);

test("a subagent is sent to bash instead of a kernel of its own", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	h.recorder.scriptOnlyFor("You are the build helper.");
	h.recorder.script(
		call("task", { context: "Check.", tasks: [{ task: "Count.", solutionSpace: "one count", name: "Counter" }] }),
		{ text: "Done." },
	);
	h.recorder.otherwise(body => (body.messages.some(m => m.role === "tool") ? { text: "Counted." } : cell("python", "1")));
	engine.send(say("Work."));
	expect((await engine.driveTurn()).settled.outcome).toBe("completed");
	const answers = h.recorder.chatBodies.flatMap(body => body.messages.filter(m => m.role === "tool").map(m => textOf(m.content)));
	expect(answers.some(text => text.includes("belongs to the session that started you"))).toBe(true);
}, 90_000);
