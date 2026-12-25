import { act, cleanup, render } from "@testing-library/preact";
import { h } from "preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { WORK_ONLY } from "./mode";
import { selectHome, selectTab, selectTodos, todosTab, currentPath, back, baseOf, chatSideOf, defaultListFor, directionOf, href, isHiddenInWork, navigate, onSaveScroll, onStackMotion, parse, tabOf, useNav, type Direction } from "./router";
import { opened, popped, sameSide, synced, under, type SideItem, type SideStack } from "./side";

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  onStackMotion(null);
  onSaveScroll(() => ({}));
});

function Shown() {
  const { hash } = useNav();
  return h("p", { "data-testid": "shown" }, hash);
}

describe("router parsing, work-only remapping, motion, base/chatSide and side stack", () => {
  test("parses active and retired hashes in full & work-only mode and formats href/tabOf", () => {
    for (const hash of ["#/inbox", "#/today", "#/due", "#/goals", "#/done", "#/done?agent=a", "#/running", "#/home"]) {
      expect(parse(hash), hash).toEqual({ name: "todos" });
      expect(parse(hash, true), hash).toEqual({ name: "todos" });
    }
    expect([parse("#/agents/ag-1"), parse("#/status"), parse("#/cards/k-1"), parse("#/group/k-1?agent=a")]).toEqual([{ name: "talk", id: "ag-1" }, { name: "settings" }, { name: "item", id: "k-1" }, { name: "item", id: "k-1" }]);
    expect([parse("#/agents/ag-1", true), parse("#/status", true), parse("#/cards/k-1", true), parse("#/group/k-1?agent=a", true)]).toEqual([{ name: "todos" }, { name: "todos" }, { name: "item", id: "k-1" }, { name: "item", id: "k-1" }]);

    expect(WORK_ONLY).toBe(false);
    expect([parse(""), parse("#/"), parse("#/talk"), parse("#/talks"), parse("#/talk/ag-1"), parse("#/items/T4"), parse("#/reports/rep_1?v=2")]).toEqual([
      { name: "talks" }, { name: "talks" }, { name: "talks" }, { name: "talks" }, { name: "talk", id: "ag-1" }, { name: "item", id: "T4" }, { name: "report", id: "rep_1", version: 2 },
    ]);
    expect([href({ name: "settings" }), parse("#/settings/runner/codex/effort"), parse(href({ name: "setting", page: "device/a b" })), href({ name: "setting", page: "device/x/effort" }), href({ name: "setting", page: "runner/x/y/effort" })]).toEqual([
      "#/settings", { name: "setting", page: "runner/codex/effort" }, { name: "setting", page: "device/a b" }, "#/settings/device/x%2Feffort", "#/settings/runner/x%2Fy/effort",
    ]);
    expect(defaultListFor({ name: "talk", id: "ag-1" })).toEqual({ name: "talks" });
    expect(["#/talk", "#/talk/ag-1", "#/", "#/goals/G1", "#/items/T4", "#/todos", "#/settings", "#/settings/runner/codex"].map((s) => tabOf(parse(s)))).toEqual(["talk", "talk", "talk", "work", "work", "work", "status", "status"]);

    expect([parse("#/nodes"), href({ name: "nodes" }), tabOf(parse("#/nodes")), parse("#/nodes", true)]).toEqual([{ name: "nodes" }, "#/nodes", "status", { name: "todos" }]);

    const sides = {
      "#/talk/ag-1/me": { kind: "agent" },
      "#/talk/ag-1/activity": { kind: "activity" },
      "#/talk/ag-1/items/G%201": { kind: "item", id: "G 1" },
      "#/talk/ag-1/reports/R1": { kind: "report", id: "R1" },
      "#/talk/ag-1/reports/R1?v=2": { kind: "report", id: "R1", version: 2 },
      "#/talk/ag-1/runs/run-1/out/a%20b.txt": { kind: "result", run: "run-1", path: "out/a b.txt" },
    } as const;
    for (const [s, side] of Object.entries(sides)) {
      expect(parse(s), s).toEqual({ name: "talk", id: "ag-1", side });
      expect(href({ name: "talk", id: "ag-1", side }), s).toBe(s);
      expect(tabOf(parse(s))).toBe("talk");
    }
    expect(parse("#/talk/ag-1/unknown")).toEqual({ name: "talk", id: "ag-1" });
    expect(parse("#/talk/ag-1/items/G1?card=C1")).toEqual({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" }, card: "C1" });
    expect(href({ name: "talk", id: "ag-1", side: { kind: "report", id: "R1", version: 3 }, card: "C 1" })).toBe("#/talk/ag-1/reports/R1?v=3&card=C+1");
    expect(parse("#/talk/ag-1?goal=G1")).toEqual({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" } });

    const hidden = ["#/talk", "#/talk/ag-1", "#/talk/ag-1?goal=G1", "#/talk/ag-1/activity", "#/settings", "#/settings/runner/codex", "#/nodes", "#/reports/rep_1", "#/reports/rep_1?v=2"];
    for (const s of hidden) { expect(parse(s, true)).toEqual({ name: "todos" }); expect(isHiddenInWork(parse(s, false).name)).toBe(true); }
    expect([parse("#/", true), parse("#/goals/G1", true), parse("#/items/T4", true)]).toEqual([{ name: "todos" }, { name: "goal", id: "G1" }, { name: "item", id: "T4" }]);
  });
  test("a node's address keeps every slash of its name, leading, trailing and doubled", () => {
    const names = ["node/", "/node", "a//b", "lab/desk"];
    expect(names.map((n) => parse(href({ name: "setting", page: `device/${n}` })))).toEqual(names.map((n) => ({ name: "setting", page: `device/${n}` })));
    expect(href({ name: "setting", page: "device/node/" })).toBe("#/settings/device/node%2F");
  });

  test("directionOf, stack motion ordering, stale-swap cancellation, baseOf and chatSideOf", async () => {
    expect([directionOf(["#/"], ["#/", "#/running"]), directionOf(["#/", "#/running", "#/cards/k-101"], ["#/", "#/running"]), directionOf(["#/items/T4"], ["#/inbox"])]).toEqual(["push", "pop", "none"]);

    window.history.replaceState(null, "", "/app/#/");
    const v1 = render(h(Shown, null));
    const seen: { direction: Direction; before: string; after: string }[] = [];
    onStackMotion((d, apply) => { const before = v1.getByTestId("shown").textContent ?? ""; void apply().then(() => seen.push({ direction: d, before, after: v1.getByTestId("shown").textContent ?? "" })); });
    await act(async () => navigate("#/running"));
    await act(async () => { const p = new Promise((r) => window.addEventListener("popstate", r, { once: true })); back(); await p; });
    await act(async () => navigate("#/inbox", { replace: true, direction: "pop" }));
    expect(seen).toEqual([{ direction: "push", before: "#/", after: "#/running" }, { direction: "pop", before: "#/running", after: "#/" }, { direction: "pop", before: "#/", after: "#/inbox" }]);
    await act(async () => cleanup());

    window.history.replaceState(null, "", "/app/#/");
    render(h(Shown, null));
    const dirs: Direction[] = [];
    onStackMotion((d, apply) => { dirs.push(d); void apply(); });
    const poppedEv = () => new Promise((r) => window.addEventListener("popstate", r, { once: true }));
    await act(async () => navigate("#/goals"));
    await act(async () => { const d = poppedEv(); window.history.back(); await d; });
    await act(async () => navigate("#/goals"));
    await act(async () => { const d = poppedEv(); back(); await d; });
    expect(dirs).toEqual(["push", "none", "push", "pop"]);
    await act(async () => cleanup());

    window.history.replaceState({ stack: ["#/"], scroll: {} }, "", "/app/#/");
    onSaveScroll(() => ({ main: 120 }));
    const scrolls: number[] = [];
    function Scroll() { const { hash, state } = useNav(); scrolls.push(state.scroll.main ?? 0); return h("p", { "data-testid": "shown" }, hash); }
    const vOvertake = render(h(Scroll, null));
    const queued: (() => Promise<void>)[] = [];
    onStackMotion((_d, apply) => queued.push(apply));
    navigate("#/goals");
    await act(async () => { const d = poppedEv(); window.history.back(); await d; });
    expect(queued).toHaveLength(2);
    let newer = Promise.resolve();
    let late = Promise.resolve();
    await act(async () => { newer = queued[1](); });
    await newer;
    await act(async () => { late = queued[0](); });
    await late;
    expect([vOvertake.getByTestId("shown").textContent, scrolls.at(-1)]).toEqual(["#/", 120]);
    onStackMotion(null);
    await act(async () => cleanup());

    expect(baseOf(parse("#/items/T4"), ["#/goals/G1", "#/items/T4"])).toEqual(baseOf(parse("#/goals/G1"), ["#/goals/G1"]));
    expect(baseOf(parse("#/items/T4"), ["#/talk/ag-1", "#/items/T4"])).toEqual({ name: "talk", id: "ag-1" });
    expect(baseOf(parse("#/items/T4"), ["#/settings", "#/items/T4"])).toEqual({ name: "settings" });
    expect(baseOf(parse("#/items/T4"), ["#/items/T4"])).toEqual(defaultListFor(parse("#/items/T4")));

    const baseStack = ["#/talk/ag-1?card=C1"];
    expect(chatSideOf(parse("#/items/T4"), [...baseStack, "#/items/T4"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "item", id: "T4" } });
    expect(chatSideOf(parse("#/goals/G1"), [...baseStack, "#/goals/G1"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "item", id: "G1" } });
    expect(chatSideOf(parse("#/reports/R1?v=2"), [...baseStack, "#/reports/R1?v=2"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "report", id: "R1", version: 2 } });
    expect(chatSideOf(parse("#/runs/r1/a.txt"), [...baseStack, "#/runs/r1/a.txt"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "result", run: "r1", path: "a.txt" } });
    expect([chatSideOf(parse("#/items/T4"), ["#/todos", "#/items/T4"]), chatSideOf(parse("#/desk/r/a.md"), ["#/talk/ag-1", "#/desk/r/a.md"]), chatSideOf(parse("#/talk/ag-1"), ["#/talk/ag-1"])]).toEqual([null, null, null]);

    window.history.replaceState({ stack: ["#/talk/ag-1"], scroll: {} }, "", "/app/#/talk/ag-1");
    const vAddr = render(h(Shown, null));
    await act(async () => navigate("#/items/T4"));
    expect(vAddr.getByTestId("shown").textContent).toBe("#/talk/ag-1/items/T4");
    expect(currentPath()).toEqual(["#/talk/ag-1", "#/talk/ag-1/items/T4"]);
  });

  test("list picks replace, links stack, revisits rewind, paths are bounded and tab-local", async () => {
    history.replaceState(null, "", "#/talk");
    const view = render(h(Shown, null));
    const rewind = async (action: () => void) => act(async () => {
      const done = new Promise(resolve => window.addEventListener("popstate", resolve, { once: true }));
      action(); await done;
    });
    await act(async () => navigate("#/talk/a", { pick: "home" }));
    const length = history.length;
    await act(async () => navigate("#/talk/b", { pick: "home" }));
    expect(history.length).toBe(length);
    expect(currentPath()).toEqual(["#/talk", "#/talk/b"]);
    await act(async () => selectTab("desk"));
    await act(async () => navigate("#/desk/r/a", { pick: "desk" }));
    for (const id of [1, 2, 3, 4, 5, 6]) await act(async () => navigate(`#/views/${id}`));
    expect(currentPath()).toEqual(["#/desk", "#/views/2", "#/views/3", "#/views/4", "#/views/5", "#/views/6"]);
    expect(history.state).toEqual({ i: 6, signIn: null });
    await rewind(() => navigate("#/views/3"));
    expect(currentPath()).toEqual(["#/desk", "#/views/2", "#/views/3"]);
    await rewind(() => selectTab("home"));
    expect(currentPath()).toEqual(["#/talk", "#/talk/b"]);
    await rewind(() => selectTab("home"));
    expect(currentPath()).toEqual(["#/talk"]);
    await act(async () => selectTab("desk"));
    view.unmount();
    render(h(Shown, null));
    expect(currentPath()).toEqual(["#/desk", "#/views/2", "#/views/3"]);
    await rewind(() => selectTab("desk"));
    await rewind(back);
    expect(currentPath()).toEqual(["#/talk"]);
  });

  test("narrowing a runner setting keeps each parent reachable by Back", async () => {
    const media = Object.assign(new EventTarget(), { matches: true });
    vi.stubGlobal("matchMedia", () => media);
    history.replaceState(null, "", "#/talk");
    const view = render(h(Shown, null));
    await act(async () => selectTab("settings"));
    const parents = ["#/me", "#/settings", "#/settings/advanced", "#/settings/runner/codex"];
    for (const hash of [...parents.slice(1), "#/settings/runner/codex/effort"]) await act(async () => navigate(hash));
    vi.useFakeTimers();
    await act(async () => {
      media.matches = false;
      media.dispatchEvent(new Event("change"));
      await vi.runAllTimersAsync();
    });
    for (const parent of parents.reverse()) {
      await act(async () => {
        back();
        await vi.runAllTimersAsync();
      });
      expect(view.getByTestId("shown").textContent).toBe(parent);
    }
  });

  describe("the phone's to-dos tab", () => {
    // Counts drawings too: the bar has to be drawn again when only the tab changes.
    let drawn = "";
    function Bar() {
      const { hash } = useNav();
      drawn = (todosTab() ? "todos " : "other ") + hash;
      return h("p", null, drawn);
    }
    const settle = async (action: () => void) => { await act(async () => { action(); await vi.runAllTimersAsync(); }); };
    const start = (hash: string) => { vi.useFakeTimers(); history.replaceState(null, "", hash); render(h(Bar, null)); };

    test("it opens from to-dos that another tab shows, at the same address", async () => {
      start("#/feed");
      await settle(() => navigate("#/todos"));
      expect(drawn).toBe("other #/todos");
      await settle(selectTodos);
      expect(drawn).toBe("todos #/todos");
      expect(currentPath()).toEqual(["#/talk", "#/todos"]);
      expect(history.state.i).toBe(1);
      await settle(() => selectTab("feed"));
      await settle(selectHome);
      expect(currentPath()).toEqual(["#/talk"]);
    });

    test("it stays current over search and at the end of a long path", async () => {
      start("#/talk?page=search");
      await settle(() => navigate("#/todos"));
      expect(drawn).toBe("todos #/todos");
      for (const id of [1, 2, 3, 4, 5, 6]) await settle(() => navigate("#/views/" + id));
      expect(drawn).toBe("todos #/views/6");
      expect(currentPath()[1]).toBe("#/todos");
      expect(history.state.i).toBe(currentPath().length - 1);
      await settle(selectHome);
      expect(currentPath()).toEqual(["#/talk"]);
    });

    test("it keeps its list and Home's agent when the window narrows", async () => {
      const media = Object.assign(new EventTarget(), { matches: true });
      vi.stubGlobal("matchMedia", () => media);
      start("#/talk?agent=a");
      await settle(() => navigate("#/talk/a"));
      await settle(() => navigate("#/todos"));
      await settle(() => navigate("#/views/1"));
      await settle(() => { media.matches = false; media.dispatchEvent(new Event("change")); });
      expect(currentPath()).toEqual(["#/talk?agent=a", "#/todos", "#/views/1"]);
      expect(todosTab()).toBe(true);
      await settle(selectHome);
      expect(currentPath()).toEqual(["#/talk?agent=a"]);
    });

    test("it stays under a goal and the report open over it when the window narrows", async () => {
      const media = Object.assign(new EventTarget(), { matches: true });
      vi.stubGlobal("matchMedia", () => media);
      start("#/talk?agent=a");
      await settle(() => navigate("#/talk/a"));
      await settle(() => navigate("#/todos"));
      await settle(() => navigate("#/threads/a/G1"));
      await settle(() => navigate("#/reports/R1"));
      await settle(() => { media.matches = false; media.dispatchEvent(new Event("change")); });
      expect(currentPath()).toEqual(["#/talk?agent=a", "#/todos", "#/threads/a/G1", "#/reports/R1"]);
      expect(todosTab()).toBe(true);
    });
  });

  test("Feed remembers its view, replaces on switch and pushes articles", async () => {
    history.replaceState(null, "", "#/feed?view=timeline");
    render(h(Shown, null));
    expect(parse(location.hash)).toEqual({ name: "feed", view: "timeline" });
    await act(async () => navigate("#/feed?view=articles"));
    expect(currentPath()).toEqual(["#/feed?view=articles"]);
    expect(parse(location.hash)).toEqual({ name: "feed", view: "articles" });
    await act(async () => navigate("#/feed/a/a%2Fb"));
    expect(currentPath()).toEqual(["#/feed?view=articles", "#/feed/a/a%2Fb"]);
    expect(parse(location.hash)).toEqual({ name: "article", id: "a/b" });
    expect(parse("#/world/old")).toEqual({ name: "feed" });
    expect(parse("#/scenarios/one")).toEqual({ name: "scenario", id: "one" });
  });

  test("side stack transitions (sameSide, under, opened, popped, synced)", () => {
    const ag: SideItem = { kind: "agent" };
    const actv: SideItem = { kind: "activity" };
    const goal: SideItem = { kind: "item", id: "G1" };
    const todo: SideItem = { kind: "item", id: "T1" };
    const rep = (v?: number): SideItem => (v === undefined ? { kind: "report", id: "R1" } : { kind: "report", id: "R1", version: v });
    expect([sameSide(goal, { kind: "item", id: "G1" }), sameSide(goal, todo), sameSide(rep(), rep(2)), sameSide(rep(2), rep(2)), sameSide({ kind: "result", run: "r", path: "a/b" }, { kind: "result", run: "r", path: "a/b" }), sameSide(ag, actv), sameSide(undefined, undefined), sameSide(ag, undefined)]).toEqual([true, false, false, true, true, false, true, false]);
    expect([under(ag), under(goal)]).toEqual([[ag], [ag, goal]]);
    expect([opened([ag, goal, todo], actv, "chat"), opened([], goal, "chat"), opened([ag, goal], ag, "chat")]).toEqual([[ag, actv], [ag, goal], [ag]]);
    expect([opened([ag, actv], goal, "panel"), opened([ag, goal], ag, "panel"), opened([ag, goal], goal, "panel")]).toEqual([[ag, actv, goal], [ag], [ag, goal]]);
    expect([opened([ag, rep()], rep(2), "panel"), opened([ag, rep(2)], rep(), "panel"), opened([ag, goal], rep(), "panel"), opened([ag, rep()], { kind: "report", id: "R2" }, "panel")]).toEqual([[ag, rep(2)], [ag, rep()], [ag, goal, rep()], [ag, rep(), { kind: "report", id: "R2" }]]);
    expect([popped([ag, goal, todo]), popped([ag]), popped([])]).toEqual([[ag, goal], [ag], []]);

    const stack: SideStack = [ag, actv, goal];
    expect(synced(stack, undefined)).toEqual([]);
    expect(synced(stack, goal)).toBe(stack);
    expect(synced(stack, actv)).toEqual([ag, actv]);
    expect([synced(stack, todo), synced([], goal), synced(stack, ag)]).toEqual([[ag, todo], [ag, goal], [ag]]);
  });
});
