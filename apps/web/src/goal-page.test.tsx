import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { GoalItem, Run, TaskItem } from "../../client/src/api/client";
import { goalChecks, goalOutputs, goalSteps } from "../../client/src/model/goal-plan";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, typeText } from "./test/helpers";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

const NOW = 1_800_000_000;
function scene() {
  const source = new SyntheticSource({ now: NOW });
  const goalOf = (id: string) => source.scene.rows.find((row): row is GoalItem => row.kind === "goal" && row.id === id)!;
  const first = source.scene.rows.find((row): row is TaskItem => row.kind === "task" && row.goal_id === "G1")!;
  const run = (id: string, state: Run["state"], at: number, artifacts: string[] = []): Run => ({ ...first.task.runs[0], run: id, attempt: at, state, mid_state: null, at, artifacts });
  const task = (n: number, state: TaskItem["state"], runs: Run[], done_when = `조건 ${n}`): TaskItem => ({ ...first, id: `s-${n}`, title: `단계 ${n}`, state, detail: [], task: { ...first.task, n, after: [], done_when, runs } });
  const serve = (...tasks: TaskItem[]) => { source.scene.rows.splice(0, source.scene.rows.length, ...source.scene.rows.filter((row) => row.kind !== "task" || row.goal_id !== "G1"), ...tasks); };
  return { source, goalOf, run, task, serve };
}

test("a newer output that has not passed leaves the last one that passed in reach, and a try without files replaces nothing", () => {
  const { run, task } = scene();
  const steps = [task(1, "running", [run("a", "accepted", 1, ["a.md"]), run("b", "proven", 2, ["b.md"]), run("c", "rejected", 3, ["c.md"]), run("d", "cancelled", 4)])];
  const { latest, usable, earlier } = goalOutputs(steps);
  expect([latest?.run.run, usable?.run.run, earlier.map((each) => each.run.run)]).toEqual(["c", "b", ["a"]]);
  expect(goalOutputs([task(1, "done", [run("a", "proven", 1, ["a.md"])])]).usable).toBeUndefined();
});

test("a check reads as the core's only when the proofs agree with the core's own count", () => {
  const { goalOf, run, task } = scene(), goal = goalOf("G1");
  const steps = goalSteps(goal, [task(1, "done", [run("a", "proven", 1)]), task(2, "done", [run("b", "accepted", 1)]), task(3, "running", [run("c", "checking", 1)])]);
  const by = (verified: number) => { goal.goal.tasks_verified = verified; return goalChecks(goal, steps).map((check) => check.by); };
  expect(by(1)).toEqual(["core", "agent", null]);
  // The core holds one proof back for a recheck.
  expect(by(0)).toEqual([null, "agent", null]);
});

test("a goal without steps, outputs, checks, sources or linked goals shows none of those parts", async () => {
  const { source, serve } = scene();
  serve();
  const view = await openApp("#/threads/ag-1/G1", { source });
  const page = within(await view.findByTestId("goal-page"));
  await waitFor(() => expect(view.store.status("automations", "ag-1")).toBe("ok"));
  for (const part of ["goal-steps", "goal-latest", "goal-checks", "goal-sources", "thread-linked", "thread-check"]) expect(page.queryByTestId(part), part).toBeNull();
  expect(page.queryAllByRole("heading")).toEqual([]);
});

test("a goal that ended a part of another names that goal as its parent, and one the core does not list leaves no trace", async () => {
  const { source, goalOf } = scene(), parent = goalOf("G4");
  parent.goal.finish = { proven: [], not_proven: [], decisions: [], expected: null, result: null, delegated: [{ task: "t", n: 1, title: "맡긴 일", done_when: "끝남", goal: "G1" }, { task: "u", n: 2, title: "숨은 일", done_when: "끝남", goal: "hidden-goal" }] };
  const view = await openApp("#/threads/ag-1/G1", { source });
  const row = await view.findByTestId("thread-linked");
  expect([row.getAttribute("href"), row.querySelector("small")!.textContent]).toEqual(["#/threads/ag-1/G4", "상위 목표 · 완료"]);
  fireEvent.click(row);
  // The parent lists its readable part alone.
  await waitFor(() => expect(view.store.status("item", "hidden-goal")).toBe("missing"));
  await waitFor(() => expect(view.getAllByTestId("thread-linked").map((each) => each.getAttribute("href"))).toEqual(["#/threads/ag-1/G1"]));
  expect(view.getByTestId("goal-page").textContent).not.toMatch(/hidden-goal|숨은 일/);
});

test("a parent the list no longer holds is named once it was read by its address", async () => {
  const { source, goalOf } = scene(), read = source.read.bind(source);
  goalOf("G4").goal.finish = { proven: [], not_proven: [], decisions: [], expected: null, result: null, delegated: [{ task: "t", n: 1, title: "맡긴 일", done_when: "끝남", goal: "G1" }] };
  vi.spyOn(source, "read").mockImplementation((async (name: "items", id?: string) => {
    const result = await read(name, id);
    return "data" in result && name === "items" ? { ...result, data: { ...result.data, items: result.data.items.filter((item) => item.id !== "G4") } } : result;
  }) as typeof source.read);
  const view = await openApp("#/threads/ag-1/G4", { source });
  fireEvent.click(await view.findByTestId("thread-linked"));
  await waitFor(() => expect(location.hash).toBe("#/threads/ag-1/G1"));
  await waitFor(() => expect(view.getAllByTestId("thread-linked").map((each) => each.getAttribute("href"))).toEqual(["#/threads/ag-1/G4"]));
  expect(view.store.listed().some((item) => item.id === "G4")).toBe(false);
});

test("a message sent from the page goes to the goal alone and opens the conversation that shows it", async () => {
  const { source } = scene(), item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
  const view = await openApp("#/threads/ag-1/G1", { source });
  await view.findByTestId("goal-talk-open");
  typeText(await view.findByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "순서를 바꿔 주세요");
  fireEvent.click(view.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
  expect(item.mock.calls[0][0]).toBe("G1");
  expect(agent).not.toHaveBeenCalled();
  expect(location.hash).toBe("#/threads/ag-1/G1/talk");
  await waitFor(() => expect(view.getAllByTestId("talk-mine").at(-1)!.textContent).toContain("순서를 바꿔 주세요"));
});
