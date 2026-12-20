import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { makeLayout, useHarness } from "./engine-process";

const h = useHarness();

test("concurrent starts move the state tree once and later starts leave the old path alone", async () => {
	const layout = await makeLayout();
	const state = path.join(layout.engineHome, "state");
	const old = path.join(state, "omp");
	const current = path.join(state, "lina-agent-runtime");
	await fs.mkdir(path.join(old, "nested"), { recursive: true });
	await Bun.write(path.join(old, "nested", "saved"), "before upgrade");
	const original = await fs.stat(old);
	async function start() {
		const engine = await h.start(layout);
		engine.endInput();
		expect(await engine.exited).toBe(0);
	}
	await Promise.all([start(), start()]);
	expect(await fs.readdir(state)).toEqual(["lina-agent-runtime"]);
	expect((await fs.stat(current)).ino).toBe(original.ino);
	expect(await Bun.file(path.join(current, "nested", "saved")).text()).toBe("before upgrade");
	await fs.mkdir(old);
	await Bun.write(path.join(old, "other"), "keep separate");
	await start();
	expect(await Bun.file(path.join(old, "other")).text()).toBe("keep separate");
	expect(await Bun.file(path.join(current, "other")).exists()).toBe(false);
	expect(await Bun.file(path.join(current, "nested", "saved")).text()).toBe("before upgrade");
}, 60_000);

test("an install of the release before moves state/lina-engine and leaves the older state/omp alone", async () => {
	const layout = await makeLayout();
	const state = path.join(layout.engineHome, "state");
	const before = path.join(state, "lina-engine");
	await fs.mkdir(path.join(state, "omp"), { recursive: true });
	await Bun.write(path.join(state, "omp", "older"), "left by the first move");
	await fs.mkdir(before, { recursive: true });
	await Bun.write(path.join(before, "saved"), "in use");
	const original = await fs.stat(before);
	const engine = await h.start(layout);
	engine.endInput();
	expect(await engine.exited).toBe(0);
	const current = path.join(state, "lina-agent-runtime");
	expect((await fs.readdir(state)).sort()).toEqual(["lina-agent-runtime", "omp"]);
	expect((await fs.stat(current)).ino).toBe(original.ino);
	expect(await Bun.file(path.join(current, "saved")).text()).toBe("in use");
	expect(await Bun.file(path.join(state, "omp", "older")).text()).toBe("left by the first move");
}, 60_000);

test("a launcher from before the rename that names only LINA_ENGINE_HOME starts the engine in that home", async () => {
	const layout = await makeLayout();
	const engine = await h.start(layout, { LINA_AGENT_RUNTIME_HOME: undefined, LINA_ENGINE_HOME: layout.engineHome });
	engine.endInput();
	expect(await engine.exited).toBe(0);
	expect(await fs.readdir(path.join(layout.engineHome, "state"))).toEqual(["lina-agent-runtime"]);
}, 60_000);

test("a fresh engine creates only its own state directory", async () => {
	const layout = await makeLayout();
	const engine = await h.start(layout);
	engine.endInput();
	expect(await engine.exited).toBe(0);
	expect(await fs.readdir(path.join(layout.engineHome, "state"))).toEqual(["lina-agent-runtime"]);
}, 60_000);

test("a blocked move fails without replacing either path and can be retried", async () => {
	const layout = await makeLayout();
	const state = path.join(layout.engineHome, "state");
	const old = path.join(state, "omp");
	const current = path.join(state, "lina-agent-runtime");
	await fs.mkdir(old, { recursive: true });
	await Bun.write(path.join(old, "saved"), "original");
	await fs.symlink(layout.project, current, "dir");
	const blocked = await h.start(layout);
	expect(await blocked.next()).toMatchObject({ type: "error", name: "failed" });
	expect(await blocked.exited).toBe(1);
	expect(await fs.readlink(current)).toBe(layout.project);
	expect(await Bun.file(path.join(old, "saved")).text()).toBe("original");
	await fs.unlink(current);
	const retry = await h.start(layout);
	retry.endInput();
	expect(await retry.exited).toBe(0);
	expect(await Bun.file(path.join(current, "saved")).text()).toBe("original");
}, 60_000);
