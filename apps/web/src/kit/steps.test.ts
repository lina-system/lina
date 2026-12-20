import { describe, expect, it } from "vitest";
import type { AgentTalkEvent, UsedTool } from "../../../client/src/api/client";
import type { TalkBubble } from "../screens/talk";
import { keptStep, withStep } from "./steps";

const pages = [1, 2, 3, 4].map((i) => ({ title: `Page ${i}`, url: `https://site${i}.example/` }));
const frame = (event: "tool.started" | "tool.completed" | "tool.failed", found?: UsedTool["found"]) =>
  ({ event, data: { call_id: "s-1", tool_name: "web_search", preview: "quiet keyboards", step: "searching_the_web", ...(found ? { found } : {}) } }) as unknown as AgentTalkEvent;

describe("what a search found (lina#686)", () => {
  it("keeps at most three pages of a step from the history, and none of a step that found nothing", () => {
    const used: UsedTool = { call_id: "s-1", tool_name: "web_search", step: "searching_the_web", preview: "quiet keyboards", state: "done", ms: 2400, found: { trust: "untrusted", pages } };
    expect(keptStep(used).found).toEqual(pages.slice(0, 3));
    expect(keptStep({ ...used, found: undefined }).found).toBeUndefined();
  });

  it("takes the pages a live search found when it completes, and none when it failed", () => {
    const started = withStep([], frame("tool.started"));
    const found = { trust: "untrusted" as const, pages: pages.slice(0, 2) };
    const done = (bubbles: readonly TalkBubble[]) => bubbles[0].steps?.[0];
    expect(done(withStep(started, frame("tool.completed", found)))?.found).toEqual(pages.slice(0, 2));
    expect(done(withStep(started, frame("tool.failed", found)))?.found).toBeUndefined();
  });
});
