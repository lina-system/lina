import { expect, it } from "bun:test";
import { findCompactMode, parseCompactArgs } from "@lina-agent-runtime/coding-agent/session/compact-modes";

it("looks up trimmed, case-insensitive mode names without assuming a fallback", () => {
	expect(findCompactMode("  REMOTE ")?.name).toBe("remote");
	expect(findCompactMode("bogus")).toBeUndefined();
});

it.each([
	["   ", {}],
	["remote   keep auth details", { mode: "remote", instructions: "keep auth details" }],
	["summarize the auth flow", { instructions: "summarize the auth flow" }],
])("parses %j", (input, expected) => expect<unknown>(parseCompactArgs(input)).toEqual(expected));
