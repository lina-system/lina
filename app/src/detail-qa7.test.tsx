import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#161: the detail frame on scenes shaped like the real hub response (UI QA round 7): a decision said once, a
// close control on the desktop pane, one row for rounds with nothing left to read and why the card stopped above them,
// the to-do's due date as its row reads it, and one row for comments that are only fold markers. Every title and
// sentence here is made up in the hub's shape; none is real.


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

test("item 3: the desktop pane has a close control in its head; it and Esc close the pane and focus goes back to the row", async () => {
  const view = await open("#/running", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
  const row = () => view.container.querySelector<HTMLAnchorElement>(".list-pane a[href='#/cards/k-101']")!;
  for (const close of ["button", "escape"] as const) {
    fireEvent.click(row());
    const pane = await frame(view);
    const button = within(pane.querySelector(".detail-head") as HTMLElement).getByRole("button", { name: "닫기" });
    if (close === "button") fireEvent.click(button);
    else fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(view.queryByTestId("detail-pane")).toBeNull());
    expect(window.location.hash).toBe("#/running");
    await waitFor(() => expect(document.activeElement).toBe(row()));
  }
});

test("item 3: Esc while typing Korean (composing) does not close the pane", async () => {
  const view = await open("#/running", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
  fireEvent.click(view.container.querySelector<HTMLAnchorElement>(".list-pane a[href='#/cards/k-101']")!);
  await frame(view);
  fireEvent.keyDown(document, { key: "Escape", isComposing: true });
  expect(view.queryByTestId("detail-pane")).not.toBeNull();
});

test("item 3: the phone sheet keeps its own 닫기 and gets no second one in the head", async () => {
  const view = await open("#/running", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), false);
  fireEvent.click(view.container.querySelector<HTMLAnchorElement>(".phone-main a[href='#/cards/k-101']")!);
  const sheet = await frame(view);
  expect(within(sheet).getAllByRole("button", { name: "닫기" })).toHaveLength(1);
  expect(sheet.querySelector(".detail-head [data-testid=frame-close]")).toBeNull();
});


