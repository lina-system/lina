import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#166: the detail frame after UI QA round 8: a decision stays on screen while its answer waits for the toast,
// the desktop pane's 닫기 closes the pane however many records were opened in it, and no markdown marker or empty row
// reaches a history. Every title and sentence here is made up in the hub's shape; none is real.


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
  vi.unstubAllGlobals();
});

test("#/running shows the to-do list", async () => {
  const view = await open("#/running", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
  expect(view.queryByTestId("screen-running")).toBeNull();
  expect(view.getByTestId("screen-todos")).toBeTruthy();
});


