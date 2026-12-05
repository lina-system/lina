import { render, waitFor, within } from "@testing-library/preact";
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

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const scene = () => new SyntheticSource({ now: Math.floor(Date.now() / 1000) });



test("item 7: a goal opened in 대화 on a wide window adds no second talk box beside the agent's window", async () => {
  const view = await open("#/talk/ag-1/items/G1", scene());
  await waitFor(() => expect(view.getByTestId("side-panel").querySelector("[data-testid=screen-goal]")).not.toBeNull());
  expect(view.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
  expect(within(view.getByTestId("side-panel")).queryByRole("textbox", { name: "메시지" })).toBeNull();
});

test("item 7: on a phone the goal sheet in 대화 has no talk box of its own, and the chat stays drawn under it", async () => {
  const view = await open("#/talk/ag-1/items/G1", scene(), false);
  const goal = await waitFor(() => {
    const screen = view.container.querySelector("[data-testid=screen-goal]");
    expect(screen).not.toBeNull();
    return screen as HTMLElement;
  });
  expect(within(goal).queryByRole("textbox", { name: "메시지" })).toBeNull();
  expect(view.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
  expect(view.getByTestId("agent-talk")).toBeTruthy();
  expect(view.getByTestId("side-panel").getAttribute("data-form")).toBe("sheet");
  expect(view.queryByTestId("agent-card")).toBeNull();
});
