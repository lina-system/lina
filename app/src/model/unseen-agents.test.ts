import { expect, test } from "vitest";
import { unseenAgents } from "./index";

// lina-app#514: the chat list marks an agent whose conversation has a message newer than the last this device showed.

const agent = (id: string, lastMessageAt: number | null) => ({ id, lastMessageAt });

test("a message newer than the one last shown marks the agent; the same or an older one does not", () => {
  const seen = new Map([["a", 100], ["b", 100], ["c", 100]]);
  expect([...unseenAgents([agent("a", 101), agent("b", 100), agent("c", 50)], seen)]).toEqual(["a"]);
});

test("an agent never shown here is marked when it has a message, and not when it has none", () => {
  expect([...unseenAgents([agent("a", 0), agent("b", null)], new Map())]).toEqual(["a"]);
});
