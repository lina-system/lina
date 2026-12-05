import { render, waitFor } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { routesFor } from "./data/live";
import { SEEN_KEY } from "./data/seen";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { navigate } from "./router";

// lina-app#514: an agent's row has a dot while its conversation has a message newer than the last this device showed.

const NOW = Math.floor(Date.now() / 1000);

/** A turn ends in an agent's conversation: the core moves its time and the change stream names it. */
class Core extends SyntheticSource {
  async message(store: Store, agent: string): Promise<void> {
    this.talked(agent);
    await store.invalidate(routesFor([{ source: "talk", kind: "message", id: agent, at: NOW }], store));
  }
}

function core(): Core {
  const source = new Core({ now: NOW, delegatedTodos: true });
  const agents = source.scene.agents.agents;
  agents[1]!.last_message_at = NOW - 300;
  agents[2]!.last_message_at = NOW - 60;
  return source;
}

function open(hash: string, source: SyntheticSource, wide = true) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(source);
  return { store, view: render(<App store={store} />) };
}

const dotted = (root: Element) => [...root.querySelectorAll("[data-testid^=nav-talk-]")].filter((row) => row.querySelector("[data-testid=talk-unseen]")).map((row) => row.querySelector("a")!.getAttribute("href")!.split("/").pop());

beforeEach(() => localStorage.clear());
afterEach(() => localStorage.clear());

test("a row with a message this device has not shown has the dot; the shown chat has none", async () => {
  const { view } = open("#/talk/ag-2", core());
  await waitFor(() => expect(dotted(view.container)).toEqual(["ag-3"]));
  expect(view.container.querySelector("[data-testid=talk-unseen]")?.getAttribute("aria-hidden")).toBe("true");
  view.unmount();
});

test("opening a chat removes its dot, and it stays gone after a re-render and after a new App on the same storage", async () => {
  const source = core();
  const first = open("#/talk/ag-2", source);
  await waitFor(() => expect(dotted(first.view.container)).toEqual(["ag-3"]));
  navigate({ name: "talk", id: "ag-3" });
  await waitFor(() => expect(first.view.container.querySelector("[aria-current=page]")?.getAttribute("href")).toMatch(/ag-3$/));
  await waitFor(() => expect(dotted(first.view.container)).toEqual([]));
  first.view.rerender(<App store={first.store} />);
  expect(dotted(first.view.container)).toEqual([]);
  first.view.unmount();
  const second = open("#/talk/ag-2", core());
  await waitFor(() => expect(second.view.container.querySelectorAll("[data-testid^=nav-talk-]").length).toBeGreaterThan(1));
  expect(dotted(second.view.container)).toEqual([]);
  expect(JSON.parse(localStorage.getItem(SEEN_KEY)!)).toMatchObject({ "ag-2": NOW - 300, "ag-3": NOW - 60 });
  second.view.unmount();
});

test("a message arriving while another chat is shown brings the dot back; the shown chat never has it", async () => {
  const source = core();
  const { store, view } = open("#/talk/ag-2", source);
  await waitFor(() => expect(dotted(view.container)).toEqual(["ag-3"]));
  navigate({ name: "talk", id: "ag-3" });
  await waitFor(() => expect(dotted(view.container)).toEqual([]));
  await source.message(store, "ag-2");
  await waitFor(() => expect(dotted(view.container)).toEqual(["ag-2"]));
  await source.message(store, "ag-3");
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(dotted(view.container)).toEqual(["ag-2"]);
  view.unmount();
});

test("on a phone the list shows the dot and opening the chat clears it", async () => {
  const { view } = open("#/talk", core(), false);
  await waitFor(() => expect(dotted(view.container)).toEqual(["ag-3", "ag-2"]));
  navigate({ name: "talk", id: "ag-2" });
  await waitFor(() => expect(view.queryByTestId("agent-talk")).not.toBeNull());
  view.unmount();
});
