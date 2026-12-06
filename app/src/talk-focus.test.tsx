import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { App, WIDE_QUERY } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { W } from "./words";

// lina-app#465: opening an agent's chat puts the focus in its message field, so the person types at once; not on a phone,
// whose keyboard would rise by itself.

function setScreen(wide: boolean, coarse = false) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === WIDE_QUERY ? wide : query === "(pointer: coarse)" ? coarse : false, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, wide: boolean, coarse = false) {
  setScreen(wide, coarse);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

function field(view: ReturnType<typeof render>): HTMLTextAreaElement {
  return within(view.getByTestId("agent-talk")).getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe.each([
  ["1280", true],
  ["390", false],
] as const)("at %s with a mouse", (_width, wide) => {
  test("a chat opened by its address has the focus in its field", async () => {
    const view = await open("#/talk/ag-1", wide);
    await waitFor(() => expect(document.activeElement).toBe(field(view)));
  });

  test("a chat opened from a to-do's link to it has the focus in its field", async () => {
    const view = await open("#/items/T2", wide);
    fireEvent.click(await waitFor(() => view.getByTestId("item-chat")));
    await waitFor(() => expect(window.location.hash).toMatch(/^#\/talk\/ag-\d\?card=T2$/));
    await waitFor(() => expect(document.activeElement).toBe(field(view)));
  });

  test("after 보내기 the focus stays in the field", async () => {
    const view = await open("#/talk/ag-1", wide);
    const input = await waitFor(() => field(view));
    fireEvent.input(input, { target: { value: "다음은요?" } });
    const send = within(view.getByTestId("agent-talk")).getByRole("button", { name: W.send });
    send.focus();
    fireEvent.click(send);
    await waitFor(() => expect(input.value).toBe(""));
    expect(document.activeElement).toBe(field(view));
  });
});

test("at 1280 a chat chosen in the sidebar has the focus in its field", async () => {
  const view = await open("#/talk/ag-1", true);
  fireEvent.click(view.getByTestId("sidebar").querySelector<HTMLAnchorElement>('a[href$="#/talk/ag-2"]')!);
  await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2"));
  await waitFor(() => expect(document.activeElement).toBe(field(view)));
});

test("on a phone a chat opens with no focus in its field, so no keyboard rises", async () => {
  const view = await open("#/talk/ag-1", false, true);
  await waitFor(() => expect(view.getAllByTestId("talk-group").length).toBeGreaterThan(0));
  expect(document.activeElement).not.toBe(field(view));
});

test("a field that holds the focus when a chat opens keeps it", async () => {
  const view = await open("#/todos", true);
  const quickAdd = await waitFor(() => view.container.querySelector<HTMLInputElement>("input[type=text]")!);
  quickAdd.focus();
  window.location.hash = "#/todos?chat=ag-1";
  await waitFor(() => expect(view.getByTestId("agent-talk")).toBeTruthy());
  await waitFor(() => expect(view.getAllByTestId("talk-group").length).toBeGreaterThan(0));
  expect(document.activeElement).toBe(quickAdd);
});
