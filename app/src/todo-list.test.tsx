import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { routesFor } from "./data/live";
import { nowSeconds } from "./data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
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
