import { expect, test } from "bun:test";
import { call, calledIn, makeLayout, say, useHarness } from "./engine-process";

const h = useHarness();

test("a silent build announces a live process once, with the effective tool limit", async () => {
	const layout = await makeLayout();
	await Bun.write(`${layout.project}/Makefile`, "all:\n\t@sleep 1\n\t@touch built\n");
	const engine = await h.open(layout, { worker_activity: true, worker_commands: true, tool_limit: 60 });
	h.recorder.script(call("bash", { command: "make -s", timeout: 0 }), { text: "Done." });
	const before = Math.floor(Date.now() / 1000);
	engine.send(say("Build."));
	await engine.driveTurn();
	const started = engine.framesOf("command_started");
	expect(started).toHaveLength(1);
	const position = engine.seen.findIndex(f => f.type === "command_started");
	const prior = engine.seen.slice(0, position);
	expect(calledIn(prior)).toHaveLength(1);
	const request = prior.find(f => f.type === "line" && String(f.line).includes('"type":"toolCall"'));
	expect(engine.framesOf("command_declared")).toEqual([{ type: "command_declared", call: calledIn(prior)[0] }]);
	expect(prior.findIndex(f => f.type === "command_declared")).toBeLessThan(prior.indexOf(request!));
	expect(JSON.parse(String(request?.line)).message.content).toContainEqual(
		expect.objectContaining({ type: "toolCall", name: "bash", arguments: expect.objectContaining({ timeout: 60 }) }),
	);
	expect(started[0]).toEqual({ type: "command_started", call: calledIn(prior)[0], until: expect.any(Number) });
	expect(Number(started[0]?.until)).toBeGreaterThanOrEqual(before + 58);
	expect(Number(started[0]?.until)).toBeLessThanOrEqual(Math.floor(Date.now() / 1000) + 60);
	expect(await Bun.file(`${layout.project}/built`).exists()).toBe(true);
	const result = engine.seen.findIndex(f => f.type === "line" && String(f.line).includes('"role":"toolResult"'));
	expect(position).toBeLessThan(result);
}, 30000);

test("a failed launch and a node without support get no start frame", async () => {
	for (const supported of [true, false]) {
		const layout = await makeLayout();
		const engine = await h.open(layout, supported ? { worker_commands: true, worker_activity: true } : { worker_activity: true });
		h.recorder.script(call("bash", { command: supported ? "/missing-lina-test-executable" : "/bin/sleep 1", timeout: 0 }), { text: "Done." });
		engine.send(say("Run."));
		await engine.driveTurn();
		expect(calledIn(engine.seen)).toHaveLength(1);
		const result = engine.framesOf("line").map(f => JSON.parse(String(f.line)).message).find(m => m?.role === "toolResult");
		expect(result?.isError).toBe(supported);
		if (!supported) expect(engine.framesOf("command_declared")).toHaveLength(0);
		expect(engine.framesOf("command_started")).toHaveLength(0);
	}
}, 30000);

test("a subagent's declared command holds its own part until it ends, even when it fails", async () => {
	const engine = await h.open(await makeLayout(), { worker_activity: true, worker_commands: true, tool_limit: 3600 });
	h.recorder.scriptOnlyFor("You are the build helper.");
	h.recorder.script(
		call("task", { context: "Check the build.", tasks: [{ task: "Build.", solutionSpace: "one build", name: "Builder" }] }),
		{ text: "Done." },
	);
	h.recorder.otherwise(body =>
		body.messages.some(m => m.role === "tool") ? { text: "Built." } : call("bash", { command: "/bin/sh -c 'exit 3'", timeout: 0 }),
	);
	const before = Math.floor(Date.now() / 1000);
	engine.send(say("Have a helper build."));
	await engine.driveTurn();
	expect(engine.framesOf("command_declared")).toEqual([]);
	const [start] = engine.framesOf("subagent");
	const progress = engine.framesOf("subagent_progress");
	expect(new Set(progress.map(f => f.id))).toEqual(new Set([start?.id]));
	// The answer that asks for the command and its declaration come in either order, then its failure and the last answer.
	expect(progress).toHaveLength(4);
	expect(progress.slice(1).map(f => f.until !== undefined)).toEqual([true, false, false]);
	expect(Number(progress[1]?.until)).toBeGreaterThanOrEqual(before + 3600);
	expect(Number(progress[1]?.until)).toBeLessThanOrEqual(Math.ceil(Date.now() / 1000) + 3600);
}, 60_000);
