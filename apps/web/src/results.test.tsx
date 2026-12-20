import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { ChangeEvent, GoalItem } from "../../client/src/api/client";
import { routesFor } from "../../client/src/data/live";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGoalTab } from "./test/helpers";
import { THREAD_WORD } from "../../client/src/words";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

class ResultSource extends SyntheticSource {
  committed(id: string) {
    const event: ChangeEvent = { source: "goals", kind: "run", id, at: 2 };
    this.changed(event);
    return event;
  }
}

function fileScene() {
  const source = new ResultSource({ manyFinished: true });
  const task = source.scene.rows.find((row) => row.id === "k-105");
  const sibling = source.scene.rows.find((row) => row.id === "k-106");
  const todo = source.scene.rows.find((row) => row.id === "G3-ask");
  if (task?.kind !== "task" || sibling?.kind !== "task" || todo?.kind !== "todo") throw new Error("missing task or to-do");
  task.since = 1;
  todo.conversation_id = null;
  const first = task.task.runs[0];
  task.task.runs = [
    { ...first, run: "earlier", state: "rejected", artifacts: ["folder/a #1.md"] },
    { ...first, run: "later", attempt: 2, artifacts: ["summary.txt", "folder/a #1.md"] },
  ];
  sibling.task.runs = [{ ...first, run: "other", artifacts: ["other.md"] }];
  return source;
}

test("an open goal shows the source revision when a Desk commit retry succeeds", async () => {
  const source = fileScene();
  const task = source.scene.rows.find((row) => row.id === "k-105");
  if (task?.kind !== "task") throw new Error("missing task");
  const run = task.task.runs[1];
  task.task.runs = [{ ...run, artifacts: [] }];
  const origin = { file: { repo: "inbox", path: "news.txt" }, version: "original", commit: "first" };
  const file = { task: task.id, run: run.run, repo: "inbox", path: "G3/summary.txt", commit: "saved123", version: "version1" };
  source.goalSources = async (goal) => ({ kind: "data", at: 1, data: { goal, sources: [
    { instruction: "instruction", origin, files: task.task.runs[0].artifacts.length ? [file] : [] },
  ] } });
  const view = await openApp("#/talk/ag-3/items/G3", { source });
  await openGoalTab(view, "results");
  await view.findByRole("button", { name: /original/ });
  expect(view.queryByRole("link", { name: /saved123/ })).toBeNull();
  task.task.runs = [{ ...run, artifacts: ["summary.txt"] }];
  await view.store.invalidate(routesFor([source.committed(run.run)], view.store));
  const link = await view.findByRole("link", { name: /summary.txt.*saved123.*version1/ });
  expect(link.getAttribute("href")).toBe("#/runs/later/summary.txt");
});

for (const id of ["G3", "G3-ask"]) {
  test.each([true, false])("%s selects the exact run and nested file once in the detail panel", async (wide) => {
    const source = fileScene();
    const read = vi.spyOn(source, "runFile").mockImplementation(async (run) => {
      const blob = new Blob([`${run} document`]);
      return { ok: true, kind: "bytes", size: blob.size, blob };
    });
    const view = await openApp(`#/talk/ag-3/items/${id}`, { source, wide });
    if (id === "G3") await openGoalTab(view, "results");
    const box = within(await view.findByTestId("item-results"));
    await box.findByRole("link", { name: "summary.txt" });
    expect(view.store.listed().some((row) => row.id === "k-105")).toBe(false);
    expect(Boolean(box.queryByRole("link", { name: "other.md" }))).toBe(id === "G3");
    expect(read).not.toHaveBeenCalled();
    const links = box.getAllByRole("link", { name: "folder/a #1.md" });
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["#/runs/earlier/folder/a%20%231.md", "#/runs/later/folder/a%20%231.md"]);
    const passed = box.getAllByRole("group", { name: /검증 통과/ }).find((group) => group.textContent?.includes("summary.txt"));
    if (!passed) throw new Error("missing verified result");
    fireEvent.click(within(passed).getByRole("link", { name: "folder/a #1.md" }));
    await view.findByText("later document");
    expect(read).toHaveBeenCalledExactlyOnceWith("later", "folder/a #1.md");
    fireEvent.click(view.getByTestId("side-back"));
    const returned = within(await view.findByTestId("item-results"));
    const rejected = await returned.findByRole("group", { name: /검증 실패/ });
    fireEvent.click(within(rejected).getByRole("link", { name: "folder/a #1.md" }));
    await view.findByText("earlier document");
    expect(view.queryByText("later document")).toBeNull();
    expect(read).toHaveBeenCalledTimes(2);
    expect(read).toHaveBeenLastCalledWith("earlier", "folder/a #1.md");
  });
}

test("a goal's thread ends with its progress, the goals linked to it with their states, and the files its runs left", async () => {
  const source = fileScene(), goals = source.scene.rows.filter((row): row is GoalItem => row.kind === "goal" && row.agent === "ag-3");
  const goal = goals.find((row) => row.id === "G3"), [before, after] = goals.filter((row) => row.id !== "G3");
  if (!goal || !before || !after) throw new Error("missing goals");
  // Older than the finished items the list loads, so only its own address has it.
  Object.assign(before, { state: "done", since: 1 });
  Object.assign(goal.goal, { follows: before.id, followed_by: [after.id] });
  const view = await openApp("#/threads/ag-3/G3", { source });
  expect((await view.findByTestId("thread-progress")).getAttribute("href")).toBe("#/goals/G3");
  await waitFor(() => expect(view.getAllByTestId("thread-linked").map((row) => [row.getAttribute("href"), row.querySelector("strong")?.textContent, row.querySelector("small")?.textContent])).toEqual([
    [`#/threads/ag-3/${before.id}`, before.title, `${THREAD_WORD.earlier} · 완료`],
    [`#/threads/ag-3/${after.id}`, after.title, expect.stringMatching(new RegExp(`^${THREAD_WORD.later} · .+`))],
  ]));
  expect(view.store.listed().some((row) => row.id === before.id)).toBe(false);
  const outputs = within(await view.findByTestId("goal-outputs"));
  await outputs.findByRole("link", { name: "summary.txt" });
  expect(new Set(outputs.getAllByRole("link").map((link) => link.getAttribute("href")))).toContain("#/runs/later/summary.txt");
});

test("only indistinguishable files need their original attempt numbers", async () => {
  const source = fileScene();
  const task = source.scene.rows.find((row) => row.id === "k-105");
  if (task?.kind !== "task") throw new Error("missing task");
  const [first, last] = task.task.runs;
  task.task.runs = [
    first,
    { ...first, run: "different", attempt: 2, artifacts: ["other/a #1.md"] },
    { ...first, run: "repeat", attempt: 3 },
    { ...last, attempt: 4 },
  ];
  const view = await openApp("#/items/G3-ask", { source });
  const box = within(await view.findByTestId("item-results"));
  expect(box.getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent)).toEqual([
    `${task.title} · 검증 실패 · 실행 1`,
    `${task.title} · 검증 실패`,
    `${task.title} · 검증 실패 · 실행 3`,
    `${task.title} · 검증 통과`,
  ]);
});

test("a to-do without a linked task does not inherit every file of its goal", async () => {
  const source = fileScene(), todo = source.scene.rows.find((row) => row.id === "G3-ask");
  if (!todo) throw new Error("missing to-do");
  todo.task_id = null;
  const view = await openApp("#/items/G3-ask", { source });
  await view.findByTestId("screen-item");
  expect(view.queryByTestId("item-results")).toBeNull();
});

test("losing access before selection does not open the file or fetch a Desk copy", async () => {
  const source = fileScene();
  const desk = vi.spyOn(source, "deskFile"), lookup = vi.spyOn(source, "deskLookup");
  const view = await openApp("#/items/G3-ask", { source });
  const link = await view.findByRole("link", { name: "summary.txt" });
  const read = vi.spyOn(source, "runFile").mockResolvedValue({ ok: false, status: 403 });
  fireEvent.click(link);
  await waitFor(() => expect(view.store.denied).toBe(true));
  expect(read).toHaveBeenCalledExactlyOnceWith("later", "summary.txt");
  expect(desk).not.toHaveBeenCalled();
  expect(lookup).not.toHaveBeenCalled();
});
