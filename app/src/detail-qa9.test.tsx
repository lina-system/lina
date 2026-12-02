import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#171: UI QA round 9 on the detail frame, on the scene shaped like the hub's response (`&hub=round9`): every
// card read-only, a fold of three finished builds, a stopped card with no reason sentence and one whose ask the core
// cut while its inbox entry keeps the whole reason.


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

const now = () => Math.floor(Date.now() / 1000);
const hub = () => new SyntheticSource({ now: now() });


test("a card that is no fold lists no fold members, and group heads still count their rows", async () => {
  const view = await open("#/cards/k-105", hub());
  expect(within(await frame(view)).queryByTestId("fold-members")).toBeNull();
  for (const id of ["recent", "older", "stopped"]) {
    const head = view.queryByTestId(`head-${id}`);
    if (!head) continue;
    const section = head.closest("section") ?? head.parentElement!;
    const rows = section.querySelectorAll("[data-testid=row]").length;
    const more = Number(/외 (\d+)개/.exec(section.textContent ?? "")?.[1] ?? 0);
    const count = Number(within(head).queryByTestId("count")?.textContent ?? 0) + Number(within(head).queryByTestId("stopped-count")?.textContent ?? 0);
    expect(rows + more, id).toBe(count);
  }
});
