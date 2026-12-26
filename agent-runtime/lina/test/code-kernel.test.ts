/** The \`kernel\` tool of a worker session: objects between cells, detached cells, limits and what ends it (lina#2002). */
import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import pythonKernel from "../../packages/coding-agent/src/exec/code-kernel.py" with { type: "text" };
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

/** Python that makes `program`: Linux cuts its name at 15 bytes, within a character. */
const PROGRAM = [
	"import os, subprocess, time",
	"program = './분석-데이터모음.sh'",
	"open(program, 'w').write('#!/bin/sh\\nsleep 600\\n:\\n')",
	"os.chmod(program, 0o755)",
].join("\n");
/** Starts a child in the kernel's group and one in a session of its own, writes the three numbers down and never ends. */
const HANGING: Record<Language, string> = {
	python: [
		PROGRAM,
		"started = [os.getpid()] + [subprocess.Popen([program], start_new_session=away).pid for away in (False, True)]",
		"open('pids.new', 'w').write(' '.join(map(str, started)))",
		"os.rename('pids.new', 'pids')",
		// One long C call: no other thread of the kernel gets to run.
		"sum(range(10**12))",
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

test("an engine killed during the first cell leaves its generation and cell number used", async () => {
	const layout = await makeLayout();
	const first = await h.open(layout, { code_kernel });
	h.recorder.script(cell("python", "open('up', 'w').close()\nimport time\nwhile True: time.sleep(0.01)"));
	first.send(say("Work."));
	// It answers the engine's questions until the engine is gone, which it reports as an error.
	void first.driveTurn().catch(() => {});
	while (!(await Bun.file(path.join(layout.project, "up")).exists())) await Bun.sleep(20);
	process.kill(first.pid, "SIGKILL");
	await first.exited;
	const second = await h.open(layout, { code_kernel }, coreLines(first.seen));
	const answer = (await turn(second, cell("python", "1 + 1"))).at(-1)!;
	expect(answer.details.cells).toMatchObject([{ id: "py-2", generation: 2, execution: "completed" }]);
	expect(answer.text).toContain("python generation 2 is new");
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

test("two calls of one message that wait for the same cell get its result once", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel: { ...code_kernel, detach_ms: 3_000 } });
	const wait = act("wait", { cell: "py-1" });
	const answers = await turn(
		engine,
		cell("python", `${UNTIL_GO}print('ended')`),
		{ parts: [wait, wait, GO] },
		wait,
	);
	expect(answers.filter(answer => answer.text.includes("[py-1 completed; python"))).toHaveLength(1);
}, 90_000);

test("a call and the cancel of its cell in one message give its result once and keep the kernel", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [, ran, cancelled, kept] = await turn(
		engine,
		cell("python", "kept = 5"),
		{ parts: [cell("python", "import time\nwhile True: time.sleep(0.01)"), act("cancel", { cell: "py-2" })] },
		cell("python", "kept"),
	);
	expect([ran!, cancelled!].filter(answer => answer.text.includes("already delivered"))).toHaveLength(1);
	for (const answer of [ran!, cancelled!]) expect(answer.details.cells).toMatchObject([{ execution: "cancelled" }]);
	expect(kept).toMatchObject({ first: "5", details: { generations: { python: 1 } } });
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

test.each(["cancel", "stop"] as const)("%s ends the programs of a Python cell and leaves an earlier cell's", async how => {
	const layout = await makeLayout();
	const engine = await h.open(layout, DETACH_SOON);
	const earlier = cell("python", `${PROGRAM}\nearlier = subprocess.Popen([program])\nopen('earlier', 'w').close()`);
	const STARTED = call("bash", { command: "until [ -e earlier ]; do sleep 0.02; done" });
	const leaving = cell(
		"python",
		[
			"started = [subprocess.Popen([program], start_new_session=away).pid for away in (False, True)]",
			"import multiprocessing",
			"worker = multiprocessing.get_context('spawn').Process(target=time.sleep, args=(600,))",
			"worker.start()",
			"started.append(worker.pid)",
			"open('pids.new', 'w').write(' '.join(map(str, started)))",
			"os.rename('pids.new', 'pids')",
			"while True: time.sleep(0.01)",
		].join("\n"),
	);
	if (how === "cancel") await turn(engine, earlier, STARTED, leaving, PIDS, act("cancel", { cell: "py-2" }));
	else {
		h.recorder.script(earlier, STARTED, leaving, PIDS, { neverEnds: "Thinking" });
		engine.send(say("Work."));
		const settled = engine.driveTurn();
		while (h.recorder.chatBodies.length < 5) await Bun.sleep(20);
		engine.send({ type: "stop" });
		expect((await settled).settled.outcome).toBe("stopped");
	}
	await noneLeft(layout.project);
	await turn(engine, cell("python", "print('earlier', earlier.poll())"), act("wait"));
	expect(JSON.stringify(engine.seen)).toContain("earlier None");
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
	const [, late, large, kept, burnt, next] = await turn(
		engine,
		// Outside the cell with the short limit, which a slow start of the kernel counts against.
		cell("python", "import time\nkept = 7"),
		cell("python", "while True: time.sleep(0.01)", { timeout: 1 }),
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

test("forked children print beside their cell, and only the kernel reports it", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [forked, pool, next] = await turn(
		engine,
		cell("python", "import os\nif (pid := os.fork()) == 0: print('from the child')\nelse: print('child gave', os.waitpid(pid, 0)[1])"),
		// Far more than a socket takes at once, so frames written by several processes would interleave.
		cell(
			"python",
			"import multiprocessing, os\ndef work(n):\n    for _ in range(40): print('\\uac00' * 30000)\n    return n\nwith multiprocessing.get_context('fork').Pool(8) as pool: done = pool.map(work, range(8))\nprint('pool', done)",
		),
		cell("python", "done"),
	);
	expect(pool!.details.cells).toMatchObject([{ execution: "completed", generation: 1 }]);
	expect(forked!.text).toContain("from the child");
	expect(forked!.text).toContain("child gave 0");
	// Newer Pythons warn about every fork of a process with threads, which a kernel always is.
	expect(forked!.text).not.toContain("DeprecationWarning");
	expect(next!.first).toBe("[0, 1, 2, 3, 4, 5, 6, 7]");
}, 90_000);

test("a forked child that runs to the end of its cell exits with its own status while other threads print", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [forked] = await turn(
		engine,
		cell(
			"python",
			[
				"import os, sys, threading",
				"over = threading.Event()",
				"def chatter():",
				"    while not over.is_set(): print('x' * 200)",
				"for _ in range(3): threading.Thread(target=chatter).start()",
				"codes = []",
				"for n in range(20):",
				"    if (pid := os.fork()) == 0: sys.exit(n % 2 * 3)",
				"    codes.append(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]))",
				"over.set()",
				"open('codes', 'w').write(str(codes == [0, 3] * 10))",
			].join("\n"),
			{ timeout: 30 },
		),
		call("bash", { command: "cat codes" }),
	);
	expect(forked!.details.cells).toMatchObject([{ execution: "completed" }]);
	expect(asked(h.recorder.chatBodies.at(-1)!, "True")).toBeGreaterThan(0);
}, 90_000);

test("a script with a pool of spawned workers gets back objects of its own classes", async () => {
	const layout = await makeLayout();
	await Bun.write(
		path.join(layout.project, "job.py"),
		[
			"import multiprocessing",
			"class Row:",
			"    def __init__(self, n): self.n = n",
			"if __name__ == '__main__':",
			"    with multiprocessing.get_context('spawn').Pool(1) as pool:",
			"        print('rows', [row.n for row in pool.map_async(Row, [1, 2]).get(30)])",
		].join("\n"),
	);
	const engine = await h.open(layout, { code_kernel });
	const [ran] = await turn(engine, cell("python", "import runpy\n_ = runpy.run_path('job.py', run_name='__main__')"));
	expect(ran!.text).toContain("rows [1, 2]");
}, 90_000);

test("a kernel whose watcher is gone still ends with its engine", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, { code_kernel });
	await turn(
		engine,
		cell(
			"python",
			`${PROGRAM}\n${[
				"import signal",
				"own = open('/proc/self/cmdline', 'rb').read()",
				"for pid in filter(str.isdigit, os.listdir('/proc')):",
				"    try: same = int(pid) != os.getpid() and open(f'/proc/{pid}/cmdline', 'rb').read() == own",
				"    except OSError: continue",
				"    if same: os.kill(int(pid), signal.SIGKILL)",
				// One in a session of its own, and one in the kernel's group that has lost its parent.
				"orphan = subprocess.run(['sh', '-c', program + ' > /dev/null 2>&1 & echo $!'], capture_output=True, text=True).stdout",
				"started = [os.getpid(), subprocess.Popen([program], start_new_session=True).pid, int(orphan)]",
				"open('pids', 'w').write(' '.join(map(str, started)))",
				// The process between the kernel and the one that ends it stays, so that one is still below the kernel.
				"os._exit = lambda code: signal.pause()",
			].join("\n")}`,
		),
	);
	process.kill(engine.pid, "SIGKILL");
	await engine.exited;
	await noneLeft(layout.project);
}, 90_000);

test("a cell that breaks the kernel's connection loses the kernel, not the engine", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [broken, next] = await turn(
		engine,
		// Python opens its own sockets as not inheritable, which tells the connection apart.
		cell(
			"python",
			"import os, stat, time\nfor fd in range(3, 64):\n    try:\n        if stat.S_ISSOCK(os.fstat(fd).st_mode) and not os.get_inheritable(fd): os.write(fd, b'invented-words\\n')\n    except OSError: pass\nwhile True: time.sleep(0.01)",
		),
		cell("python", "1"),
	);
	expect(broken).toMatchObject({ isError: true, details: { cells: [{ execution: "lost", generation: 1 }] } });
	expect(broken!.text).toContain("connection to the engine was corrupted");
	expect(broken!.text.split("corrupted")[1]).not.toContain("invented");
	expect(next!.details.cells).toMatchObject([{ execution: "completed", generation: 2 }]);
}, 90_000);

test("files of the project do not stand in for the kernel's modules, nor its own variable reach a cell's programs", async () => {
	const layout = await makeLayout();
	for (const name of ["traceback", "types"]) await fs.writeFile(path.join(layout.project, `${name}.py`), "");
	await fs.writeFile(path.join(layout.project, "mine.py"), "value = 3\n");
	const engine = await h.open(layout, { code_kernel });
	const [py, js] = await turn(
		engine,
		cell("python", "import mine\nmine.value"),
		cell("javascript", "[undefined, { env: undefined }].map(options => Bun.spawnSync(['sh', '-c', 'echo \"<$BUN_BE_BUN>\"'], options).stdout.toString().trim()).join()"),
	);
	expect(py!.first).toBe("3");
	expect(js!.first).toBe('"<>,<>"');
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

const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";
const MASK = "«redacted-secret»";
/** Whether any five characters of the secret are there. */
const leaks = (text: string): boolean =>
	Array.from({ length: SECRET.length - 4 }, (_, at) => SECRET.slice(at, at + 5)).some(piece => text.includes(piece));

test("a secret that a cut of the output falls into leaves no piece behind", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: SECRET } });
	const [line, windows, crashed] = await turn(
		engine,
		// Past the width a line is cut at.
		cell("python", "import os\nsecret = os.environ['DEPLOY_TOKEN']\nfor width in range(740, 770): print('x' * width + secret)"),
		// Through the first and the last part that a long output is cut to.
		cell("python", "for n in range(6000): print(secret + 'x' * (n % 37))"),
		// The end of the process's output that a crash quotes begins within the secret.
		cell("python", "import time\nos.write(1, (secret + 'x' * 4086).encode())\ntime.sleep(0.5)\nos._exit(3)"),
	);
	expect(crashed!.text).toContain("exited with status 3");
	expect(line!.text).toContain("xxx");
	for (const answer of [line!, windows!, crashed!]) expect(leaks(answer.text)).toBe(false);
	expect(leaks(JSON.stringify(h.recorder.chatBodies))).toBe(false);
}, 90_000);

test("a secret over the edge of two pieces of output leaves no piece behind", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: SECRET } });
	const [own, raw, half, ownHalf, crashed] = await turn(
		engine,
		// A frame of the kernel holds 32,768 characters. Short lines, so only the edge can cut the secret.
		cell("python", "import os, time\nsecret = os.environ['DEPLOY_TOKEN']\nprint(('x' * 99 + '\\n') * 327 + 'x' * 58 + secret)"),
		cell("python", "for part in (secret[:9], secret[9:] + '\\n'):\n    os.write(1, part.encode())\n    time.sleep(0.5)"),
		// What a cell left half written is given out with it, masked, not with the next one.
		cell("python", "os.write(1, ('half ' + secret[:9]).encode())\nNone"),
		cell("python", "print('half ' + secret[:9], end='')"),
		// It crashes with the secret half written.
		cell("python", "os.write(1, secret[:12].encode())\ntime.sleep(0.5)\nos._exit(3)"),
	);
	expect(half!.text).toContain(`half ${MASK}`);
	expect(ownHalf!.text).toContain(`half ${MASK}`);
	expect(crashed!.text).toContain(`exited with status 3:\n${MASK}`);
	for (const answer of [own!, raw!, half!, ownHalf!, crashed!]) expect(leaks(answer.text)).toBe(false);
	expect(leaks(JSON.stringify(h.recorder.chatBodies))).toBe(false);
}, 90_000);

test.each([
	["python", "import os, sys, time\nsecret = os.environ['DEPLOY_TOKEN']\nfor part in (secret[:9], secret[9:]):\n    print(part, end='', flush=True)\n    time.sleep(0.5)\n    os.write(1, b'working\\n')\n    time.sleep(0.5)"],
	["javascript", "const secret = process.env.DEPLOY_TOKEN;\nfor (const part of [secret.slice(0, 9), secret.slice(9)]) {\n  process.stdout.write(part);\n  await Bun.sleep(500);\n  Bun.spawnSync(['echo', 'working'], { stdout: 'inherit' });\n  await Bun.sleep(500);\n}"],
] as const)("a secret that %s prints in two pieces is masked when a program prints in between", async (language, code) => {
	const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: SECRET } });
	const [printed] = await turn(engine, cell(language, code));
	expect(printed).toMatchObject({ isError: false });
	expect(printed!.text).toContain("working");
	expect(printed!.text).toContain(MASK);
	expect(leaks(printed!.text)).toBe(false);
}, 90_000);

test.each([
	["python", "import subprocess, time\nfor n in (12, 34):\n    subprocess.run(['echo', str(n)])\n    time.sleep(0.3)\n    print(n + 1)"],
	["javascript", "for (const n of [12, 34]) {\n  Bun.spawnSync(['echo', String(n)], { stdout: 'inherit' });\n  await Bun.sleep(300);\n  console.log(n + 1);\n}"],
] as const)("the lines of a program and of a %s cell stay apart", async (language, code) => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [printed] = await turn(engine, cell(language, code));
	expect(printed!.text).toStartWith("12\n13\n34\n35\n");
}, 90_000);

test("a program's word without a newline stays whole before what the cell prints next", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [printed] = await turn(engine, cell("python", "import subprocess, time\nsubprocess.run(['printf', 'total'])\ntime.sleep(0.3)\nprint(': 5')"));
	expect(printed!.text).toStartWith("total: 5\n");
}, 90_000);

test.each([
	["python", (sequence: string) => `import os, subprocess\nkept = 5\nsubprocess.Popen(['sh', '-c', f'sleep 1; kill -CONT {os.getppid()}'])\nos.kill(os.getppid(), 19)\nwhile open(f'/proc/{os.getppid()}/stat').read().rpartition(')')[2].split()[0] != 'T': pass\n_ = os.write(1, b'abc${sequence}')`],
	["javascript", (sequence: string) => `var kept = 5;\nBun.spawn(['sh', '-c', \`sleep 1; kill -CONT \${process.ppid}\`]);\nprocess.kill(process.ppid, 'SIGSTOP');\nwhile (require('fs').readFileSync(\`/proc/\${process.ppid}/stat\`, 'utf8').split(') ').at(-1)[0] !== 'T');\nrequire('fs').writeSync(1, 'abc${sequence}');\nundefined`],
] as const)("a %s cell that leaves a control sequence unfinished ends, and keeps its kernel", async (language, code) => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	// The cell halts the engine, so that the sequence and the end of the cell reach it in one piece.
	const sequences = ["\\x1b[31", "\\x1b]0;t", "\\x1bPx", "\\x1b("];
	const answers = await turn(
		engine,
		...sequences.map(sequence => cell(language, code(sequence), { timeout: 15 })),
		cell(language, "kept"),
	);
	for (const unfinished of answers.slice(0, -1)) {
		expect(unfinished).toMatchObject({ isError: false, details: { cells: [{ execution: "completed" }] } });
		expect(unfinished.text).toContain("abc");
		expect(unfinished.text).not.toContain("kernel-");
	}
	expect(answers.at(-1)).toMatchObject({ first: "5", details: { cells: [{ generation: 1 }] } });
}, 90_000);

test("a secret behind an unfinished control sequence of a kernel's process is masked", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: SECRET } });
	const [printed] = await turn(
		engine,
		cell(
			"python",
			"import os\nfor open_ in ('[31', '[', ']0;t', 'Px', '('): os.write(1, f\"a\\x1b{open_}\\n{os.environ['DEPLOY_TOKEN']}\\n\".encode())\nNone",
		),
	);
	expect(printed!.text.split(MASK)).toHaveLength(6);
	expect(leaks(printed!.text)).toBe(false);
}, 90_000);

test.each(["python", "javascript"] as const)("a secret that is part of a %s kernel's end mark does not hold a cell back", async language => {
	// `lina` and `1` are in every mark; the last begins with the newline a mark ends in.
	for (const secret of ["lina", "1", "\nabcdefgh"]) {
		const engine = await h.open(await makeLayout(), { code_kernel, env: { DEPLOY_TOKEN: secret } });
		const code =
			language === "python"
				? "import os\n_ = os.write(1, ('<' + os.environ['DEPLOY_TOKEN'] + '>').encode())"
				: "require('fs').writeSync(1, '<' + process.env.DEPLOY_TOKEN + '>'); undefined";
		const [printed] = await turn(engine, cell(language, code, { timeout: 10 }));
		expect(printed).toMatchObject({ isError: false, details: { cells: [{ execution: "completed" }] } });
		expect(printed!.text).toStartWith(`<${MASK}>`);
	}
}, 90_000);

test("what looks like the start of an end mark is shown when the kernel ends", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [crashed] = await turn(engine, cell("python", "import os, time\nos.write(1, b'li')\ntime.sleep(0.5)\nos._exit(3)"));
	expect(crashed!.text).toContain("exited with status 3:\nli");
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

test("a Python cell that starts a task and awaits it on its last line shows that line's value (lina#2882)", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [ran, last] = await turn(
		engine,
		cell(
			"python",
			[
				"import asyncio",
				"async def work():",
				"    return 42",
				"task = asyncio.create_task(work())",
				"await task",
			].join("\n"),
		),
		cell("python", "_"),
	);
	expect(ran).toMatchObject({ isError: false, first: "42" });
	expect(last).toMatchObject({ isError: false, first: "42" });
}, 90_000);

test("a Python cell with await in the middle keeps its pending tasks until its last line has run (lina#2882)", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [ran, steps] = await turn(
		engine,
		cell(
			"python",
			[
				"import asyncio",
				"ev = asyncio.Event()",
				"steps = []",
				"async def worker():",
				"    steps.append('started')",
				"    await ev.wait()",
				"    steps.append('finished')",
				"    return 'ok'",
				"task = asyncio.create_task(worker())",
				"await asyncio.sleep(0)",
				"(ev.set(), await task)[1]",
			].join("\n"),
		),
		cell("python", "steps"),
	);
	expect(ran).toMatchObject({ isError: false, first: "'ok'" });
	expect(steps).toMatchObject({ isError: false, first: "['started', 'finished']" });
}, 90_000);

test("a Python cell without await, a mid-cell error, own asyncio.run, and a pending task at end behave consistently (lina#2882)", async () => {
	const engine = await h.open(await makeLayout(), { code_kernel });
	const [sync, saved, failed, ownRun, pending, observed] = await turn(
		engine,
		cell("python", "x = 2\nx + 3"),
		cell("python", "_"),
		cell("python", "import asyncio\nawait asyncio.sleep(0)\nprint('before')\n1 / 0\n99"),
		cell("python", "import asyncio\nasyncio.run(asyncio.sleep(0, result=7))"),
		cell(
			"python",
			[
				"import asyncio",
				"events = []",
				"async def bg():",
				"    events.append('started')",
				"    try:",
				"        await asyncio.Future()",
				"    except asyncio.CancelledError:",
				"        events.append('cancelled')",
				"        raise",
				"bg_task = asyncio.create_task(bg())",
				"await asyncio.sleep(0)",
				"events.append('last-expr') or 'done'",
			].join("\n"),
		),
		cell("python", "(events, bg_task.cancelled())"),
	);
	expect(sync).toMatchObject({ isError: false, first: "5" });
	expect(saved).toMatchObject({ isError: false, first: "5" });
	expect(failed!.isError).toBe(true);
	expect(failed!.text).toContain('File "<cell py-3>", line 4');
	expect(failed!.text).not.toContain("\n99\n");
	expect(ownRun).toMatchObject({ isError: false, first: "7" });
	expect(pending).toMatchObject({ isError: false, first: "'done'" });
	expect(observed).toMatchObject({ isError: false, first: "(['started', 'last-expr', 'cancelled'], True)" });
}, 90_000);

test("a detached Python cell sends output without line breaks once gathered text reaches the frame size (lina#2882)", async () => {
	const engine = await h.open(await makeLayout(), DETACH_SOON);
	const expectedHead = "000000000000000100000002";
	const [detached, whileRunning, finished] = await turn(
		engine,
		cell(
			"python",
			[
				"import os, sys, time",
				"for i in range(4096):",
				"    sys.stdout.write(f'{i:08d}')",
				"open('wrote.new', 'w').close()",
				"os.rename('wrote.new', 'wrote')",
				"while not os.path.exists('go'):",
				"    time.sleep(0.01)",
				"sys.stdout.write('TAIL')",
			].join("\n"),
		),
		call("bash", { command: "until [ -e wrote ]; do sleep 0.02; done" }),
		act("wait", { cell: "py-1" }),
		GO,
		act("wait", { cell: "py-1" }),
	);
	expect(detached!.details.cells).toMatchObject([{ execution: "running", delivery: "detached" }]);
	expect(whileRunning!.details.cells).toMatchObject([{ execution: "running", delivery: "detached" }]);
	expect(whileRunning!.text).toContain(expectedHead);
	expect(finished!.details.cells).toMatchObject([{ execution: "completed", delivery: "delivered" }]);
	expect(finished!.text).toContain(expectedHead);
}, 90_000);

test("code-kernel.py flushes gathered text without line breaks strictly at FRAME_CHARS in exact order (lina#2882)", async () => {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), "lina-k-"));
	const sockPath = path.join(dir, "k.sock");
	const wrote1 = path.join(dir, "wrote1");
	const go1 = path.join(dir, "go1");
	const go2 = path.join(dir, "go2");
	const frames: Array<Record<string, unknown>> = [];
	const waiters: Array<() => void> = [];
	const notify = () => {
		for (const wake of waiters.splice(0)) wake();
	};
	const waitForFrame = async (predicate: (frame: Record<string, unknown>) => boolean, label: string) => {
		const deadline = Date.now() + 10_000;
		for (;;) {
			const match = frames.find(predicate);
			if (match) return match;
			const remaining = deadline - Date.now();
			if (remaining <= 0) throw new Error(`timed out waiting for ${label}`);
			const { promise, resolve } = Promise.withResolvers<void>();
			waiters.push(resolve);
			const timer = setTimeout(resolve, remaining);
			try {
				await promise;
			} finally {
				clearTimeout(timer);
			}
		}
	};
	const waitForFile = async (filePath: string) => {
		const deadline = Date.now() + 10_000;
		while (!(await Bun.file(filePath).exists())) {
			if (Date.now() >= deadline) throw new Error(`timed out waiting for ${filePath}`);
			await Bun.sleep(10);
		}
	};
	let socket: net.Socket | undefined;
	const server = net.createServer(conn => {
		socket = conn;
		let pending = "";
		conn.setEncoding("utf8");
		conn.on("data", chunk => {
			const lines = (pending + chunk).split("\n");
			pending = lines.pop()!;
			for (const line of lines) {
				frames.push(JSON.parse(line) as Record<string, unknown>);
			}
			notify();
		});
	});
	const listening = Promise.withResolvers<void>();
	server.listen(sockPath, listening.resolve);
	await listening.promise;
	const proc = Bun.spawn(["python3", "-u", "-c", pythonKernel, sockPath, "frame-tok"], {
		stdout: "ignore",
		stderr: "ignore",
	});
	try {
		await waitForFrame(frame => frame.type === "ready", "ready");
		const send = (payload: Record<string, unknown>) => socket!.write(`${JSON.stringify(payload)}\n`);
		const cellCode = [
			"import os, sys, time",
			"for i in range(4095):",
			"    sys.stdout.write(f'{i:08d}')",
			`open(${JSON.stringify(wrote1)}, 'w').close()`,
			`while not os.path.exists(${JSON.stringify(go1)}):`,
			"    time.sleep(0.01)",
			"sys.stdout.write('00004095')",
			`while not os.path.exists(${JSON.stringify(go2)}):`,
			"    time.sleep(0.01)",
			"_ = sys.stdout.write('TAIL')",
		].join("\n");
		send({ type: "run", id: "c1", code: cellCode });
		await waitForFile(wrote1);
		// A second cell's `done` frame orders everything `c1` sent before `wrote1` on the shared socket.
		send({ type: "run", id: "c2", code: "print('ping')" });
		await waitForFrame(frame => frame.type === "done" && frame.id === "c2", "c2 done");
		expect(frames.filter(frame => frame.type === "out" && frame.id === "c1")).toEqual([]);
		await Bun.write(go1, "");
		const firstOut = await waitForFrame(frame => frame.type === "out" && frame.id === "c1", "c1 first out");
		const expected32768 = Array.from({ length: 4096 }, (_, i) => String(i).padStart(8, "0")).join("");
		expect(firstOut.text).toBe(expected32768);
		await Bun.write(go2, "");
		const done = await waitForFrame(frame => frame.type === "done" && frame.id === "c1", "c1 done");
		expect(done.ok).toBe(true);
		const allOut = frames
			.filter(frame => frame.type === "out" && frame.id === "c1")
			.map(frame => String(frame.text))
			.join("");
		expect(allOut).toBe(`${expected32768}TAIL`);
	} finally {
		socket?.destroy();
		server.close();
		proc.kill();
		await proc.exited;
		await fs.rm(dir, { recursive: true, force: true });
	}
}, 30_000);
