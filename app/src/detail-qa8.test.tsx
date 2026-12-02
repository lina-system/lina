import { fireEvent, render, waitFor, within } from "@testing-library/preact";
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

async function frame(view: ReturnType<typeof render>): Promise<HTMLElement> {
  await waitFor(() => expect(view.container.querySelector("[data-testid=detail-frame] article.detail")).not.toBeNull());
  await waitFor(() => expect(view.container.querySelector("[data-testid=detail-loading]")).toBeNull());
  return view.getByTestId("detail-frame");
}

afterEach(() => {
  vi.unstubAllGlobals();
});


for (const {} of [true, false]) {
}

test("item 2: after A, then B chosen in the list, 닫기 and Esc close the pane at once and leave the list's scroll as it is", async () => {
  const view = await open("#/running", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
  const list = () => view.container.querySelector<HTMLElement>(".list-pane")!;
  const row = (id: string) => view.container.querySelector<HTMLAnchorElement>(`.list-pane a[href='#/cards/${id}']`)!;
  for (const close of ["button", "escape"] as const) {
    fireEvent.click(row("k-101"));
    await frame(view);
    list().scrollTop = 120;
    fireEvent.click(row("k-104"));
    await waitFor(() => expect(window.location.hash).toBe("#/cards/k-104"));
    const pane = await frame(view);
    if (close === "button") fireEvent.click(within(pane.querySelector(".detail-head") as HTMLElement).getByRole("button", { name: "닫기" }));
    else fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(view.queryByTestId("detail-pane")).toBeNull());
    expect(window.location.hash).toBe("#/running");
    await waitFor(() => expect(document.activeElement).toBe(row("k-104")));
    expect(list().scrollTop).toBe(120);
  }
});


