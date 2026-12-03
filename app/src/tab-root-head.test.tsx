import { render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#193, #294: a chat's bar on a phone leads with the menu's icon, then the bell. A wide window's toolbar names
// the list it shows.

async function open(hash: string, wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

test("on a phone a chat's bar has an icon named 메뉴 with no word, then the bell", async () => {
  const view = await open("#/talk/ag-1", false);
  const bar = view.container.querySelector(".navbar") as HTMLElement;
  const menu = within(bar).getByRole("button", { name: "메뉴" });
  expect(menu.textContent).toBe("");
  expect(menu.querySelector("svg")).not.toBeNull();
  expect(within(bar).getByTestId("bell")).toBeTruthy();
});

test("on a wide window a list keeps its name in the toolbar", async () => {
  const view = await open("#/todos", true);
  const toolbar = view.container.querySelector(".toolbar") as HTMLElement;
  expect(within(toolbar).getByTestId("screen-title").textContent).toBe("할 일");
});
