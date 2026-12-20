import { expect, test } from "bun:test";
import * as path from "node:path";
import { getNativesDir } from "@lina-agent-runtime/utils/dirs";
import { initLoaderContext } from "../../packages/natives/native/loader-state.js";
import { makeLayout } from "./engine-process";

test("the old native directory variable cannot redirect the loader or the workspace", async () => {
	const layout = await makeLayout();
	const previous = process.env.PI_NATIVES_DIR;
	const current = process.env.LINA_AGENT_RUNTIME_NATIVES_DIR;
	const beforeRename = process.env.LINA_ENGINE_NATIVES_DIR;
	const locations = () => [getNativesDir(), initLoaderContext({ isCompiledBinary: true }).nativesDir];
	try {
		delete process.env.LINA_AGENT_RUNTIME_NATIVES_DIR;
		delete process.env.LINA_ENGINE_NATIVES_DIR;
		delete process.env.PI_NATIVES_DIR;
		const defaults = locations();
		process.env.PI_NATIVES_DIR = path.join(layout.root, "ignored");
		expect(locations()).toEqual(defaults);
		const shared = path.join(layout.engineHome, "natives");
		process.env.LINA_ENGINE_NATIVES_DIR = shared;
		expect(locations()).toEqual([shared, shared]);
		const renamed = path.join(layout.engineHome, "renamed-natives");
		process.env.LINA_AGENT_RUNTIME_NATIVES_DIR = renamed;
		expect(locations()).toEqual([renamed, renamed]);
	} finally {
		if (beforeRename === undefined) delete process.env.LINA_ENGINE_NATIVES_DIR;
		else process.env.LINA_ENGINE_NATIVES_DIR = beforeRename;
		if (previous === undefined) delete process.env.PI_NATIVES_DIR;
		else process.env.PI_NATIVES_DIR = previous;
		if (current === undefined) delete process.env.LINA_AGENT_RUNTIME_NATIVES_DIR;
		else process.env.LINA_AGENT_RUNTIME_NATIVES_DIR = current;
	}
});
