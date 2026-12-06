import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { TodoItem } from "./api/client";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#492, #495: a to-do an agent opened with no choices and no goal has nothing to decide. The person ends it by
// the solid checkbox of their own to-dos, in the to-do view and in its detail, and opens it again from 완료. A goal's
// to-do and one with choices are still answered, and their dashed mark is no button.

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

/** T9 as an agent's todo_open writes it: no choices, no goal. */
function agentsT9(): SyntheticSource {
  const source = new SyntheticSource({ todoList: true });
  const row = source.scene.rows.find((each): each is TodoItem => each.id === "T9" && each.kind === "todo")!;
  row.todo.opened_by = "agent";
  return source;
}

async function open(hash: string, source: SyntheticSource, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

const stored = (source: SyntheticSource, id: string) => source.scene.rows.find((each): each is TodoItem => each.id === id && each.kind === "todo")!;

afterEach(() => {
  vi.unstubAllGlobals();
});

test.each([
  ["1280", true],
  ["390", false],
] as const)("at %s the checkbox ends an agent's to-do as the person's, and 완료 opens it again", async (_width, wide) => {
  const source = agentsT9();
  const answer = vi.spyOn(source, "answer");
  const view = await open("#/todos", source, wide);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.dataset.id === "T9")!);
  const mark = row.querySelector("button.item-card-mark.is-checkbox") as HTMLButtonElement;
  expect(mark.classList.contains("is-question")).toBe(false);
  expect(mark.getAttribute("aria-pressed")).toBe("false");
  mark.click();
  await waitFor(() => expect(mark.getAttribute("aria-pressed")).toBe("true"));
  await waitFor(() => expect(stored(source, "T9").state).toBe("done"), { timeout: 5000 });
  expect(answer).toHaveBeenCalledWith("T9", { text: "" });
  expect(stored(source, "T9").todo.answered_by).toBe("person");
  await waitFor(() => expect(view.queryAllByTestId("todo-row").some((each) => each.dataset.id === "T9")).toBe(false));
  fireEvent.click(view.getByTestId("todo-finished-toggle"));
  const done = await waitFor(() => view.getAllByTestId("finished-row").find((each) => each.dataset.id === "T9")!);
  (done.querySelector("button.item-card-mark") as HTMLButtonElement).click();
  await waitFor(() => expect(view.getAllByTestId("todo-row").some((each) => each.dataset.id === "T9")).toBe(true));
  expect(stored(source, "T9").state).toBe("waiting");
  view.unmount();
}, 10000);

test.each([
  ["1280", true],
  ["390", false],
] as const)("at %s its detail reads no 결정 필요 and its checkbox ends it", async (_width, wide) => {
  const source = agentsT9();
  const view = await open("#/items/T9", source, wide);
  const detail = await waitFor(() => view.container.querySelector("article[data-testid=screen-item]") as HTMLElement);
  await waitFor(() => expect(within(detail).getByTestId("item-keeper")).toBeTruthy());
  expect(detail.textContent).not.toContain("결정 필요");
  const mark = detail.querySelector(".head-check button.item-card-mark.is-checkbox:not(.is-question)") as HTMLButtonElement;
  mark.click();
  await waitFor(() => expect(stored(source, "T9").state).toBe("done"), { timeout: 5000 });
  expect(stored(source, "T9").todo.answered_by).toBe("person");
  view.unmount();
}, 10000);

test.each(["T12", "T2"])("%s, a goal's to-do or one with choices, draws the dashed mark with no button and its detail still reads 결정 필요", async (id) => {
  const source = new SyntheticSource({ todoList: true });
  const view = await open("#/todos", source);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.dataset.id === id)!);
  expect(row.querySelector("button.item-card-mark")).toBeNull();
  expect(row.querySelector("span.item-card-mark.is-question")).not.toBeNull();
  view.unmount();
  const page = await open(`#/items/${id}`, source);
  const detail = await waitFor(() => page.container.querySelector("article[data-testid=screen-item]") as HTMLElement);
  await waitFor(() => expect(within(detail).getByTestId("state").textContent).toMatch(/^결정 필요/));
  expect(detail.querySelector(".head-check button")).toBeNull();
  page.unmount();
});
