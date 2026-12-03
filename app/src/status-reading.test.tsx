import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

async function open(hash: string) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

function stateOf(screen: Element, id: string): string {
  const link = screen.querySelector(`[data-testid=row] a[href="#/cards/${id}"]`);
  return link?.querySelector("[data-testid=state]")?.textContent ?? "";
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// lina-app#355: the status line reads the core's item field. A queued run a machine can take still reads 대기열.
test("a queued run no joined machine can take reads that on its status line, and one a machine can take reads 대기열", async () => {
  const list = await open("#/running");
  const screen = list.getByTestId("screen-running");
  expect(stateOf(screen, "k-109")).toBe("기기 없음");
  expect(stateOf(screen, "k-110")).toBe("대기열");
  list.unmount();

  const card = await open("#/cards/k-109");
  const head = await waitFor(() => card.container.querySelector("article.detail [data-testid=state]"));
  expect(head?.textContent).toBe("기기 없음");
});
