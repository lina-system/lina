import { expect, test } from "vitest";
import { nextSeen } from "./seen";

// lina-app#514: what this device keeps moves only for a chat that has drawn its messages.

const kept = new Map([["a", 10]]);

test("a chat that drew its messages is kept at its last message", () => {
  expect(nextSeen(kept, "b", 20, true)).toEqual(new Map([["a", 10], ["b", 20]]));
  expect(nextSeen(kept, "a", 30, true)).toEqual(new Map([["a", 30]]));
});

test("a chat that has not drawn its messages leaves what was kept", () => {
  expect(nextSeen(kept, "b", 20, false)).toBe(kept);
  expect(nextSeen(kept, "a", 30, false)).toBe(kept);
});

test("no chat on the screen, no time yet, or the time already kept leaves what was kept", () => {
  expect(nextSeen(kept, null, 20, true)).toBe(kept);
  expect(nextSeen(kept, "b", null, true)).toBe(kept);
  expect(nextSeen(kept, "a", 10, true)).toBe(kept);
});
