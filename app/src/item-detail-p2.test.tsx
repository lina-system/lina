import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { GoalItem, Run, TaskItem } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { REPORT_IDS } from "./fixtures/reports";
import { generateScene, MANY_FINISHED } from "./fixtures/synthetic";
import { story } from "./model/story";

// lina-app#305's follow-up: three gaps of an item's detail (why first, then history).

async function open(hash: string, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

test("a follow-up links the task it follows when that task is older than the newest closed rows the lists read", async () => {
  const now = Math.floor(Date.now() / 1000);
  const source = new SyntheticSource({ now, manyFinished: true });
  // k-105 closed before every one of the MANY_FINISHED tasks: outside the first page of the final rows.
  const earlier = source.scene.rows.find((row) => row.id === "k-105")!;
  (earlier as { since: number }).since = now - (MANY_FINISHED + 10) * 3 * 3600;
  const view = await open("#/items/k-106", source);
  const follows = await waitFor(() => view.getByTestId("item-follows"));
  expect(within(follows).getByRole("link").textContent).toBe(earlier.title);
});

test("a task opened at its item address shows the report that belongs to it", async () => {
  const view = await open("#/items/k-101", new SyntheticSource({ delegatedTodos: true, reports: true }));
  const box = await waitFor(() => view.getByTestId("card-reports"));
  await waitFor(() => expect(within(box).getByTestId("report-card").getAttribute("data-report")).toBe(REPORT_IDS.long));
});

test("a done task's history ends with its close and the result the agent wrote", () => {
  const scene = generateScene(undefined, { now: 1_800_000_000 });
  const done = scene.rows.find((row) => row.id === "k-105")!;
  const { history } = story(done, scene.rows);
  expect(history[history.length - 1].text).toContain(done.line);
});

function checkedRuns(source: SyntheticSource): TaskItem {
  const task = source.scene.rows.find((row): row is TaskItem => row.kind === "task" && row.id === "k-104");
  if (!task) throw new Error("k-104");
  const base = task.task.runs[0];
  const run = (attempt: number, state: Run["state"]): Run => ({ ...base, attempt, state, line: null, artifacts: [], at: base.at + attempt });
  task.task.runs = [run(1, "unverified"), run(2, "proven"), run(3, "accepted"), run(4, "rejected")];
  return task;
}

test("a card's run reads the core's check in its story and its item history, and an unverified run never reads 완료", async () => {
  const now = Math.floor(Date.now() / 1000);
  const source = new SyntheticSource({ now });
  const task = checkedRuns(source);
  const told = story(task, source.scene.rows).history.filter((line) => line.kind === "run").map((line) => line.text);
  expect(told).toEqual(["검증 중", "검증 통과", "검증 통과", "검증 실패"]);

  const item = await open("#/items/k-104", source);
  const itemRows = [...(await waitFor(() => item.getByTestId("item-history"))).querySelectorAll("[data-testid=history-row]")].map((row) => row.textContent ?? "");
  expect(itemRows.filter((row) => row.includes("검증"))).toEqual([
    expect.stringContaining("검증 중"),
    expect.stringContaining("검증 통과"),
    expect.stringContaining("검증 통과"),
    expect.stringContaining("검증 실패"),
  ]);
  expect(itemRows.find((row) => row.includes("검증 중"))).not.toContain("완료");
});

// lina-app#411: a run's line is its state word and its line, with no tool, cause or machine.
test("a task's record reads each run as its time, its state word and its line, and a run with no line as its state word alone", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const task = source.scene.rows.find((row): row is TaskItem => row.kind === "task" && row.id === "k-103")!;
  const machines = task.task.runs.map((run) => run.machine ?? "");
  task.task.runs = task.task.runs.map((run) => ({ ...run, tool: "codex", cause: "timeout" }) as Run);
  const view = await open("#/items/k-103", source);
  const rows = [...(await waitFor(() => view.getByTestId("item-history"))).querySelectorAll("[data-kind=run]")].map((row) => row.textContent ?? "");
  expect(rows).toHaveLength(3);
  expect(rows[0]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 검증 통과 · 오류 문구 초안을 남김$/);
  expect(rows[1]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 검증 통과$/);
  expect(rows[2]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 중단됨$/);
  for (const row of rows) for (const word of ["codex", "timeout", ...machines]) expect(row).not.toContain(word);
});

// lina-app#437: a task that ran twice has both runs in its record, the first first.
test("a task that ran twice reads both runs oldest first, each its state word and its own line", () => {
  const scene = generateScene(undefined, { now: 1_800_000_000 });
  const task = scene.rows.find((row): row is TaskItem => row.kind === "task" && row.id === "k-103")!;
  const base = task.task.runs[0];
  task.task.runs = [
    { ...base, attempt: 1, state: "rejected", line: "초안을 남김", at: base.at },
    { ...base, attempt: 2, state: "unverified", line: null, at: base.at + 1200 },
  ];
  const runs = story(task, scene.rows).history.filter((line) => line.kind === "run");
  expect(runs.map((line) => line.text)).toEqual(["검증 실패 · 초안을 남김", "검증 중"]);
});

test("a goal's why draws its bullet lines as a list and its other lines as text", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const goal = source.scene.rows.find((row) => row.id === "G1")!;
  (goal as GoalItem).goal.purpose = "릴리스 전에 끝낼 일:\n- 바뀐 점을 모두 적음\n* 노트를 한곳에 올림";
  const view = await open("#/items/G1", source);
  const why = await waitFor(() => view.getByTestId("item-why"));
  expect(within(why).getByText("릴리스 전에 끝낼 일:").tagName).toBe("P");
  expect(within(why).getAllByRole("listitem").map((item) => item.textContent)).toEqual(["바뀐 점을 모두 적음", "노트를 한곳에 올림"]);
});

// lina-app#489: a goal's 왜 is its purpose as the person wrote it, never its direction; a task's is its purpose, never its check.
test("a goal shows its purpose under 왜 and never its direction, and no 왜 without a purpose", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const goal = source.scene.rows.find((row): row is GoalItem => row.id === "G1")!;
  goal.goal.purpose = "다음 달 안에 모임 날짜를 정하려고 (#1699 참고)";
  goal.goal.direction = "모임 날짜가 달력에 올라감";
  const view = await open("#/items/G1", source);
  const why = await waitFor(() => view.getByTestId("item-why"));
  expect(within(why).getByText("다음 달 안에 모임 날짜를 정하려고 (#1699 참고)")).toBeTruthy();
  expect(view.container.textContent).not.toContain("모임 날짜가 달력에 올라감");
  view.unmount();

  const bare = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const plain = bare.scene.rows.find((row): row is GoalItem => row.id === "G1")!;
  plain.goal.purpose = null;
  plain.goal.direction = "모임 날짜가 달력에 올라감";
  const none = await open("#/items/G1", bare);
  await waitFor(() => expect(none.getByTestId("detail-pane").textContent).toContain(plain.title));
  expect(none.queryByTestId("item-why")).toBeNull();
  expect(none.container.textContent).not.toContain("모임 날짜가 달력에 올라감");
});

test("a task shows its purpose under 왜 and never its check, and no 왜 without a purpose", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const tasks = source.scene.rows.filter((row): row is TaskItem => row.kind === "task");
  tasks[0].task.purpose = "모두가 올 수 있는 날을 고르려고";
  const view = await open(`#/items/${tasks[0].id}`, source);
  const why = await waitFor(() => view.getByTestId("item-why"));
  expect(why.textContent).toContain("모두가 올 수 있는 날을 고르려고");
  expect(why.textContent).not.toContain(tasks[0].task.done_when);
  view.unmount();

  const none = await open(`#/items/${tasks[1].id}`, source);
  await waitFor(() => none.getByTestId("item-history"));
  expect(none.queryByTestId("item-why")).toBeNull();
  expect(none.container.textContent).not.toContain(tasks[1].task.done_when);
});
