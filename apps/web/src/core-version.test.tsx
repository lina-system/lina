import { cleanup, waitFor } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Live, type LiveHost } from "../../client/src/data/live";
import type { ChangeHandlers } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import type { StoredSnapshot } from "../../client/src/data/stored";
import { sideToUpdate } from "../../client/src/model/core-version";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { APP_VERSION } from "./version";

// Keep valid releases on both sides even when the manifest is the first release.
vi.mock("./version", () => ({ APP_VERSION: "0.0.2", APP_BUILD: "0.0.2+abc1234567" }));

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe("the core versions the app supports (docs/development/versioning.md)", () => {
  test("a core of the app's release is supported, the release on either side of it is not", () => {
    const app = "0.0.10";
    for (const suffix of ["", "-dev", "-dev.4400+abc1234567", "-dev+abc1234567", "-nightly.20261220", "-rc.1"]) {
      const core = `0.0.1${suffix}`;
      expect([core, sideToUpdate("0.0.1", core), sideToUpdate(app, core), sideToUpdate(core, app)]).toEqual([core, null, "core", "app"]);
    }
    for (const core of ["0.0.2", "0.0.9", "0.0.9-dev.9999+abc1234567", "0.0.9-nightly.20261220"]) expect([core, sideToUpdate(app, core)]).toEqual([core, "core"]);
    for (const core of ["0.0.11", "0.0.11-dev.1+abc1234567", "0.1.0", "0.1.1", "0.2.0-dev.5000+abc1234567", "1.0.0", "2.0.0-rc.1"]) expect([core, sideToUpdate(app, core)]).toEqual([core, "app"]);
    for (const core of ["0.2.0", "0.2.0-dev", "0.2.0-dev.5000+abc1234567", "0.2.0-nightly.20270301", "0.2.0-rc.1"]) expect([core, sideToUpdate("0.2.0-dev.5100+def1234567", core)]).toEqual([core, null]);
    expect([sideToUpdate("0.2.0", "0.1.9"), sideToUpdate("0.2.0", "0.2.1"), sideToUpdate("0.10.0", "0.9.0"), sideToUpdate("1.0.0", "0.9.3"), sideToUpdate("1.0.0", "1.0.0-rc.1"), sideToUpdate("1.2.0", "1.10.0")]).toEqual(["core", "app", "core", "core", null, "app"]);
    expect(sideToUpdate("10.0.0", "9.99.99")).toBe("core");
    expect(sideToUpdate("1.0.9007199254740992", "1.0.9007199254740993")).toBe("app");
  });

  test("a version that cannot be read makes no claim", () => {
    expect(sideToUpdate(APP_VERSION, undefined)).toBeNull();
    for (const bad of ["", "unknown", "dev", "0.1", "0.0.0", "0.0.0-dev", "01.0.0", "0.01.0", "0.0.01", "0.1.0-beta.1", "0.1.0-alpha", "0.1.0-alpha.1 (old)", "0.1.0-alpha.2", "0.0.1-alpha.1.1", "v0.1.0", "0.0.1+abc", "0.0.1-rc.0", "0.0.1-rc.01", "0.0.1-nightly.2026122", "0.0.1-dev.01+abc", "0.0.1-dev.1", "0.0.1-dev+xyz", "0.0.1-dev-rc.1"]) {
      expect([bad, sideToUpdate(APP_VERSION, bad), sideToUpdate(bad, APP_VERSION)]).toEqual([bad, null, null]);
    }
  });

  test("every screen names the side to update, and the notice leaves once a reconnect reads a supported core", async () => {
    for (const [core, notice] of [["0.0.1", "코어 업데이트 필요"], ["0.99.0", "앱 업데이트 필요"], [APP_VERSION, null], ["unknown", null]] as const) {
      for (const wide of [true, false]) {
        const view = await openApp("#/todos", { wide, source: new SyntheticSource({ now: Math.floor(Date.now() / 1000), core }) });
        await waitFor(() => expect(view.store.status("status")).toBe("ok"));
        // A screen reader is told of it: the notice is a live region.
        await waitFor(() => expect([core, view.queryAllByRole("status").find((e) => e.dataset.testid === "version-notice")?.textContent ?? null]).toEqual([core, notice]));
        // The notice stands apart from the status line, so it does not hold the phone's bottom strip open.
        expect([core, view.getByTestId("freshness").hasAttribute("data-quiet")]).toEqual([core, true]);
        view.unmount();
      }
    }
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1" }), view = await openApp("#/todos", { source });
    await waitFor(() => expect(view.getByTestId("version-notice")).toBeTruthy());
    source.core = APP_VERSION;
    source.dropStreams();
    await waitFor(() => expect(view.queryByTestId("version-notice")).toBeNull(), { timeout: 5000 });
  });

  test("a version read that never answers holds back no change missed while the stream was down", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source);
    source.read = ((name, id) => (name === "status" ? new Promise(() => {}) : read(name, id))) as SyntheticSource["read"];
    const view = await openApp("#/todos", { source });
    source.dropStreams();
    await source.addItem({ agent: source.scene.agents.agents[0].id, text: "끊긴 동안 온 일", due: null });
    await waitFor(() => expect(view.store.listed().some((item) => item.title === "끊긴 동안 온 일")).toBe(true), { timeout: 4000 });
  });

  test("a version read that fails leaves the screen's own reads without a failure line", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source);
    let failed = 0;
    source.read = (async (name, id) => (name === "status" ? (failed += 1, { kind: "failed", offline: false, at: 0 }) : read(name, id))) as SyntheticSource["read"];
    const view = await openApp("#/todos", { source });
    await waitFor(() => expect(failed).toBeGreaterThan(0));
    await view.store.refresh();
    expect([view.queryByTestId("read-failed"), view.queryByTestId("version-notice")]).toEqual([null, null]);
  });

  test("a version read that fails is asked again while the stream stays open", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1" }), read = source.read.bind(source);
    let asked = 0;
    source.read = (async (name, id) => (name === "status" && (asked += 1) === 1 ? { kind: "failed", offline: false, at: 0 } : read(name, id))) as SyntheticSource["read"];
    const view = await openApp("#/todos", { source });
    await waitFor(() => expect(view.getByTestId("version-notice").textContent).toBe("코어 업데이트 필요"), { timeout: 4000 });
    expect([asked, source.stream.length]).toEqual([2, 1]);
  });

  test("a version answer that arrives after a newer one is left out, whichever read asked for it", async () => {
    for (const older of ["reopen", "settings"] as const) {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1" }), read = source.read.bind(source), store = new Store(source);
      await store.refresh();
      const answers: (() => void)[] = [];
      source.read = (async (name, id) => {
        const answer = await read(name, id);
        if (name === "status") await new Promise<void>((resolve) => answers.push(resolve));
        return answer;
      }) as SyntheticSource["read"];
      const first = older === "reopen" ? store.readCore(false) : store.invalidate([["status"]]);
      await waitFor(() => expect(answers).toHaveLength(1));
      source.core = APP_VERSION;
      const second = store.readCore(false);
      await waitFor(() => expect(answers).toHaveLength(2));
      answers[1]();
      await second;
      answers[0]();
      await first;
      expect([older, store.get("status")?.core_version]).toEqual([older, APP_VERSION]);
    }
  });

  test("a version answer that arrives late still shows when the newer read failed", async () => {
    const status = await new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1" }).read("status"), body = status.kind === "data" ? status.data : null;
    let release = () => {}, asked = 0, opened = false;
    const source = new HttpSource("web", { fetch: async () => {
      if (!opened) return new Response(null, { status: 404 });
      if ((asked += 1) === 2) return new Response(null, { status: 500 });
      await new Promise<void>((resolve) => { release = resolve; });
      return Response.json(body);
    } }), store = new Store(source);
    await store.refresh();
    opened = true;
    const slow = store.readCore(false);
    await waitFor(() => expect(asked).toBe(1));
    expect(await store.readCore(false)).toBe(true);
    release();
    await slow;
    expect([asked, store.get("status")]).toEqual([2, body]);
  });

  test("a left-out late answer does not keep later reads from what the core has now, whichever read asked for it", async () => {
    const status = await new SyntheticSource({ now: Math.floor(Date.now() / 1000) }).read("status"), body = status.kind === "data" ? status.data : null;
    for (const older of ["reopen", "settings"] as const) {
      let core = "0.0.1", release = () => {}, asked = 0, opened = false;
      const source = new HttpSource("web", { fetch: async (_url, init) => {
        if (!opened) return new Response(null, { status: 404 });
        if ((asked += 1) === 1) await new Promise<void>((resolve) => { release = resolve; });
        const tag = JSON.stringify(core);
        return new Headers(init?.headers).get("If-None-Match") === tag ? new Response(null, { status: 304 }) : Response.json({ ...body, core_version: core }, { headers: { ETag: tag } });
      } }), store = new Store(source);
      await store.refresh();
      opened = true;
      const slow = older === "reopen" ? store.readCore(false) : store.invalidate([["status"]]);
      await waitFor(() => expect(asked).toBe(1));
      await store.readCore(false);
      // The core handles the older request last, after its upgrade.
      core = APP_VERSION;
      release();
      await slow;
      await store.readCore(false);
      expect([older, asked, store.get("status")?.core_version]).toEqual([older, 3, APP_VERSION]);
    }
  });

  test("a failed version read is not repeated once the page closes or hides, the stream ends, or access is lost", async () => {
    for (const end of ["close", "hide", "drop", "refuse", "denied"] as const) for (const when of ["waiting", "reading"] as const) {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source), store = new Store(source), readCore = vi.spyOn(store, "readCore");
      const timers = new Map<number, () => void>(), listeners = new Map<string, () => void>(), streams: ChangeHandlers[] = [];
      let answer: (() => void) | null = null, visibility: DocumentVisibilityState = "visible", timer = 0;
      source.read = ((name, id) => (name === "status" ? new Promise((resolve) => { answer = () => resolve({ kind: "failed", offline: false, at: 0 }); }) : read(name, id))) as SyntheticSource["read"];
      source.changes = (_, handlers) => { streams.push(handlers); return { close: () => {} }; };
      const on = (type: string, listener: () => void) => { listeners.set(type, listener); };
      const host = {
        document: { get visibilityState() { return visibility; }, addEventListener: on, removeEventListener: () => {} }, addEventListener: on, removeEventListener: () => {}, random: () => 0,
        setTimeout: (handler: () => void) => { timers.set((timer += 1), handler); return timer; }, clearTimeout: (handle: number) => { timers.delete(handle); },
      } as unknown as LiveHost;
      const stop = new Live(store, host).start();
      await waitFor(() => expect(streams).toHaveLength(1));
      streams[0].message({ cursor: "s.1.1", events: [] });
      await waitFor(() => expect(answer).not.toBeNull());
      const failed = async () => { answer?.(); expect(await readCore.mock.results[0].value).toBe(true); };
      if (when === "waiting") { await failed(); expect(timers.size).toBeGreaterThan(0); }
      if (end === "close") stop();
      else if (end === "hide") { visibility = "hidden"; listeners.get("visibilitychange")?.(); }
      else if (end === "denied") store.credentialRefused();
      else streams[0].closed(end === "refuse");
      if (when === "reading") await failed();
      for (const handler of [...timers.values()]) handler();
      expect([end, when, readCore.mock.calls.length]).toEqual([end, when, 1]);
      stop();
    }
  });

  test("the kept copy holds no core version, also when a screen shows it", async () => {
    let saved: StoredSnapshot | null = null;
    const store = new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), { stored: { load: () => null, save: (snapshot) => { saved = snapshot; }, loadTalks: () => ({}), saveTalks() {}, mark: () => null, clear: () => {} } });
    store.want([["status"], ["devices"]]);
    await waitFor(() => expect([store.status("status"), store.status("devices")]).toEqual(["ok", "ok"]));
    await store.refresh();
    await store.caughtUp("s.1.0");
    const routes = Object.keys(saved!.routes);
    expect([routes.includes("devices"), routes.includes("status")]).toEqual([true, false]);
  });

  test("a failed read in settings keeps the notice, and a reconnect that finds the version unchanged clears the failure", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1" }), read = source.read.bind(source);
    let answer: "read" | "failed" | "unchanged" = "read";
    source.read = (async (name, id) => (name !== "status" || answer === "read" ? read(name, id) : answer === "failed" ? { kind: "failed", offline: false, at: 0 } : { kind: "unchanged", at: 0 })) as SyntheticSource["read"];
    const view = await openApp("#/settings/advanced", { source });
    await waitFor(() => expect(view.getByTestId("version-notice")).toBeTruthy());
    answer = "failed";
    await view.store.refresh();
    await waitFor(() => expect(view.getByTestId("read-failed")).toBeTruthy());
    expect(view.queryByTestId("version-notice")?.textContent).toContain("코어 업데이트 필요");
    answer = "unchanged";
    source.dropStreams();
    await waitFor(() => expect([view.queryByTestId("read-failed"), view.queryByTestId("version-notice")?.textContent]).toEqual([null, "코어 업데이트 필요"]), { timeout: 4000 });
  });

  test("a reconnect that starts over reads the version once, also in settings", async () => {
    for (const hash of ["#/todos", "#/settings/advanced"]) {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source), changes = source.changes.bind(source);
      const view = await openApp(hash, { source });
      await waitFor(() => expect(view.store.status("status")).toBe("ok"));
      await view.store.refresh();
      let asked = 0;
      source.read = ((name, id) => { if (name === "status") asked += 1; return read(name, id); }) as SyntheticSource["read"];
      source.changes = (_, handlers) => changes("s.999.4", handlers);
      const before = view.store.refreshes;
      source.dropStreams();
      await waitFor(() => expect(view.store.refreshes).toBeGreaterThan(before), { timeout: 4000 });
      expect([hash, source.stream.at(-1)?.first, asked]).toEqual([hash, "resync", 1]);
      view.unmount();
    }
  });
});
