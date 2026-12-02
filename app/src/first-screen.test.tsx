import { act, render, waitFor } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import type { OpenRequest, PushHost } from "./push";

test("on start with no notification the app shows the first agent's chat and no home; a notification opens the chat that holds its card", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/");
  let choose: (request: OpenRequest) => void = () => {};
  const host: PushHost = { ios: false, standalone: () => false, permission: () => null, requestPermission: async () => "denied", manager: async () => null, close() {}, onOpen: (listener) => ((choose = listener), () => {}) };
  const source = new SyntheticSource();
  // The expected ids come from a second source: a source answers `unchanged` to a read it has answered before.
  const scene = new SyntheticSource();
  const agents = await scene.read("agents");
  const items = await scene.read("items");
  if (agents.kind !== "data" || items.kind !== "data") throw new Error("the synthetic source did not answer");
  const first = agents.data.agents[0].id;

  const view = render(<App store={new Store(source)} pushHost={host} />);
  await waitFor(() => expect(view.getByTestId("agent-talk")).toBeTruthy());
  expect(window.location.hash).toBe(`#/talk/${first}`);
  expect(view.queryByTestId("tabs")).toBeNull();
  expect(view.container.querySelector(".list-section, [data-testid=talk-agents]")).toBeNull();

  const card = items.data.items.find((item) => item.kind === "task" && (item.doer ?? item.agent) !== first);
  if (card?.kind !== "task") throw new Error("no card of another agent");
  await act(async () => choose({ kind: "blocked", target: card.id, hash: `#/cards/${card.id}`, tag: `blocked:${card.id}` }));
  expect(window.location.hash).toBe(`#/talk/${card.doer ?? card.agent}`);

  // A cold start: the worker opens a new window on its own address, with the core's tag of the notified wait.
  view.unmount();
  const wait = items.data.items.find((item) => item.kind === "todo" && item.on_person && item.agent !== first);
  if (!wait) throw new Error("no wait of another agent");
  window.history.replaceState(null, "", `/app/?open=${encodeURIComponent(`todo:${wait.id}`)}#/inbox`);
  render(<App store={new Store(new SyntheticSource())} pushHost={host} />);
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${wait.agent}`));
  expect(window.location.search).toBe("");
});
