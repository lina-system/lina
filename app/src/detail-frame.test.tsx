import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#142: one detail frame, back keeps the place, one-line history rows, one stop reason on row and detail.


function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, options: { wide: boolean; source?: SyntheticSource }) {
  setWide(options.wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const source = options.source ?? new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

/** The one frame a detail opens in, and the detail inside it once it has read. */
async function frame(view: ReturnType<typeof render>): Promise<HTMLElement> {
  await waitFor(() => expect(view.container.querySelector("[data-testid=detail-frame] article.detail")).not.toBeNull());
  await waitFor(() => expect(view.container.querySelector("[data-testid=detail-loading]")).toBeNull());
  return view.getByTestId("detail-frame");
}

afterEach(() => {
  vi.unstubAllGlobals();
});

test("a goal opened in 대화 opens in the frame and keeps 대화", async () => {
  const view = await open("#/talk/ag-1", { wide: true });
  expect(view.queryByTestId("card-pane")).toBeNull();
  expect(view.queryByTestId("agent-card")).toBeNull();
  window.location.hash = "#/talk/ag-1?goal=G1";
  const shown = await frame(view);
  expect(shown.getAttribute("data-frame")).toBe("panel");
  expect(window.location.hash).toMatch(/^#\/talk\/ag-1\?goal=/);
  expect(view.container.querySelector(".talk-pane")).not.toBeNull();
  fireEvent.click(within(view.getByTestId("card-pane")).getByTestId("back"));
  await waitFor(() => expect(view.queryByTestId("detail-frame")).toBeNull());
  expect(view.queryByTestId("card-pane")).toBeNull();
  expect(view.getByTestId("agent-talk")).toBeTruthy();
});
