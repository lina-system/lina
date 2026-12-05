import { render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#193, #294, #514: a chat's bar on a phone leads with back to the list. A wide window's toolbar names the list
// it shows.

async function open(hash: string, wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

test("on a phone a chat's bar leads with a back icon named 뒤로 and no word, and ends with the panel button", async () => {
  const view = await open("#/talk/ag-1", false);
  const bar = view.container.querySelector(".navbar") as HTMLElement;
  const back = within(bar).getByRole("button", { name: "뒤로" });
  expect(back.textContent).toBe("");
  expect(back.querySelector("svg")).not.toBeNull();
  expect(bar.firstElementChild).toBe(back);
  expect(within(bar).getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("false");
  // The bell is the list's: it is not in the chat's bar.
  expect(within(bar).queryByTestId("bell")).toBeNull();
  expect(within(bar).queryByTestId("menu")).toBeNull();
});

test("on a phone the chat list has no bar: its head holds the wordmark, the bell and the search", async () => {
  const view = await open("#/talk", false);
  expect(view.container.querySelector(".navbar")).toBeNull();
  const head = view.container.querySelector(".sidebar-head") as HTMLElement;
  expect(within(head).getByTestId("wordmark")).toBeTruthy();
  expect(within(head).getByTestId("bell")).toBeTruthy();
  expect(view.getByTestId("chat-search")).toBeTruthy();
});

test("on a wide window a list keeps its name in the toolbar", async () => {
  const view = await open("#/todos", true);
  const toolbar = view.container.querySelector(".toolbar") as HTMLElement;
  expect(within(toolbar).getByTestId("screen-title").textContent).toBe("할 일");
});
