import { describe, expect, it } from "vitest";
import { opened, popped, sameSide, synced, under, type SideItem, type SideStack } from "./side";

const agent: SideItem = { kind: "agent" };
const activity: SideItem = { kind: "activity" };
const goal: SideItem = { kind: "item", id: "G1" };
const todo: SideItem = { kind: "item", id: "T1" };
const report = (version?: number): SideItem => (version === undefined ? { kind: "report", id: "R1" } : { kind: "report", id: "R1", version });

describe("the sidebar's stack (lina-app#514)", () => {
  it("compares items by what they show", () => {
    expect(sameSide(goal, { kind: "item", id: "G1" })).toBe(true);
    expect(sameSide(goal, todo)).toBe(false);
    expect(sameSide(report(), report(2))).toBe(false);
    expect(sameSide(report(2), report(2))).toBe(true);
    expect(sameSide({ kind: "result", run: "r", path: "a/b" }, { kind: "result", run: "r", path: "a/b" })).toBe(true);
    expect(sameSide(agent, activity)).toBe(false);
    expect(sameSide(undefined, undefined)).toBe(true);
    expect(sameSide(agent, undefined)).toBe(false);
  });

  it("puts the agent's page under everything else", () => {
    expect(under(agent)).toEqual([agent]);
    expect(under(goal)).toEqual([agent, goal]);
  });

  it("starts over from the agent's page when opened from the chat", () => {
    expect(opened([agent, goal, todo], activity, "chat")).toEqual([agent, activity]);
    expect(opened([], goal, "chat")).toEqual([agent, goal]);
    expect(opened([agent, goal], agent, "chat")).toEqual([agent]);
  });

  it("puts an item on top when opened from inside the panel", () => {
    expect(opened([agent, activity], goal, "panel")).toEqual([agent, activity, goal]);
    expect(opened([agent, goal], agent, "panel")).toEqual([agent]);
    expect(opened([agent, goal], goal, "panel")).toEqual([agent, goal]);
  });

  it("replaces the report on top when it is opened at another version", () => {
    expect(opened([agent, report()], report(2), "panel")).toEqual([agent, report(2)]);
    expect(opened([agent, report(2)], report(), "panel")).toEqual([agent, report()]);
    expect(opened([agent, goal], report(), "panel")).toEqual([agent, goal, report()]);
    expect(opened([agent, report()], { kind: "report", id: "R2" }, "panel")).toEqual([agent, report(), { kind: "report", id: "R2" }]);
  });

  it("goes back one step and never below the agent's page", () => {
    expect(popped([agent, goal, todo])).toEqual([agent, goal]);
    expect(popped([agent])).toEqual([agent]);
    expect(popped([])).toEqual([]);
  });

  describe("synced to the address", () => {
    const stack: SideStack = [agent, activity, goal];
    it("closes and clears when the address names no sidebar", () => {
      expect(synced(stack, undefined)).toEqual([]);
    });
    it("keeps the stack when the top is the same", () => {
      expect(synced(stack, goal)).toBe(stack);
    });
    it("pops when the address names the entry below the top", () => {
      expect(synced(stack, activity)).toEqual([agent, activity]);
    });
    it("starts from the agent's page for anything else", () => {
      expect(synced(stack, todo)).toEqual([agent, todo]);
      expect(synced([], goal)).toEqual([agent, goal]);
      expect(synced(stack, agent)).toEqual([agent]);
    });
  });
});
