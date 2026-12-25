import { expect, test } from "bun:test";
import { StreamMask } from "../src/exec/stream-mask";

const mask = () => new StreamMask(["invented-token", "invented-token-long", "abc"], "#");

test("every way to split a text gives the same masked text", () => {
	const text = "a invented-token b inventinvented-token-long abcabab c invented-tokeninvented-token-lon.";
	const expected = "a # b invent# #abab c ##-lon.";
	for (let first = 0; first <= text.length; first++) {
		for (let second = first; second <= text.length; second++) {
			const stream = mask();
			const pieces = [text.slice(0, first), text.slice(first, second), text.slice(second)];
			expect(pieces.map(piece => stream.push(piece)).join("") + stream.pause()).toBe(expected);
		}
	}
});

test("a whole text is searched apart from the stream", () => {
	const stream = mask();
	expect([stream.finds("x abc y"), stream.finds("x inven"), stream.finds("x in"), stream.masked]).toEqual([
		true,
		true,
		false,
		false,
	]);
});

test("a pause hides the long start of a value, and what completes it later is masked", () => {
	const stream = mask();
	expect(stream.push("see invented-to") + stream.pause()).toBe("see #");
	expect(stream.pause()).toBe("");
	expect(stream.push("ken.")).toBe("#.");
	expect(stream.push("so inv") + stream.pause()).toBe("so inv");
	expect(stream.push("ite") + stream.pause()).toBe("ite");
});
