import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#153: the detail frame on scenes shaped like the real hub response (UI QA round 5): the head reads the name
// of the row that was tapped, a read-only card makes no claim on the owner, an answered decision reads 답함 with its
// question and answer, the history is in time order with no tags or repeated state words, the kind is never guessed
// as 코드, and a goal opened in 대화 adds no second talk box.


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
  vi.useRealTimers();
});

const scene = () => new SyntheticSource({ now: Math.floor(Date.now() / 1000) });



test("item 1: the head reads the name of the row that was tapped; the card's own title is the line under it when it differs", async () => {
  const view = await open("#/running", scene());
  const links = [...view.getByTestId("screen-running").querySelectorAll<HTMLAnchorElement>("[data-testid=row] > a[href^='#/cards/']")];
  expect(links.length).toBeGreaterThan(2);
  let differs = 0;
  for (const hash of links.map((link) => link.getAttribute("href") ?? "")) {
    const link = view.getByTestId("screen-running").querySelector<HTMLAnchorElement>(`[data-testid=row] > a[href='${hash}']`);
    const rowTitle = link?.querySelector(".title")?.textContent ?? "";
    fireEvent.click(link!);
    const card = await frame(view);
    await waitFor(() => expect(card.querySelector("h1.detail-title")?.textContent, hash).toBe(rowTitle));
    const own = card.querySelector("[data-testid=card-own-title]")?.textContent ?? null;
    if (own !== null) {
      differs += 1;
      expect(own).not.toBe(rowTitle);
    }
  }
  // The scene has cards whose row leads with the goal's title (lina-app#122): their own title is under the head.
  expect(differs).toBeGreaterThan(0);
});



test("item 5: a card with no kind of its own shows no kind in its head, never 코드; a documents card keeps 문서", async () => {
  const plain = await open("#/cards/k-101", scene());
  const head = (await frame(plain)).querySelector(".detail-head");
  expect(head?.querySelector("[data-testid=kind]")).toBeNull();
  expect(head?.textContent).not.toContain("코드");
  plain.unmount();
  const docs = await open("#/cards/k-102", scene());
  expect((await frame(docs)).querySelector(".detail-head [data-testid=kind]")?.textContent).toBe("문서");
});

test("item 7: a goal opened in 대화 on a wide window adds no second talk box beside the agent's window", async () => {
  const view = await open("#/talk/ag-1?goal=G1", scene());
  await waitFor(() => expect(view.getByTestId("card-pane").querySelector("[data-testid=screen-goal]")).not.toBeNull());
  expect(view.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
  expect(within(view.getByTestId("card-pane")).queryByRole("textbox", { name: "메시지" })).toBeNull();
});

test("item 7: on a phone the goal sheet in 대화 keeps its one talk box, and the conversation stays under it", async () => {
  const view = await open("#/talk/ag-1?goal=G1", scene(), false);
  const goal = await waitFor(() => {
    const screen = view.container.querySelector("[data-testid=screen-goal]");
    expect(screen).not.toBeNull();
    return screen as HTMLElement;
  });
  expect(within(goal).getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
  expect(view.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
  expect(view.getByTestId("agent-talk")).toBeTruthy();
  expect(view.queryByTestId("agent-card")).toBeNull();
});
