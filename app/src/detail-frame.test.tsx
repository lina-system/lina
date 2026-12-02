import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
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

async function goBack() {
  await act(async () => {
    window.history.back();
    await new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
  });
}

const currentTab = (view: ReturnType<typeof render>) => view.getByTestId("tabs").querySelector("[aria-current=page]")?.getAttribute("data-testid");

afterEach(() => {
  vi.unstubAllGlobals();
});

describe.each([
  ["1280", true, "panel"],
  ["390", false, "sheet"],
] as const)("the detail frame at %s", (_width, wide, kind) => {
  test("a to-do on the home opens in the frame; the tab, the header and the list stay", async () => {
    const view = await open("#/", { wide });
    const title = view.getByTestId("screen-title").textContent;
    // The owner's first to-dos read on the home without a tap (lina-app#152).
    await waitFor(() => expect(view.getByTestId("screen-running").querySelector("a[href^='#/items/']")).not.toBeNull());
    const todo = view.getByTestId("screen-running").querySelector("a[href^='#/items/']") as HTMLElement;
    fireEvent.click(todo);
    const shown = await frame(view);
    expect(shown.getAttribute("data-frame")).toBe(kind);
    expect(view.getByTestId("screen-title").textContent).toBe(title);
    expect(view.container.querySelector("[data-testid=screen-running]")).not.toBeNull();
    expect(view.container.querySelector("[data-testid=screen-inbox]")).toBeNull();
    expect(currentTab(view)).toBe("tab-work");
  });

  test("a goal opens in the frame over 목표; back closes the frame and the tapped row stays highlighted", async () => {
    const view = await open("#/goals", { wide });
    const row = view.getByTestId("screen-goals").querySelector("a[href^='#/goals/']") as HTMLElement;
    const target = row.getAttribute("href");
    fireEvent.click(row);
    const shown = await frame(view);
    expect(shown.getAttribute("data-frame")).toBe(kind);
    expect(within(shown).getByTestId("screen-goal")).toBeTruthy();
    expect(view.getByTestId("screen-title").textContent).toBe("목표");
    await goBack();
    await waitFor(() => expect(view.queryByTestId("detail-frame")).toBeNull());
    expect(view.getByTestId("screen-title").textContent).toBe("목표");
    expect(view.getByTestId("screen-goals").querySelector(`a[href="${target}"]`)?.getAttribute("aria-current")).toBe("page");
  });
});

test("a goal chosen on an agent's card in 대화 opens in the frame and keeps 대화", async () => {
  const view = await open("#/talk/ag-1", { wide: true });
  // The card's goal rows open under 대화 (`#/talk/<agent>?goal=<id>`, lina-app#143).
  const goalLink = "[data-testid=section-goals] a[href^='#/talk/ag-1?goal=']";
  await waitFor(() => expect(view.getByTestId("card-pane").querySelector(goalLink)).not.toBeNull());
  fireEvent.click(view.getByTestId("card-pane").querySelector(goalLink) as HTMLElement);
  const shown = await frame(view);
  expect(shown.getAttribute("data-frame")).toBe("panel");
  expect(window.location.hash).toMatch(/^#\/talk\/ag-1\?goal=/);
  expect(currentTab(view)).toBe("tab-talk");
  expect(view.container.querySelector(".talk-pane")).not.toBeNull();
  await goBack();
  await waitFor(() => expect(view.queryByTestId("detail-frame")).toBeNull());
  expect(view.getByTestId("card-pane")).toBeTruthy();
});
