import { waitFor } from "@testing-library/preact";
import { render } from "preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// Drawn without testing-library's `act`, so the app's effects run when a browser would run them: after the paint.
test("Control+K opens the search from the moment the chat list is drawn", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk");
  const root = document.body.appendChild(document.createElement("div"));
  const drawn = new Promise<void>((resolve) => {
    const observer = new MutationObserver(() => {
      if (!root.querySelector("[data-testid=sidebar]")) return;
      observer.disconnect();
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
      resolve();
    });
    observer.observe(root, { childList: true, subtree: true });
  });
  render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />, root);
  await drawn;
  await waitFor(() => expect(document.querySelector("[data-testid=search-palette]")).not.toBeNull());
  render(null, root);
  root.remove();
});

test("the search says so when text matches no agent, goal or to-do", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk");
  const root = document.body.appendChild(document.createElement("div"));
  render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />, root);
  await waitFor(() => expect(root.querySelector("[data-testid=sidebar]")).not.toBeNull());
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
  await waitFor(() => expect(document.querySelector("[data-testid=search-palette]")).not.toBeNull());
  expect(document.querySelector("[data-testid=search-none]")).toBeNull();
  const field = document.querySelector<HTMLInputElement>("[data-testid=search-palette] input")!;
  field.value = "zzzz-no-such-title";
  field.dispatchEvent(new Event("input", { bubbles: true }));
  await waitFor(() => expect(document.querySelector("[data-testid=search-none]")?.textContent).toBe("결과 없음"));
  expect(document.querySelectorAll("[data-testid=search-row]")).toHaveLength(0);
  render(null, root);
  root.remove();
});
