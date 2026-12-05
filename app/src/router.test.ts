import { act, cleanup, render } from "@testing-library/preact";
import { h } from "preact";
import { afterEach, describe, expect, test } from "vitest";
import { back, baseOf, chatSideOf, defaultListFor, directionOf, href, isHiddenInWork, navigate, onSaveScroll, onStackMotion, parse, tabOf, useNav, type Direction } from "./router";
import { WORK_ONLY } from "./mode";

// Preact runs a passive effect's cleanup after paint; unmounting inside act flushes it before the test ends, so no
// timer outlives the test environment (and no old listener sees the next test's history).
afterEach(async () => {
  await act(async () => cleanup());
});

describe("the retired addresses (lina-app#285)", () => {
  test("a retired list opens the to-do view, 상태 opens settings, an agent its chat, a card or a group its item", () => {
    for (const hash of ["#/inbox", "#/today", "#/due", "#/goals", "#/done", "#/done?agent=a", "#/running", "#/home"]) expect(parse(hash), hash).toEqual({ name: "todos" });
    expect(parse("#/agents/ag-1")).toEqual({ name: "talk", id: "ag-1" });
    expect(parse("#/status")).toEqual({ name: "settings" });
    expect(parse("#/cards/k-1")).toEqual({ name: "item", id: "k-1" });
    expect(parse("#/group/k-1?agent=a")).toEqual({ name: "item", id: "k-1" });
  });

  test("a work-only build lands each on a screen it has", () => {
    for (const hash of ["#/inbox", "#/today", "#/due", "#/goals", "#/done", "#/done?agent=a", "#/running", "#/home", "#/agents/ag-1", "#/status"]) expect(parse(hash, true), hash).toEqual({ name: "todos" });
    expect(parse("#/cards/k-1", true)).toEqual({ name: "item", id: "k-1" });
    expect(parse("#/group/k-1?agent=a", true)).toEqual({ name: "item", id: "k-1" });
  });
});

describe("설정 and the lists it pushes", () => {
  test("#/settings is a list; what it pushes reads back as the same page", () => {
    expect(parse("#/settings")).toEqual({ name: "settings" });
    expect(href({ name: "settings" })).toBe("#/settings");
    expect(parse("#/settings/runner/codex/model")).toEqual({ name: "setting", page: "runner/codex/model" });
    expect(href({ name: "setting", page: "runner/codex/model" })).toBe("#/settings/runner/codex/model");
    expect(parse(href({ name: "setting", page: "device/a b" }))).toEqual({ name: "setting", page: "device/a b" });
  });
});

describe("the default build has no home", () => {
  test("an empty address and the root open conversations, while an item retains its address", () => {
    expect(parse("")).toEqual({ name: "talks" });
    expect(parse("#/")).toEqual({ name: "talks" });
    expect(parse("#/items/T4")).toEqual({ name: "item", id: "T4" });
  });

  test("#/talk chooses a chat and #/talk/<id> opens one agent's window; every screen belongs to one area", () => {
    expect(parse("#/talk")).toEqual({ name: "talks" });
    expect(parse("#/talk/ag-1")).toEqual({ name: "talk", id: "ag-1" });
    expect(href({ name: "talks" })).toBe("#/talk");
    expect(href({ name: "talk", id: "a b" })).toBe("#/talk/a%20b");
    expect(parse("#/talks")).toEqual({ name: "talks" });
    expect(defaultListFor({ name: "talk", id: "ag-1" })).toEqual({ name: "talks" });
    const tabs = ["#/talk", "#/talk/ag-1", "#/", "#/goals/G1", "#/items/T4", "#/todos", "#/settings", "#/settings/runner/codex"].map((hash) => tabOf(parse(hash)));
    expect(tabs).toEqual(["talk", "talk", "talk", "work", "work", "work", "status", "status"]);
  });

  test("an agent's sidebar has an address under its window (lina-app#514)", () => {
    const sides = {
      "#/talk/ag-1/me": { kind: "agent" },
      "#/talk/ag-1/activity": { kind: "activity" },
      "#/talk/ag-1/items/G%201": { kind: "item", id: "G 1" },
      "#/talk/ag-1/reports/R1": { kind: "report", id: "R1" },
      "#/talk/ag-1/reports/R1?v=2": { kind: "report", id: "R1", version: 2 },
      "#/talk/ag-1/runs/run-1/out/a%20b.txt": { kind: "result", run: "run-1", path: "out/a b.txt" },
    } as const;
    for (const [hash, side] of Object.entries(sides)) {
      expect(parse(hash), hash).toEqual({ name: "talk", id: "ag-1", side });
      expect(href({ name: "talk", id: "ag-1", side }), hash).toBe(hash);
      expect(tabOf(parse(hash))).toBe("talk");
    }
    expect(parse("#/talk/ag-1/unknown")).toEqual({ name: "talk", id: "ag-1" });
  });

  test("the card stays a query parameter beside a side path", () => {
    expect(parse("#/talk/ag-1/items/G1?card=C1")).toEqual({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" }, card: "C1" });
    expect(href({ name: "talk", id: "ag-1", side: { kind: "report", id: "R1", version: 3 }, card: "C 1" })).toBe("#/talk/ag-1/reports/R1?v=3&card=C+1");
    expect(parse("#/talk/ag-1?card=C1")).toEqual({ name: "talk", id: "ag-1", card: "C1" });
  });

  test("the older goal address opens that item in the sidebar", () => {
    expect(parse("#/talk/ag-1?goal=G1")).toEqual({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" } });
  });

  test("the default build does not remap talk or report addresses", () => {
    expect(WORK_ONLY).toBe(false);
    expect(parse("#/talk")).toEqual({ name: "talks" });
    expect(parse("#/reports/rep_1")).toEqual({ name: "report", id: "rep_1" });
    expect(parse("#/reports/rep_1?v=2")).toEqual({ name: "report", id: "rep_1", version: 2 });
  });
});

describe("a work-only build lands hidden addresses on the to-do list", () => {
  test("talk, settings and report addresses parse as the to-do list", () => {
    const hidden = ["#/talk", "#/talk/ag-1", "#/talk/ag-1?goal=G1", "#/talk/ag-1/activity", "#/settings", "#/settings/runner/codex", "#/reports/rep_1", "#/reports/rep_1?v=2"];
    for (const hash of hidden) expect(parse(hash, true), hash).toEqual({ name: "todos" });
    for (const hash of hidden) expect(isHiddenInWork(parse(hash, false).name), hash).toBe(true);
    expect(parse("#/", true)).toEqual({ name: "todos" });
    expect(parse("#/goals/G1", true)).toEqual({ name: "goal", id: "G1" });
    expect(parse("#/items/T4", true)).toEqual({ name: "item", id: "T4" });
  });
});

describe("stack direction", () => {
  test("a deeper stack is a push, a shallower one a pop, the same depth a plain swap", () => {
    expect(directionOf(["#/"], ["#/", "#/running"])).toBe("push");
    expect(directionOf(["#/", "#/running", "#/cards/k-101"], ["#/", "#/running"])).toBe("pop");
    expect(directionOf(["#/items/T4"], ["#/inbox"])).toBe("none");
  });
});

function Shown() {
  const { hash } = useNav();
  return h("p", { "data-testid": "shown" }, hash);
}

describe("the motion learns the direction before the screen swaps", () => {
  afterEach(() => {
    onStackMotion(null);
    onSaveScroll(() => ({}));
  });

  test("push on a link, pop on our back, pop on a replace back to the list", async () => {
    window.history.replaceState(null, "", "/app/#/");
    const view = render(h(Shown, null));
    const seen: { direction: Direction; before: string; after: string }[] = [];
    onStackMotion((direction, apply) => {
      const before = view.getByTestId("shown").textContent ?? "";
      void apply().then(() => seen.push({ direction, before, after: view.getByTestId("shown").textContent ?? "" }));
    });

    await act(async () => navigate("#/running"));
    await act(async () => {
      const popped = new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
      back();
      await popped;
    });
    await act(async () => navigate("#/inbox", { replace: true, direction: "pop" }));

    expect(seen).toEqual([
      { direction: "push", before: "#/", after: "#/running" },
      { direction: "pop", before: "#/running", after: "#/" },
      { direction: "pop", before: "#/", after: "#/inbox" },
    ]);
  });

  test("one back fires popstate and hashchange; the screen swaps once", async () => {
    window.history.replaceState(null, "", "/app/#/");
    render(h(Shown, null));
    const directions: Direction[] = [];
    onStackMotion((direction, apply) => {
      directions.push(direction);
      void apply();
    });
    await act(async () => navigate("#/goals"));
    await act(async () => {
      const changed = new Promise((resolve) => window.addEventListener("hashchange", resolve, { once: true }));
      window.history.back();
      await changed;
    });
    expect(directions).toEqual(["push", "none"]);
  });
  test("a browser back swaps at once; only our own back slides", async () => {
    window.history.replaceState(null, "", "/app/#/");
    render(h(Shown, null));
    const directions: Direction[] = [];
    onStackMotion((direction, apply) => {
      directions.push(direction);
      void apply();
    });
    const popped = () => new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
    await act(async () => navigate("#/goals"));
    await act(async () => {
      const done = popped();
      window.history.back();
      await done;
    });
    await act(async () => navigate("#/goals"));
    await act(async () => {
      const done = popped();
      back();
      await done;
    });
    expect(directions).toEqual(["push", "none", "push", "pop"]);
  });

  test("a swap that a newer one overtook does not bring back its screen or scroll when it runs late", async () => {
    window.history.replaceState({ stack: ["#/"], scroll: {} }, "", "/app/#/");
    // The menu is scrolled to 120 when its row is tapped; navigate saves that into the menu's history entry.
    onSaveScroll(() => ({ main: 120 }));
    const scrolls: number[] = [];
    function Scroll() {
      const { hash, state } = useNav();
      scrolls.push(state.scroll.main ?? 0);
      return h("p", { "data-testid": "shown" }, hash);
    }
    const view = render(h(Scroll, null));
    // A slow device: the push's swap waits for its frame, the back arrives first and its swap runs first, then the
    // skipped push's swap runs (the order a skipped View Transition can take).
    const queued: (() => Promise<void>)[] = [];
    onStackMotion((_direction, apply) => {
      queued.push(apply);
    });
    navigate("#/goals");
    await act(async () => {
      const done = new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
      window.history.back();
      await done;
    });
    expect(queued).toHaveLength(2);
    // Every swap completes, the late one too: a promise left pending holds its View Transition until it times out.
    // act renders when its callback returns, so each swap's promise is awaited after it.
    let newer: Promise<void> = Promise.resolve();
    let late: Promise<void> = Promise.resolve();
    await act(async () => {
      newer = queued[1]();
    });
    await newer;
    await act(async () => {
      late = queued[0]();
    });
    await late;
    expect(view.getByTestId("shown").textContent).toBe("#/");
    expect(scrolls.at(-1)).toBe(120);
  });
});

describe("the screen a detail frame stands over (lina-app#142)", () => {
  test("a link followed inside a frame that was opened directly keeps the screen that frame stood on", () => {
    expect(baseOf(parse("#/items/T4"), ["#/goals/G1", "#/items/T4"])).toEqual(baseOf(parse("#/goals/G1"), ["#/goals/G1"]));
    expect(baseOf(parse("#/items/T4"), ["#/talk/ag-1", "#/items/T4"])).toEqual({ name: "talk", id: "ag-1" });
  });

  test("a frame opened from a screen stands on that screen, and a lone frame falls back to its list", () => {
    expect(baseOf(parse("#/items/T4"), ["#/settings", "#/items/T4"])).toEqual({ name: "settings" });
    expect(baseOf(parse("#/items/T4"), ["#/items/T4"])).toEqual(defaultListFor(parse("#/items/T4")));
  });
});

describe("a frame over an agent's chat is that chat's sidebar (lina-app#514)", () => {
  test("the standalone address of an item, a report or a run's file becomes the chat's sidebar address", () => {
    const stack = ["#/talk/ag-1?card=C1"];
    expect(chatSideOf(parse("#/items/T4"), [...stack, "#/items/T4"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "item", id: "T4" } });
    expect(chatSideOf(parse("#/goals/G1"), [...stack, "#/goals/G1"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "item", id: "G1" } });
    expect(chatSideOf(parse("#/reports/R1?v=2"), [...stack, "#/reports/R1?v=2"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "report", id: "R1", version: 2 } });
    expect(chatSideOf(parse("#/runs/r1/a.txt"), [...stack, "#/runs/r1/a.txt"])).toEqual({ name: "talk", id: "ag-1", card: "C1", side: { kind: "result", run: "r1", path: "a.txt" } });
  });

  test("a frame over the to-do list, Desk or settings, and a screen that is no frame, keep their address", () => {
    expect(chatSideOf(parse("#/items/T4"), ["#/todos", "#/items/T4"])).toBeNull();
    expect(chatSideOf(parse("#/items/T4"), ["#/settings", "#/items/T4"])).toBeNull();
    expect(chatSideOf(parse("#/items/T4"), ["#/items/T4"])).toBeNull();
    expect(chatSideOf(parse("#/desk/r/a.md"), ["#/talk/ag-1", "#/desk/r/a.md"])).toBeNull();
    expect(chatSideOf(parse("#/talk/ag-1"), ["#/talk/ag-1"])).toBeNull();
  });

  test("the address bar shows the chat's own address once the app has read it", async () => {
    window.history.replaceState({ stack: ["#/talk/ag-1"], scroll: {} }, "", "/app/#/talk/ag-1");
    const view = render(h(Shown, null));
    await act(async () => navigate("#/items/T4"));
    expect(view.getByTestId("shown").textContent).toBe("#/talk/ag-1/items/T4");
    expect(window.location.hash).toBe("#/talk/ag-1/items/T4");
    expect((window.history.state as { stack: string[] }).stack).toEqual(["#/talk/ag-1", "#/talk/ag-1/items/T4"]);
  });
});
