import { expect, test } from "bun:test";
import { makeLayout, say, useHarness, userTexts } from "./engine-process";

const h = useHarness();

test("a steer in the same write as the opening say stays in that turn", async () => {
	const engine = await h.open(await makeLayout());
	h.recorder.script({ text: "one" }, { text: "two" });
	engine.sendLine(`${JSON.stringify(say("start here"))}\n${JSON.stringify(say("also this"))}`);

	expect(await engine.untilSettled()).toEqual({ type: "settled", says: 2, outcome: "completed" });
	expect(userTexts(h.recorder.chatBodies.slice(-1))).toEqual(["start here", "also this"]);
}, 90_000);
