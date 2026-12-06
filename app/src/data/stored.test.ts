import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { HttpSource } from "./http-source";
import { Live, type LiveHost } from "./live";
import type { Source } from "./source";
import { SLOW_ROUTES, Store } from "./store";
import { STORED_FORMAT, storedCopy, storedKey, type StoredCopy } from "./stored";
import { SyntheticSource } from "./synthetic-source";
import { APP_BUILD, APP_VERSION } from "../version";

// lina-app#194: the app opens from the copy it kept on the device, and the change stream says what changed since.

const ORIGIN = "https://hub.test";
const KEY = storedKey(ORIGIN, false);
const LISTS = ["items", "items:final:50", "agents"];
const slowNames = SLOW_ROUTES.map(([name, id]) => (id === undefined ? name : `${name}:${id}`));

/** Web storage in memory; `fail` makes every call throw, as a private window or a full quota does. */
function memory(fail: { get?: boolean; set?: boolean } = {}) {
  const items = new Map<string, string>();
  return {
    items,
    getItem: (key: string) => {
      if (fail.get) throw new Error("storage refused");
      return items.get(key) ?? null;
    },
    setItem: (key: string, value: string) => {
      if (fail.set) throw new DOMException("full", "QuotaExceededError");
      items.set(key, value);
    },
    removeItem: (key: string) => {
      if (fail.get) throw new Error("storage refused");
      items.delete(key);
    },
  };
}

/** The kept copy of a core at ORIGIN in `storage`, as the page's core source gets it. */
function copyIn(storage: ReturnType<typeof memory>, app = "test-1"): StoredCopy {
  const copy = storedCopy(new HttpSource({ fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), { storage: () => storage, origin: ORIGIN, app });
  if (!copy) throw new Error("the core's source keeps a copy");
  return copy;
}

/** The routes `source` is asked for, in order, as `name` or `name:id`, and how many were asked before its stream opened. */
function asked(source: Source) {
  const names: string[] = [];
  const atStream: number[] = [];
  const read = source.read.bind(source);
  source.read = ((name, id) => {
    names.push(id === undefined ? name : `${name}:${id}`);
    return read(name, id);
  }) as Source["read"];
  const changes = source.changes.bind(source);
  source.changes = (since, handlers) => {
    atStream.push(names.length);
    return changes(since, handlers);
  };
  return { names, atStream };
}

const host: LiveHost = {
  document: { visibilityState: "visible", addEventListener() {}, removeEventListener() {} } as unknown as LiveHost["document"],
  addEventListener() {},
  removeEventListener() {},
  setTimeout: (handler, ms) => setTimeout(handler, ms) as unknown as number,
  clearTimeout: (handle) => clearTimeout(handle),
  random: () => 0,
};

async function settle() {
  for (let index = 0; index < 30; index += 1) await Promise.resolve();
}

/** One page of the app on `source`: its store opens from `copy`, its stream starts, and everything it read lands. */
async function open(source: Source, copy: StoredCopy | null) {
  const store = new Store(source, { stored: copy });
  const drawn = { version: store.version, items: store.get("items") !== undefined };
  const stop = new Live(store, host).start();
  await settle();
  return { store, drawn, stop };
}

/** A first page that leaves a kept copy behind, on a scene another page can share. */
async function firstVisit(storage: ReturnType<typeof memory>, options: ConstructorParameters<typeof SyntheticSource>[0] = {}) {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), ...options });
  const page = await open(source, copyIn(storage));
  page.stop();
  return source;
}

const kept = (storage: ReturnType<typeof memory>) => JSON.parse(storage.items.get(KEY) ?? "null");

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
});
afterEach(() => {
  vi.useRealTimers();
});

test("a page with a kept copy draws it before any read, reads nothing before its stream, then only what the missed change touched", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  const cursor = kept(storage).cursor;
  expect(cursor).toMatch(/^s\./);
  // Another device answers a to-do while no page is open.
  await new SyntheticSource({ scene: first.scene }).answer("T2", { text: "다른 기기에서" });

  const source = new SyntheticSource({ scene: first.scene });
  const { names, atStream } = asked(source);
  const page = await open(source, copyIn(storage));
  expect(page.drawn).toEqual({ version: 1, items: true });
  expect(atStream).toEqual([0]);
  expect(source.stream[0]).toMatchObject({ since: cursor, first: "missed", missed: 1 });
  // Settings are not in the copy. The work event names the open and final items; the item's detail was never read, so it is not read now.
  expect(names.filter((name) => !slowNames.includes(name))).toEqual(["settings", "items", "items:final:50", "approvals"]);
  expect(names.filter((name) => slowNames.includes(name))).toEqual(slowNames);
  expect(page.store.catchingUp).toBe(false);
  expect(kept(storage).cursor).not.toBe(cursor);
  page.stop();
});

test("a page opened from the kept copy shows the unread notices at once; a copy without them reads them once", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  expect(Object.keys(kept(storage).routes)).toContain("notices");

  const page = await open(new SyntheticSource({ scene: first.scene }), copyIn(storage));
  expect(page.drawn.version).toBe(1);
  expect(page.store.get("notices")?.unread).toBe(2);
  page.stop();

  const older = kept(storage);
  delete older.routes.notices;
  storage.items.set(KEY, JSON.stringify(older));
  const source = new SyntheticSource({ scene: first.scene });
  const { names } = asked(source);
  const again = await open(source, copyIn(storage));
  expect(names).toContain("notices");
  expect(again.store.get("notices")?.unread).toBe(2);
  again.stop();
});

test("no kept copy: the first refresh reads every list, as before", async () => {
  const storage = memory();
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const { names } = asked(source);
  const page = await open(source, copyIn(storage));
  expect(page.drawn).toEqual({ version: 0, items: false });
  expect(names.slice(0, 3)).toEqual(LISTS);
  expect(kept(storage)).toMatchObject({ format: STORED_FORMAT, app: "test-1", owner: null });
  page.stop();
});

test("a kept cursor the stream no longer keeps gets one resync, which reads every list", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  storage.items.set(KEY, JSON.stringify({ ...kept(storage), cursor: "s.gone" }));
  const source = new SyntheticSource({ scene: first.scene });
  const { names, atStream } = asked(source);
  const page = await open(source, copyIn(storage));
  expect(page.drawn.items).toBe(true);
  expect(atStream).toEqual([0]);
  expect(source.stream[0].first).toBe("resync");
  expect(names.slice(0, 4)).toEqual(["settings", ...LISTS]);
  expect(page.store.catchingUp).toBe(false);
  page.stop();
});

test("a copy another app version wrote is dropped unread, and the page reads every list", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  const source = new SyntheticSource({ scene: first.scene });
  const { names } = asked(source);
  const page = await open(source, copyIn(storage, "test-2"));
  expect(page.drawn).toEqual({ version: 0, items: false });
  expect(names.slice(0, 3)).toEqual(LISTS);
  expect(kept(storage).app).toBe("test-2");
  page.stop();
});

test("a copy another build of the same release wrote is dropped unread (lina-app#420)", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  storage.items.set(KEY, JSON.stringify({ ...kept(storage), app: `${APP_VERSION}+0000000000000000000000000000000000000000` }));
  const source = new SyntheticSource({ scene: first.scene });
  const { names } = asked(source);
  const copy = storedCopy(new HttpSource({ fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), { storage: () => storage, origin: ORIGIN });
  const page = await open(source, copy);
  expect(page.drawn).toEqual({ version: 0, items: false });
  expect(names.slice(0, 3)).toEqual(LISTS);
  expect(kept(storage).app).toBe(APP_BUILD);
  page.stop();
});

test("storage that throws on every call leaves the app reading the core as it would without a copy", async () => {
  const storage = memory({ get: true, set: true });
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const { names } = asked(source);
  const page = await open(source, copyIn(storage));
  expect(names.slice(0, 3)).toEqual(LISTS);
  expect(page.store.live).toBe("open");
  expect(page.store.get("items")).toBeDefined();
  page.stop();
});

test("a full storage removes the older copy instead of keeping a stale one", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  const full = memory({ set: true });
  full.items.set(KEY, storage.items.get(KEY) ?? "");
  const page = await open(new SyntheticSource({ scene: first.scene }), copyIn(full));
  expect(page.drawn.items).toBe(true);
  expect(full.items.has(KEY)).toBe(false);
  page.stop();
});

test("the synthetic scene and a test's source keep no copy", async () => {
  const storage = memory();
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  expect(storedCopy(source, { storage: () => storage, origin: ORIGIN })).toBeNull();
  const page = await open(source, storedCopy(source, { storage: () => storage, origin: ORIGIN }));
  expect(page.store.version).toBeGreaterThan(0);
  expect(storage.items.size).toBe(0);
  page.stop();
});

test("the kept cursor never runs ahead of the routes: a change's cursor is written only once its reads land", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  const cursor = kept(storage).cursor;
  await new SyntheticSource({ scene: first.scene }).answer("T2", { text: "다른 기기에서" });
  const source = new SyntheticSource({ scene: first.scene });
  const read = source.read.bind(source);
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  source.read = ((name, id) => (name === "items" ? held.then(() => read(name, id)) : read(name, id))) as Source["read"];
  const page = await open(source, copyIn(storage));
  expect(source.stream[0].missed).toBe(1);
  expect(kept(storage).cursor).toBe(cursor);
  expect(page.store.catchingUp).toBe(true);
  release();
  await settle();
  expect(kept(storage).cursor).not.toBe(cursor);
  page.stop();
});

test("a route the stream asked for that fails to read leaves the earlier copy, so the next page still reads that change", async () => {
  const storage = memory();
  const first = await firstVisit(storage);
  const cursor = kept(storage).cursor;
  const before = storage.items.get(KEY);
  await new SyntheticSource({ scene: first.scene }).answer("T2", { text: "다른 기기에서" });
  const source = new SyntheticSource({ scene: first.scene });
  const read = source.read.bind(source);
  source.read = ((name, id) => (name === "items" ? Promise.resolve({ kind: "failed", offline: false, at: Math.floor(Date.now() / 1000) }) : read(name, id))) as Source["read"];
  const page = await open(source, copyIn(storage));
  expect(page.store.status("items")).toBe("failed");
  expect(storage.items.get(KEY)).toBe(before);
  expect(kept(storage).cursor).toBe(cursor);
  page.stop();

  // The next page resumes from the old cursor and reads the change the failed read missed.
  const next = new SyntheticSource({ scene: first.scene });
  const { names } = asked(next);
  const again = await open(next, copyIn(storage));
  expect(names).toContain("items");
  expect(kept(storage).cursor).not.toBe(cursor);
  again.stop();
});

test("no copy is written while a list has never answered, so a later page reads every list", async () => {
  const storage = memory();
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const read = source.read.bind(source);
  source.read = ((name, id) => (name === "agents" ? Promise.resolve({ kind: "failed", offline: false, at: Math.floor(Date.now() / 1000) }) : read(name, id))) as Source["read"];
  const page = await open(source, copyIn(storage));
  expect(page.store.status("agents")).toBe("failed");
  expect(storage.items.get(KEY)).toBeUndefined();
  page.stop();
});

test("the settings are not kept: a page opened again reads them, so its edits carry the ETag of that read", async () => {
  const storage = memory();
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const store = new Store(source, { stored: copyIn(storage) });
  const stop = new Live(store, host).start();
  store.want([["settings"], ["settingsHistory", "5"]]);
  await settle();
  expect(store.get("settings")).toBeDefined();
  store.refresh();
  await settle();
  expect(Object.keys(kept(storage).routes).filter((key) => key.startsWith("settings") && key !== "settingsModels")).toEqual([]);
  stop();
});

test("the default storage key is unchanged; a work-only install keeps its own key and will not restore the full app's lists", () => {
  expect(storedKey(ORIGIN, false)).toBe(`lina-app:stored:${ORIGIN}`);
  expect(storedKey(ORIGIN, false)).toBe(`lina-app:stored:${ORIGIN}`);
  expect(storedKey(ORIGIN, true)).toBe(`lina-app:stored:${ORIGIN}:work`);
  const storage = memory();
  const core = new HttpSource({ fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" });
  const full = storedCopy(core, { storage: () => storage, origin: ORIGIN, app: "test-1", workOnly: false });
  const work = storedCopy(core, { storage: () => storage, origin: ORIGIN, app: "test-1", workOnly: true });
  if (!full || !work) throw new Error("the core's source keeps a copy");
  full.save({ cursor: "s.full", owner: "o", routes: { items: { data: { items: [] } }, agents: { data: { agents: [] } } } });
  expect(full.load()?.cursor).toBe("s.full");
  expect(work.load()).toBeNull();
  expect(kept(storage).mode).toBe("full");
  work.save({ cursor: "s.work", owner: "o", routes: { items: { data: {} }, agents: { data: {} } } });
  expect(work.load()?.cursor).toBe("s.work");
  expect(full.load()?.cursor).toBe("s.full");
  storage.items.set(storedKey(ORIGIN, true), storage.items.get(KEY) ?? "");
  expect(work.load()).toBeNull();
  expect(storage.items.has(storedKey(ORIGIN, true))).toBe(false);
});

test("a copy written before mode existed still opens as the full app", () => {
  const storage = memory();
  storage.items.set(KEY, JSON.stringify({ format: STORED_FORMAT, app: "test-1", cursor: "s.old", owner: "o", routes: { items: { data: {} } } }));
  expect(copyIn(storage).load()).toMatchObject({ cursor: "s.old" });
  const core = new HttpSource({ fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" });
  const work = storedCopy(core, { storage: () => storage, origin: ORIGIN, app: "test-1", workOnly: true });
  storage.items.set(storedKey(ORIGIN, true), storage.items.get(KEY) ?? "");
  expect(work?.load() ?? null).toBeNull();
});
