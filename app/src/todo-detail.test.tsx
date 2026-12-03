import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { navigate } from "./router";

// lina-app#386: a to-do's detail has no answer field and no conversation box; the agent's chat is the one place to talk.

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, wide: boolean) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

async function detail(view: ReturnType<typeof render>): Promise<HTMLElement> {
  await waitFor(() => expect(view.container.querySelector("article[data-testid=screen-item]")).not.toBeNull());
  return view.container.querySelector("article[data-testid=screen-item]") as HTMLElement;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe.each([
  ["1280", true],
  ["390", false],
] as const)("a to-do's detail at %s", (_width, wide) => {
  test.each(["T2", "T3", "G3-ask"])("%s has no text box, reads its keeper and opens the keeper's chat at its card", async (id) => {
    const view = await open(`#/items/${id}`, wide);
    const shown = await detail(view);
    expect(within(shown).queryAllByRole("textbox")).toHaveLength(0);
    expect(within(shown).queryByTestId("talk")).toBeNull();
    expect(within(shown).getByTestId("item-keeper").textContent).toMatch(/^\S+ 챙김$/);
    const link = within(shown).getByTestId("item-chat");
    expect(link.textContent).toMatch(/^\S+[와과] 대화 ›$/);
    fireEvent.click(link);
    await waitFor(() => expect(window.location.hash).toMatch(new RegExp(`^#/talk/ag-\\d\\?card=${id}$`)));
    view.unmount();
  });

  test("the person's own to-do reads its due day, never 결정 필요", async () => {
    const view = await open("#/items/T3", wide);
    const shown = await detail(view);
    expect(within(shown).getByTestId("item-due")).toBeTruthy();
    expect(shown.textContent).not.toContain("결정 필요");
    view.unmount();
  });
});

test("at 1280 beside its keeper's chat a to-do draws no way to the chat, and the screen holds one text box", async () => {
  // ag-1 keeps T2.
  const chat = await open("#/talk/ag-1", true);
  navigate({ name: "item", id: "T2" });
  const shown = await detail(chat);
  expect(within(shown).queryByTestId("item-chat")).toBeNull();
  await waitFor(() => expect(chat.getAllByRole("textbox")).toHaveLength(1));
  chat.unmount();
});
