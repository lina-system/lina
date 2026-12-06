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

/** A core whose history read for an agent fails, or holds until `release`. */
class Held extends Core {
  failing = new Set<string>();
  holding = new Set<string>();
  release: () => void = () => {};
  private readonly gate = new Promise<void>((resolve) => (this.release = resolve));
  override async agentTalkHistory(agent: string) {
    if (this.failing.has(agent)) return { kind: "failed" as const, offline: false, at: NOW };
    if (this.holding.has(agent)) await this.gate;
    return super.agentTalkHistory(agent);
  }
}

function held(): Held {
  const source = new Held({ now: NOW, delegatedTodos: true });
  const agents = source.scene.agents.agents;
  agents[1]!.last_message_at = NOW - 300;
  agents[2]!.last_message_at = NOW - 60;
  return source;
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

test("a chat whose history read fails keeps its dot after going back to the list and after a new App on the same storage", async () => {
  const source = held();
  source.failing.add("ag-3");
  const first = open("#/talk/ag-3", source, false);
  await waitFor(() => expect(first.view.queryByTestId("no-turns")).not.toBeNull());
  navigate({ name: "talks" });
  await waitFor(() => expect(dotted(first.view.container)).toEqual(["ag-3", "ag-2"]));
  first.view.unmount();
  expect(JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}")["ag-3"]).toBeUndefined();
  const second = open("#/talk", held(), false);
  await waitFor(() => expect(dotted(second.view.container)).toEqual(["ag-3", "ag-2"]));
  second.view.unmount();
});

test("a chat left before its history lands keeps its dot", async () => {
  const source = held();
  source.holding.add("ag-3");
  const { view } = open("#/talk/ag-2", source);
  await waitFor(() => expect(dotted(view.container)).toEqual(["ag-3"]));
  navigate({ name: "talk", id: "ag-3" });
  await waitFor(() => expect(view.container.querySelector("[aria-current=page]")?.getAttribute("href")).toMatch(/ag-3$/));
  navigate({ name: "talk", id: "ag-2" });
  await waitFor(() => expect(view.container.querySelector("[aria-current=page]")?.getAttribute("href")).toMatch(/ag-2$/));
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(dotted(view.container)).toEqual(["ag-3"]);
  expect(JSON.parse(localStorage.getItem(SEEN_KEY)!)["ag-3"]).toBeUndefined();
  source.release();
  view.unmount();
});

test("a chat read in the to-do list panel loses its dot, also after the panel closes and after a new App on the same storage", async () => {
  const first = open("#/todos?chat=ag-3", core());
  await waitFor(() => expect(first.view.queryByTestId("agent-talk")).not.toBeNull());
  await waitFor(() => expect(JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}")["ag-3"]).toBe(NOW - 60));
  navigate({ name: "todos" });
  await waitFor(() => expect(first.view.queryByTestId("agent-talk")).toBeNull());
  expect(dotted(first.view.container)).toEqual(["ag-2"]);
  first.view.unmount();
  const second = open("#/todos", core());
  await waitFor(() => expect(dotted(second.view.container)).toEqual(["ag-2"]));
  second.view.unmount();
});

test("a chat whose history read fails in the to-do list panel keeps its dot", async () => {
  const source = held();
  source.failing.add("ag-3");
  const { view } = open("#/todos?chat=ag-3", source);
  await waitFor(() => expect(view.queryByTestId("no-turns")).not.toBeNull());
  navigate({ name: "todos" });
  await waitFor(() => expect(view.queryByTestId("no-turns")).toBeNull());
  expect(dotted(view.container)).toEqual(["ag-3", "ag-2"]);
  expect(JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}")["ag-3"]).toBeUndefined();
  view.unmount();
});
