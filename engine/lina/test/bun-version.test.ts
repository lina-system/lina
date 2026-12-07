import { expect, test } from "bun:test";
import { bunIsRecentEnough, minimumBun } from "../checks/bun-version";

test("a bun older than the engine's minimum is refused, the minimum and later are accepted", () => {
	expect(bunIsRecentEnough("1.4.3", "1.4.4")).toBe(false);
	expect(bunIsRecentEnough("1.4.0", "1.4.4")).toBe(false);
	expect(bunIsRecentEnough("1.4.4", "1.4.4")).toBe(true);
	expect(bunIsRecentEnough("1.10.0", "1.4.4")).toBe(true);
	expect(bunIsRecentEnough(Bun.version)).toBe(true);
	expect(minimumBun).toMatch(/^\d+\.\d+\.\d+$/);
});
