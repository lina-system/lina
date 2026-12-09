import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#191: the 대화 window's head reads like a chat app's: the agent's picture (or its letter circle) and name in
// the bar, once, on a phone the back icon to the list before them, and no help line under the name.

async function open(hash: string, wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return { view, agents: source.scene.agents.agents };
}

/** The bar the window's head stands in: the phone's navbar, the wide window's toolbar. */
function bar(view: ReturnType<typeof render>, wide: boolean): HTMLElement {
  return view.container.querySelector(wide ? ".toolbar" : ".navbar") as HTMLElement;
}

test.each([false, true])("the bar holds the agent's mark and name as the screen's one title, and the window under it repeats neither (wide %s)", async (wide) => {
  const { view, agents } = await open("#/talk/ag-2", wide);
  const head = bar(view, wide);
  await waitFor(() => expect(within(head).getByTestId("agent-talk-name").textContent).toBe(agents[1].name));
  expect(view.getAllByTestId("screen-title")).toHaveLength(1);
  expect(head.contains(view.getByTestId("screen-title"))).toBe(true);
  expect(head.querySelector(".talk-head > .mark")).not.toBeNull();
  const window = view.getByTestId("agent-talk");
  expect(window.querySelector(".agent-talk-head")).toBeNull();
  expect(within(window).queryByText(agents[1].name)).toBeNull();
});

test.each([false, true])("no help line stands under the name (wide %s)", async (wide) => {
  const { view } = await open("#/talk/ag-1", wide);
  await waitFor(() => expect(view.getByTestId("agent-talk-name")).toBeTruthy());
  expect(view.container.textContent).not.toContain("앱 대화");
  expect(view.container.textContent).not.toContain("메신저 대화와 따로 남음");
});

test("on a phone the back icon to the list stands first, with no word", async () => {
  const { view } = await open("#/talk/ag-1", false);
  const back = within(bar(view, false)).getByRole("button", { name: "뒤로" });
  expect(back.textContent).toBe("");
  expect(back.querySelector("svg")).not.toBeNull();
  expect(view.queryByTestId("back")).toBeNull();
  expect(view.queryByTestId("menu")).toBeNull();
});

test("the mark and name are one button that opens the agent's page, and the panel button opens and closes the sidebar (lina-app#514)", async () => {
  for (const wide of [true, false]) {
    const { view, agents } = await open("#/talk/ag-2", wide);
    const head = view.getByTestId("talk-head-open");
    expect(within(head).getByTestId("agent-talk-name").textContent).toBe(agents[1].name);
    expect(head.getAttribute("aria-label")).toBe(agents[1].name);
    expect(head.querySelector(".mark")).not.toBeNull();
    const panel = view.getByTestId("talk-panel");
    expect(panel.getAttribute("aria-pressed")).toBe("false");
    expect(view.queryByTestId("side-panel")).toBeNull();
    fireEvent.click(head);
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2/me"));
    expect(within(view.getByTestId("side-panel")).getByTestId("side-agent").querySelector("h2")?.textContent).toBe(agents[1].name);
    expect(view.getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("true");
    // The agent's page is the whole stack: no back control, a close.
    expect(view.queryByTestId("side-back")).toBeNull();
    fireEvent.click(view.getByTestId("talk-panel"));
    await waitFor(() => expect(view.queryByTestId("side-panel")).toBeNull());
    expect(window.location.hash).toBe("#/talk/ag-2");
    expect(view.getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("false");
    // Closed, the panel button opens the agent's page again, not the last item.
    fireEvent.click(view.getByTestId("talk-panel"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2/me"));
    fireEvent.click(view.getByTestId("side-close"));
    await waitFor(() => expect(view.queryByTestId("side-panel")).toBeNull());
    view.unmount();
  }
});

test("an agent without the picture flag gets the letter circle and no image request, on the list and in the bar", async () => {
  const { view, agents } = await open("#/talk", false);
  expect(view.getAllByTestId(/^nav-talk-\d$/)).toHaveLength(agents.length);
  const rows = agents.map((_, index) => view.getByTestId(`nav-talk-${index}`));
  const marks = rows.map((row) => row.querySelector(".mark") as HTMLElement);
  expect(marks.map((mark) => Boolean(mark.querySelector("img")))).toEqual(agents.map((agent) => "avatar" in agent && agent.avatar === true));
  expect(marks[1].textContent).toBe(Array.from(agents[1].name)[0].toUpperCase());
  fireEvent.click(rows[1].querySelector("a") as HTMLElement);
  await waitFor(() => expect(within(bar(view, false)).getByTestId("agent-talk-name").textContent).toBe(agents[1].name));
  expect(bar(view, false).querySelector("img")).toBeNull();
});
