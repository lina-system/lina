import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { routesFor } from "./data/live";
import { nowSeconds } from "./data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { REPORT_IDS } from "./fixtures/reports";
import { buildModel } from "./model";
import { STATE_WORD } from "./words";

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, source: SyntheticSource, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

afterEach(() => {
  vi.useRealTimers();
});

// lina-app#295: a run's `at` is its last state change, not its start, so the contract never says how long a finished
// task took. Its page says when it ended and no time taken (k-105 ran 9 minutes by its run's `at` alone).
test("a finished task's page says when it ended and no time taken", async () => {
  const view = await open("#/cards/k-105", new SyntheticSource());
  const card = await waitFor(() => view.getByTestId("screen-card"));
  const state = within(card).getAllByTestId("state")[0];
  expect(state.textContent).toBe(STATE_WORD.done);
  expect(state.parentElement?.textContent).not.toContain("소요");
});

// lina-app#295: #284 left the finished rows at one page of 50, so older history was missing and its count looked complete.
// The contract pages them by `limit` alone: a full page offers one more, and a work change reads again as far as was read.
test("the finished rows are read page by page, and a change keeps every page read", async () => {
  const store = new Store(new SyntheticSource({ manyFinished: true }));
  await store.refresh();
  const finished = () => buildModel(store.input(), nowSeconds()).todoList.finished;
  expect(finished().rows).toHaveLength(50);
  expect(finished().more).toBe(true);
  expect(await store.readMoreFinal()).toBe(true);
  const all = finished().rows.length;
  expect(all).toBeGreaterThan(50);
  expect(finished().more).toBe(false);
  await store.invalidate(routesFor([{ source: "work", kind: "answered", id: "T2", at: 1 }], store));
  expect(finished().rows).toHaveLength(all);
});

// lina-app#295: the to-do entry was a placeholder. It opens one list for everything: the quick-add row, the person's
// to-dos by when, then the agents' open goals under each agent's heading. A Wednesday: this week has days after today.
test("the to-do entry opens one list: a quick-add row, the person's to-dos under today, this week and later, and the agents' goals under each agent", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(2026, 11, 2, 12));
  const view = await open("#/todos", new SyntheticSource({ todoList: true }));
  const list = view.getByTestId("screen-todos");
  expect(within(list).getByTestId("todo-quick-add").querySelector("input[type=text]")).not.toBeNull();
  expect([...list.querySelectorAll("[data-testid^=todo-group-]")].map((group) => group.getAttribute("data-testid"))).toEqual(["todo-group-today", "todo-group-week", "todo-group-later"]);
  const ids = (group: string) => [...within(list).getByTestId(group).querySelectorAll("[data-testid=todo-row]")].map((row) => row.getAttribute("data-id"));
  // With no date, the to-dos an agent waits on (a goal's, a task's, a question) stand under today; the person's own
  // stand under later, after the dated ones.
  expect(ids("todo-group-today")).toEqual(["T14", "T2", "G3-ask", "T12", "k-102-ask"]);
  expect(ids("todo-group-week")).toEqual(["T3"]);
  expect(ids("todo-group-later")).toEqual(["T9", "T15"]);
  const agents = within(list)
    .getAllByTestId("todo-agent")
    .map((section) => [section.getAttribute("data-agent"), [...section.querySelectorAll("[data-testid=goal-row]")].map((row) => row.getAttribute("data-id"))]);
  expect(agents).toEqual([
    ["ag-1", ["G1"]],
    ["ag-2", ["G2", "G5"]],
    ["ag-3", ["G3", "G6"]],
  ]);
});

// lina-app#306: a task's detail in the panel is its card page, whose reports stand as cards; the panel read only the task's
// record, so a task opened there first showed none. k-101 is finished here and holds the long report.
test("a finished task opened in the to-do list's panel shows the report that belongs to it", async () => {
  const view = await open("#/todos?detail=k-101", new SyntheticSource({ delegatedTodos: true, reports: true }));
  const panel = await waitFor(() => view.getByTestId("todo-panel"));
  await waitFor(() => expect(within(panel).getByTestId("screen-card")).not.toBeNull());
  expect(within(panel).getAllByTestId("state")[0].textContent).toBe(STATE_WORD.done);
  const box = await waitFor(() => within(panel).getByTestId("card-reports"));
  await waitFor(() => expect(within(box).getByTestId("report-card").getAttribute("data-report")).toBe(REPORT_IDS.long));
});

// lina-app#306: a page more of the finished rows replaces the first page, which the chat's cards read alone, so a finished
// item's card (the done goal G9 of the cards scene) went from the chat, and could not come back.
test("a finished item's card stays in the chat after the finished rows read a page more", async () => {
  const view = await open("#/todos?chat=ag-1", new SyntheticSource({ cards: true, manyFinished: true }));
  const panel = await waitFor(() => view.getByTestId("todo-panel"));
  await waitFor(() => expect(panel.querySelector("[data-testid=item-card][data-item=G9]")).not.toBeNull());
  (await waitFor(() => view.getByTestId("todo-finished-toggle"))).click();
  (await waitFor(() => within(view.getByTestId("todo-finished")).getByText("더 보기"))).click();
  await waitFor(() => expect(view.getByTestId("todo-finished-toggle").textContent).not.toContain("+"));
  await waitFor(() => expect(panel.querySelector("[data-testid=item-card][data-item=G9]")).not.toBeNull());
});

// lina-app#306: a refused tick drops its tick; the row says why beside the to-do's box, as the to-do's card in a chat does.
test("a to-do's row says why its tick was refused", async () => {
  const source = new SyntheticSource({ todoList: true });
  vi.spyOn(source, "answer").mockResolvedValue({ ok: false, status: 409, detail: "refused" });
  const view = await open("#/todos", source);
  const row = await waitFor(() => view.getAllByTestId("todo-row").find((each) => each.querySelector(".item-card-mark.is-checkbox"))!);
  (row.querySelector(".item-card-mark.is-checkbox") as HTMLButtonElement).click();
  await waitFor(() => expect(within(row).getByTestId("write-error").textContent).not.toBe(""), { timeout: 5000 });
  expect(row.querySelector(".item-card-mark.is-checkbox")?.getAttribute("aria-pressed")).toBe("false");
}, 10000);
