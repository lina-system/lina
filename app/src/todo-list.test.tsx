import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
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
