import { expect, test, vi } from "vitest";
import { LIST_ROUTES, SLOW_ROUTES, Store } from "./store";
import { SyntheticSource } from "./synthetic-source";
import type { Source } from "./source";

// lina-app#186: the first screen asks only for what it draws.

const NOW = Math.floor(Date.now() / 1000);

/** The routes `source` is asked for, in order, as `name` or `name:id`. */
function asked(source: Source): string[] {
  const names: string[] = [];
  const read = source.read.bind(source);
  source.read = ((name, id) => {
    names.push(id === undefined ? name : `${name}:${id}`);
    return read(name, id);
  }) as Source["read"];
  return names;
}

const slowNames = SLOW_ROUTES.map(([name, id]) => (id === undefined ? name : `${name}:${id}`));

test("the default build reads the open and final items, the agents and the slow status routes", () => {
  expect(LIST_ROUTES).toEqual([["items"], ["items", "final:50"], ["agents"]]);
  expect(SLOW_ROUTES.map(([name]) => name)).toEqual(["devices", "modelsState", "checks", "settingsModels"]);
});

test("the first refresh asks for the lists, and the slow routes only after the first paint", async () => {
  const source = new SyntheticSource({ now: NOW });
  const names = asked(source);
  let paint = () => {};
  const painted = new Promise<void>((resolve) => (paint = resolve));
  const store = new Store(source, { afterPaint: () => painted });
  const refresh = store.refresh();
  await vi.waitFor(() => expect(store.version).toBe(1));
  expect(names).toEqual(["items", "items:final:50", "agents", "settings", "approvals"]);
  paint();
  await refresh;
  expect(names.slice(5)).toEqual(slowNames);
});

test("a slow route the open screen draws is read with the lists, not after the paint", async () => {
  const source = new SyntheticSource({ now: NOW });
  const names = asked(source);
  const store = new Store(source, { afterPaint: () => new Promise(() => {}) });
  void store.refresh();
  store.want([["checks"]]);
  await vi.waitFor(() => expect(store.version).toBeGreaterThan(0));
  expect(names).toContain("checks");
  expect(names.filter((name) => name === "checks")).toHaveLength(1);
  expect(names).not.toContain("devices");
});

test("what waits on the first paint starts once the lists are drawn, while a slow route is still unanswered", async () => {
  const source = new SyntheticSource({ now: NOW });
  const read = source.read.bind(source);
  const [stalled] = SLOW_ROUTES;
  source.read = ((name, id) => (name === stalled[0] && id === stalled[1] ? new Promise(() => {}) : read(name, id))) as Source["read"];
  const store = new Store(source, { afterPaint: async () => {} });
  void store.refresh();
  let started = false;
  void store.painted.then(() => (started = true));
  await vi.waitFor(() => expect(started).toBe(true));
});

test("a slow route the open screen draws keeps its once-a-minute pace, and is read once when it is due", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  try {
    const source = new SyntheticSource({ now: NOW });
    const names = asked(source);
    const store = new Store(source, { afterPaint: async () => {} });
    await store.refresh();
    store.want([["checks"], ["devices"]]);
    names.length = 0;

    await store.refresh();
    expect(names.filter((name) => name === "checks" || name === "devices")).toEqual([]);

    vi.setSystemTime(Date.now() + 61_000);
    await store.refresh();
    expect(names.filter((name) => name === "checks")).toHaveLength(1);
    expect(names.filter((name) => name === "devices")).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

test("a replacement token reads the slow routes again without waiting out the minute", async () => {
  const source = new SyntheticSource({ now: NOW });
  const names = asked(source);
  const store = new Store(source, { afterPaint: async () => {} });
  await store.refresh();
  names.length = 0;
  store.credentialRefused();
  store.replaceToken();
  await store.refresh();
  expect(slowNames.every((name) => names.includes(name))).toBe(true);
});
