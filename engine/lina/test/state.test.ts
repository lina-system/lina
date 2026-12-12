import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { makeLayout, useHarness } from "./engine-process";

const h = useHarness();

test("concurrent starts move the state tree once and later starts leave the old path alone", async () => {
	const layout = await makeLayout();
	const state = path.join(layout.engineHome, "state");
	const old = path.join(state, "omp");
	const current = path.join(state, "lina-engine");
	await fs.mkdir(path.join(old, "nested"), { recursive: true });
	await Bun.write(path.join(old, "nested", "saved"), "before upgrade");
	const original = await fs.stat(old);
	async function start() {
		const engine = await h.start(layout);
		engine.endInput();
		expect(await engine.exited).toBe(0);
	}
	await Promise.all([start(), start()]);
	expect(await fs.readdir(state)).toEqual(["lina-engine"]);
	expect((await fs.stat(current)).ino).toBe(original.ino);
	expect(await Bun.file(path.join(current, "nested", "saved")).text()).toBe("before upgrade");
	await fs.mkdir(old);
	await Bun.write(path.join(old, "other"), "keep separate");
	await start();
	expect(await Bun.file(path.join(old, "other")).text()).toBe("keep separate");
	expect(await Bun.file(path.join(current, "other")).exists()).toBe(false);
	expect(await Bun.file(path.join(current, "nested", "saved")).text()).toBe("before upgrade");
}, 60_000);

test("a fresh engine creates only its own state directory", async () => {
	const layout = await makeLayout();
	const engine = await h.start(layout);
	engine.endInput();
	expect(await engine.exited).toBe(0);
	expect(await fs.readdir(path.join(layout.engineHome, "state"))).toEqual(["lina-engine"]);
}, 60_000);

test("a blocked move fails without replacing either path and can be retried", async () => {
	const layout = await makeLayout();
	const state = path.join(layout.engineHome, "state");
	const old = path.join(state, "omp");
	const current = path.join(state, "lina-engine");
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
