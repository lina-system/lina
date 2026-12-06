import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { READING_WORD, STATE_WORD } from "./words";

async function open(hash: string, source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

const goalRow = (view: ReturnType<typeof render>, id: string) => within(view.getByTestId("screen-todos")).getAllByTestId("goal-row").find((row) => row.getAttribute("data-id") === id)!;
const head = (view: ReturnType<typeof render>) =>
  waitFor(() => {
    const state = view.container.querySelector("article.detail [data-testid=state]") as HTMLElement | null;
    if (!state) throw new Error("no detail state yet");
    return state;
  });

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

// lina-app#511: the core holds a new goal while the person's open judgement to-dos are at the ceiling (lina#1541).
test("a goal held at the judgement ceiling reads 결정 대기 on its row and in its detail, which links to the to-dos", async () => {
  const view = await open("#/todos");
  expect(goalRow(view, "G12").querySelector(".goal-status")?.textContent).toBe(READING_WORD.ceiling);

  fireEvent.click(goalRow(view, "G12").querySelector("button")!);
  const state = await head(view);
  expect(state.textContent).toBe(READING_WORD.ceiling);
  const link = within(state).getByRole("link", { name: READING_WORD.ceiling });
  expect(link.getAttribute("href")).toBe("#/todos");
  fireEvent.click(link);
  await waitFor(() => expect(view.queryByTestId("todo-panel")).toBeNull());
  expect(view.getByTestId("screen-todos")).toBeTruthy();
});

test("a goal not started for any other reason reads as before: a goal before its plan, and a task waiting on another", async () => {
  const view = await open("#/todos", new SyntheticSource({ todoList: true, now: Math.floor(Date.now() / 1000) }));
  expect(goalRow(view, "G6").querySelector(".goal-status")?.textContent).not.toBe(READING_WORD.ceiling);
  fireEvent.click(goalRow(view, "G6").querySelector("button")!);
  const state = await head(view);
  expect(state.textContent).toBe(STATE_WORD.in_progress);
  expect(within(state).queryByRole("link")).toBeNull();
  view.unmount();

  const task = await open("#/items/k-106");
  expect((await head(task)).textContent).toBe(STATE_WORD.planned);
});

test("a held goal says it in one short line: no heading added and no core sentence shown", async () => {
  const view = await open("#/goals/G12");
  await head(view);
  const detail = view.container.querySelector("article.detail")!;
  expect(detail.textContent).not.toContain("ceiling");
  expect([...detail.querySelectorAll("[data-testid=state]")].map((state) => state.textContent)).toEqual([READING_WORD.ceiling]);
});
