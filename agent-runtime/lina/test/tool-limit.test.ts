/** The `timeout` a `bash` call runs with under the core's tool limit (docs/core/engine.md, the `lina` entry). */
import { expect, test } from "bun:test";
import { TOOL_TIMEOUTS } from "../../packages/coding-agent/src/tools/tool-timeouts";
import { limitedTimeout } from "../host-tools";

const engineDefault = TOOL_TIMEOUTS.bash.default;

test.each([
	["a timeout above the limit is the limit", 600, 60, 60],
	["no deadline (0) is the limit", 0, 60, 60],
	["none, under a limit shorter than the engine's default, is the limit", undefined, 60, 60],
	["none, under a limit longer than the engine's default, stays the default", undefined, engineDefault + 1, undefined],
	["none, under a limit equal to the engine's default, stays the default", undefined, engineDefault, undefined],
	["a timeout below the limit stays", 5, 60, undefined],
	["a timeout equal to the limit stays", 60, 60, undefined],
] as const)("%s", (_name, asked, limit, runs) => {
	expect(limitedTimeout(asked, limit)).toBe(runs);
});

test("a kernel cell without a timeout is held to a limit between the defaults of the two tools", () => {
	const limit = engineDefault + 1;
	expect([limitedTimeout(undefined, limit, "kernel"), limitedTimeout(undefined, limit, "bash")]).toEqual([limit, undefined]);
});
