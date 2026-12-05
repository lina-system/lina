import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { GoalItem, TodoItem } from "./api/client";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { cardOf } from "./model/card";

// lina-app#509: the checkbox follows the core's `todo.endable`. A to-do a finished goal left behind is endable, and 완료
// holds the to-dos an agent ended on the person's word with the ones the person ticked.

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

const todoOf = (source: SyntheticSource, id: string) => source.scene.rows.find((each): each is TodoItem => each.id === id && each.kind === "todo")!;

/** T12, G5's to-do with no choices, once G5 is done: the core reads it endable. */
function endedGoalsT12(): SyntheticSource {
  const source = new SyntheticSource({ todoList: true });
  const goal = source.scene.rows.find((each): each is GoalItem => each.id === "G5" && each.kind === "goal")!;
  goal.state = "done";
  todoOf(source, "T12").todo.endable = true;
  return source;
}

async function open(hash: string, source: SyntheticSource, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

test.each([
  ["1280", true],
  ["390", false],
] as const)("at %s a to-do of an ended goal has the checkbox and no 결정 필요 in the list, its detail and its card", async (_width, wide) => {
  const source = endedGoalsT12();
  const view = await open("#/todos", source, wide);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.dataset.id === "T12")!);
  expect(row.querySelector("button.item-card-mark.is-checkbox")).not.toBeNull();
  expect(row.textContent).not.toContain("결정 필요");
  view.unmount();
  const page = await open("#/items/T12", source, wide);
  const detail = await waitFor(() => page.container.querySelector("article[data-testid=screen-item]") as HTMLElement);
  await waitFor(() => expect(detail.querySelector(".head-check button.item-card-mark.is-checkbox")).not.toBeNull());
  expect(within(detail).getByRole("heading", { level: 1 }).textContent).toContain(todoOf(source, "T12").title);
  expect(detail.textContent).not.toContain("결정 필요");
  page.unmount();
  const card = cardOf(todoOf(source, "T12"), { rows: source.scene.rows, names: new Map(), today: "2026-12-05", ticked: false });
  expect(card.mark).toEqual({ kind: "checkbox", ticked: false });
  expect([card.title, card.status].join(" ")).not.toContain("결정 필요");
}, 10000);

test("a to-do an agent ended on the person's word stands under 완료 with the one the person ticked", async () => {
  const source = new SyntheticSource({ todoList: true });
  const end = (id: string, by: TodoItem["todo"]["answered_by"], from: TodoItem["todo"]["answer_source"]) => {
    const row = todoOf(source, id);
    row.state = "done";
    row.on_person = false;
    row.todo.answered_by = by;
    row.todo.answer_source = from;
  };
  end("T9", "person", null);
  end("T12", "agent", "this_turn");
  end("G3-ask", "agent", "earlier");
  const view = await open("#/todos", source);
  const toggle = await waitFor(() => view.getByTestId("todo-finished-toggle"));
  expect(toggle.textContent).toBe("완료 3");
  fireEvent.click(toggle);
  expect(view.getAllByTestId("finished-row").map((each) => each.dataset.id)).toEqual(expect.arrayContaining(["T9", "T12", "G3-ask"]));
  view.unmount();
}, 10000);
