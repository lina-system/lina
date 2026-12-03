import { act, render, waitFor, type RenderResult } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { BOARD_BASE } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { generateScene, SYNTHETIC_OWNER, SYNTHETIC_SEED, type Scene, type SettingsScene } from "./fixtures/synthetic";
import type { OpenRequest, PushHost } from "./push";
import { W } from "./words";

const SCENE_NOW = 1_800_000_000;

function mount(settings: SettingsScene): RenderResult {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/");
  const scene = generateScene(SYNTHETIC_SEED, { now: SCENE_NOW });
  return render(<App store={new Store(new SyntheticSource({ scene: { ...scene, settings } }))} />);
}

function baseScene(): Scene {
  return generateScene(SYNTHETIC_SEED, { now: SCENE_NOW });
}

test("the app opens on the front agent the settings name, when that agent is in the list", async () => {
  const scene = baseScene();
  const front = scene.agents.agents[1].id;
  const view = mount({ ...scene.settings, frontAgent: front });
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${front}`));
  const person = view.getByTestId("person");
  expect(person.querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
  expect(person.querySelector("img")?.getAttribute("src")).toBe(`${BOARD_BASE}/person/avatar`);
  expect(person.querySelector(".mark")).toBeTruthy();
  expect(person.querySelector(".mark")?.textContent).toBe("");
  view.unmount();
});

test("with no front agent, or one that is not in the list, the app opens on the first agent", async () => {
  const scene = baseScene();
  const first = scene.agents.agents[0].id;
  const { frontAgent: _named, ...unnamed } = scene.settings;
  const missing = mount(unnamed);
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
  missing.unmount();

  const absent = `${first}-absent`;
  const unknown = mount({ ...scene.settings, frontAgent: absent });
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
  unknown.unmount();
});

test("the footer shows the name alone when there is no picture, and the letter mark when there is no name", async () => {
  const scene = baseScene();
  const first = scene.agents.agents[0].id;
  const { personPicture: _picture, ...named } = scene.settings;
  const nameOnly = mount(named);
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
  const namedPerson = nameOnly.getByTestId("person");
  expect(namedPerson.querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
  expect(namedPerson.querySelector(".mark")).toBeNull();
  expect(namedPerson.querySelector("img")).toBeNull();
  nameOnly.unmount();

  const { personName: _name, ...unnamed } = scene.settings;
  const noName = mount(unnamed);
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
  const plain = noName.getByTestId("person");
  expect(plain.querySelector(".mark")?.textContent).toBe(Array.from(W.me)[0]);
  expect(plain.querySelector(".one-line")?.textContent).toBe(W.me);
  expect(plain.querySelector("img")).toBeNull();
  noName.unmount();
});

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
