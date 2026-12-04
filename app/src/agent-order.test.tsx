import { fireEvent, render, waitFor } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { routesFor } from "./data/live";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";

// lina-app#468: the sidebar lists the agents by their newest message, newest first, as the core's agents read says.

const NOW = Math.floor(Date.now() / 1000);

/** A turn ends in an agent's conversation: the core moves its time and the change stream names it. */
class Core extends SyntheticSource {
  async message(store: Store, agent: string): Promise<void> {
    this.talked(agent);
    await store.invalidate(routesFor([{ source: "talk", kind: "message", id: agent, at: NOW }], store));
  }
}

/** Four agents: ag-1 the default with no message, the others at three times, ag-3 the newest. */
function fourAgents(): Core {
  const source = new Core({ now: NOW, delegatedTodos: true });
  const agents = source.scene.agents.agents;
  agents[1]!.last_message_at = NOW - 300;
  agents[2]!.last_message_at = NOW - 60;
  agents[3]!.last_message_at = NOW - 3600;
  return source;
}

function open(hash: string, wide: boolean, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(source);
  return { store, view: render(<App store={store} />) };
}

/** The agent ids as the sidebar lists them, top first. */
function listed(root: Element): string[] {
  return [...root.querySelectorAll("[data-testid^=nav-talk-] a")].map((link) => link.getAttribute("href")!.split("/").pop()!);
}

test("the agents are listed newest message first, those with none after, and the app opens on the default agent's chat", async () => {
  const { view } = open("#/talks", true, fourAgents());
  await waitFor(() => expect(listed(view.container)).toEqual(["ag-3", "ag-2", "ag-4", "ag-1"]));
  await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1"));
  expect(view.getByTestId("nav-talk-0").querySelector("a")?.getAttribute("aria-current")).toBe("page");
  view.unmount();
});

test("a new message moves its agent to the top; the open chat stays selected and its thread stays", async () => {
  const source = fourAgents();
  const { store, view } = open("#/talk/ag-2", true, source);
  await waitFor(() => expect(listed(view.container)).toEqual(["ag-3", "ag-2", "ag-4", "ag-1"]));
  const thread = view.container.querySelector(".talk-pane")!.firstElementChild;
  await source.message(store, "ag-4");
  await waitFor(() => expect(listed(view.container)).toEqual(["ag-4", "ag-3", "ag-2", "ag-1"]));
  expect(view.container.querySelector("[aria-current=page]")?.getAttribute("href")).toMatch(/ag-2$/);
  expect(window.location.hash).toBe("#/talk/ag-2");
  expect(view.container.querySelector(".talk-pane")!.firstElementChild).toBe(thread);
  view.unmount();
});

test("on a phone the open drawer keeps its order; closed and opened again it has the new one", async () => {
  const source = fourAgents();
  const { store, view } = open("#/talk/ag-1", false, source);
  const menu = () => view.getByRole("button", { name: "메뉴" });
  const sheet = () => view.getByTestId("menu-sheet");
  fireEvent.click(menu());
  await waitFor(() => expect(listed(sheet())).toEqual(["ag-3", "ag-2", "ag-4", "ag-1"]));
  await source.message(store, "ag-1");
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(listed(sheet())).toEqual(["ag-3", "ag-2", "ag-4", "ag-1"]);
  fireEvent.click(menu());
  expect(view.queryByTestId("menu-sheet")).toBeNull();
  fireEvent.click(menu());
  expect(listed(sheet())).toEqual(["ag-1", "ag-3", "ag-2", "ag-4"]);
  view.unmount();
});
