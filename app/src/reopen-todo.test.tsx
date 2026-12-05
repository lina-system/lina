import { render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import type { TodoItem } from "./api/client";
import { App } from "./app";
import { Actions } from "./ui/actions";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { reopenable } from "./model/items";
import { story } from "./model/story";
import { dayLabel } from "./time";
import { W } from "./words";

// lina-app#398: in 완료 the mark of a to-do the person ended opens it again (lina#1639); one an answer or the core ended
// keeps a plain mark, and a refusal leaves the row in 완료 with the core's reason.

const ended = (by: TodoItem["todo"]["answered_by"]): TodoItem => ({
  id: "t",
  kind: "todo",
  title: "우표 사기",
  state: "done",
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: false,
  goal_id: null,
  task_id: null,
  conversation_id: null,
  due: null,
  todo: { answer: "", answered_by: by, answer_source: by === "agent" ? "this_turn" : null, note: null, opened_by: "person", judgement: false, endable: true, material: "", options: [], reason: "", recommend: "" },
});

test("only a to-do the person ended opens again; one an answer or the core ended keeps a plain mark", () => {
  expect(reopenable(ended("person"))).toBe(true);
  expect(reopenable(ended("agent"))).toBe(false);
  expect(reopenable(ended("core"))).toBe(false);
});

async function finishedT3(source: SyntheticSource) {
  await source.answer("T3", { text: "" });
  window.history.replaceState(null, "", "/app/#/todos");
  const view = render(<App store={new Store(source)} />);
  (await waitFor(() => view.getByTestId("todo-finished-toggle"))).click();
  const row = await waitFor(() => within(view.getByTestId("todo-finished")).getAllByTestId("finished-row").find((each) => each.dataset.id === "T3")!);
  return { view, row };
}

test("a tap on the mark of a to-do the person ended puts it back among the open to-dos", async () => {
  const source = new SyntheticSource({ todoList: true });
  const { view, row } = await finishedT3(source);
  (row.querySelector(".item-card-mark") as HTMLButtonElement).click();
  await waitFor(() => expect(view.getAllByTestId("todo-row").some((each) => each.dataset.id === "T3")).toBe(true));
  expect(view.queryAllByTestId("finished-row").some((each) => each.dataset.id === "T3")).toBe(false);
});

test("a refused reopen keeps the row in 완료 and says why", async () => {
  const source = new SyntheticSource({ todoList: true });
  const { view, row } = await finishedT3(source);
  vi.spyOn(source, "reopen").mockResolvedValue({ ok: false, status: 409, detail: "the to-do is open, or an answer or the core ended it" });
  (row.querySelector(".item-card-mark") as HTMLButtonElement).click();
  await waitFor(() => expect(within(row).getByTestId("write-error").textContent).toBe(W.errNotReopenable));
  expect(view.getAllByTestId("finished-row").some((each) => each.dataset.id === "T3")).toBe(true);
  expect(view.queryAllByTestId("todo-row").some((each) => each.dataset.id === "T3")).toBe(false);
});

test("a to-do answered on its detail and opened again from 완료 shows its answer controls again", async () => {
  const source = new SyntheticSource();
  const actions = new Actions(new Store(source), () => {});
  actions.answer("decide:T2", { kind: "item", id: "T2" }, { option: "금요일 오후" });
  actions.endToast();
  await waitFor(() => expect(source.scene.rows.find((row) => row.id === "T2")?.state).toBe("done"));
  expect(actions.pending().hidden.has("decide:T2")).toBe(true);
  await actions.reopen("T2");
  expect(source.scene.rows.find((row) => row.id === "T2")?.state).toBe("waiting");
  expect(actions.pending().hidden.has("decide:T2")).toBe(false);
});

// lina-app#414: a row in 완료 says when it was done, with its word, and keeps the due day it had under it; an open row
// shows its due day alone. A to-do the person ended reads no stray separator in its 기록.
test("a row in 완료 reads 완료 and the day it was done, then 마감일 and the due day it had", async () => {
  const source = new SyntheticSource({ todoList: true });
  const due = source.scene.rows.find((row) => row.id === "T3")!.due!;
  window.history.replaceState(null, "", "/app/#/todos");
  const open = render(<App store={new Store(source)} />);
  const before = await waitFor(() => open.getAllByTestId("todo-row").find((each) => each.dataset.id === "T3")!);
  expect(before.textContent).toContain(dayLabel(due));
  expect(before.textContent).not.toContain(W.due);
  open.unmount();

  const { row } = await finishedT3(source);
  const lines = [...within(row).getByTestId("finished-when").children].map((line) => line.textContent);
  expect(lines).toHaveLength(2);
  expect(lines[0]).toMatch(new RegExp(`^${W.done} \\d+월 \\d+일$`));
  expect(lines[1]).toBe(`${W.due} ${dayLabel(due)}`);
});

test("a to-do the person ended reads its title in 기록 with no separator after it", () => {
  const { history } = story(ended("person"), []);
  expect(history.map((line) => line.text)).toEqual(["우표 사기", W.done]);
});
