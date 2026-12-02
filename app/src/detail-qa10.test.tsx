import { expect, test } from "vitest";
import { stateLabel } from "./words";

// lina-app#174: UI QA round 10 on scenes shaped like the hub's response: to-dos `waiting` with `feedback`,
// `blocked_by_item`, `decision` and `hold`; a read-only stopped card whose worker run record repeats its comments (one a
// machine notice by its author) and holds one the card does not; the read-only line's link to the agent's 대화.




const twice = /대기.*대기/;

test("a record waiting on feedback, another to-do, a decision or a hold reads one wait word, never 대기 twice", () => {
  expect(stateLabel("waiting", "feedback")).toBe("피드백 대기");
  expect(stateLabel("waiting", "decision")).toBe("결정 대기");
  expect(stateLabel("waiting", "blocked_by_item")).toBe("다른 일 대기");
  expect(stateLabel("waiting", "hold")).toBe("대기 · 보류");
  expect(stateLabel("stopped", "feedback")).toBe("중단됨 · 피드백 대기");
  for (const reason of ["feedback", "decision", "blocked_by_item", "hold", "review", null])
    for (const state of ["planned", "in_progress", "waiting", "stopped", "done"] as const) expect(stateLabel(state, reason), `${state} ${reason}`).not.toMatch(twice);
});
