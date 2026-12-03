import { render, waitFor } from "@testing-library/preact";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { W } from "./words";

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



describe("work tab rows (lina-app#148)", () => {
  beforeEach(() => setWide(true));

  test("#/running shows the to-do list", async () => {
    const view = await open("#/running", new SyntheticSource());
    expect(view.getByTestId("screen-title").textContent).toBe(W.todos);
    expect(view.queryByTestId("screen-running")).toBeNull();
    expect(view.getByTestId("screen-todos")).toBeTruthy();
  });

  test("with nothing running, #/running still shows the to-do list", async () => {
    const view = await open("#/running", new SyntheticSource({ noRunning: true }));
    expect(view.queryByTestId("screen-running")).toBeNull();
    expect(view.getByTestId("screen-todos")).toBeTruthy();
  });
});

describe("work tab first screen (lina-app#152)", () => {
  beforeEach(() => setWide(false));

  test("#/running shows the to-do list", async () => {
    const view = await open("#/running", new SyntheticSource(), false);
    expect(view.getByTestId("screen-title").textContent).toBe(W.todos);
    expect(view.queryByTestId("screen-running")).toBeNull();
    expect(view.getByTestId("screen-todos")).toBeTruthy();
  });
});
