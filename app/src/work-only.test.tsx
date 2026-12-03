/**
 * The work-only build (`VITE_LINA_MODE=work`): no talk, status or agent-ops in the UI or in the reads.
 * Isolated from the default-build tests by mocking `./mode`.
 */
import { cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";

vi.mock("./mode", () => ({
  WORK_ONLY: true,
  APP_NAME: "LINA 작업",
  stampManifest: (json: string, name: string) => {
    const manifest = JSON.parse(json) as { name: string; short_name: string; description: string };
    manifest.name = name;
    manifest.short_name = name;
    manifest.description = `${name} on the phone Home Screen.`;
    return `${JSON.stringify(manifest, null, 2)}\n`;
  },
}));

import { App, pushHref } from "./app";
import { nowSeconds } from "./data/source";
import { buildModel } from "./model";
import { AGENT_OPS_ROUTES, LIST_ROUTES, SLOW_ROUTES, Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import type { RouteName } from "./api/client";
import { WORK_ONLY } from "./mode";
import { href, parse } from "./router";

beforeEach(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/");
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function asked(source: SyntheticSource): { reads: string[]; talks: string[] } {
  const reads: string[] = [];
  const talks: string[] = [];
  const read = source.read.bind(source);
  source.read = ((name: RouteName, id?: string) => {
    reads.push(id === undefined ? name : `${name}:${id}`);
    return read(name, id);
  }) as SyntheticSource["read"];
  const talk = source.talk.bind(source);
  source.talk = (async (...args: Parameters<SyntheticSource["talk"]>) => {
    talks.push(args[0]);
    return talk(...args);
  }) as SyntheticSource["talk"];
  const agentTalk = source.agentTalk.bind(source);
  source.agentTalk = (async (...args: Parameters<SyntheticSource["agentTalk"]>) => {
    talks.push(`agent:${args[0]}`);
    return agentTalk(...args);
  }) as SyntheticSource["agentTalk"];
  const history = source.agentTalkHistory.bind(source);
  source.agentTalkHistory = (async (...args: Parameters<SyntheticSource["agentTalkHistory"]>) => {
    talks.push(`history:${args[0]}`);
    return history(...args);
  }) as SyntheticSource["agentTalkHistory"];
  return { reads, talks };
}

async function open(hash: string, source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return { view, source };
}

describe("work-only mode", () => {
  test("opening without a hash starts on work and reads only the ledger lists", async () => {
    const source = new SyntheticSource();
    const spy = asked(source);
    const { view } = await open("", source);
    expect(view.getByTestId("screen-todos")).toBeTruthy();
    expect(view.queryByTestId("screen-running")).toBeNull();
    // Startup and the synthetic stream's first synchronization each read the same lists.
    expect(spy.reads).toEqual(["items", "items:final:50", "agents", "approvals", "items", "items:final:50", "agents", "approvals"]);
    expect(spy.talks).toEqual([]);
    expect(window.location.hash).toBe("");
  });

  test("the mock is on, lists are the open and final items and the agents, and no slow agent-ops routes", () => {
    expect(WORK_ONLY).toBe(true);
    expect(LIST_ROUTES).toEqual([["items"], ["items", "final:50"], ["agents"]]);
    expect(SLOW_ROUTES).toEqual([]);
    expect(AGENT_OPS_ROUTES.has("devices")).toBe(true);
    expect(AGENT_OPS_ROUTES.has("report")).toBe(true);
    expect(AGENT_OPS_ROUTES.has("reports")).toBe(true);
    expect(parse("#/talk")).toEqual({ name: "todos" });
    expect(parse("#/status")).toEqual({ name: "todos" });
    expect(parse("#/cards/k-101")).toEqual({ name: "todos" });
    expect(parse("#/reports/rep_1")).toEqual({ name: "todos" });
    expect(href({ name: "home" })).toBe("#/");
  });

  test("the first refresh reads only the items and agents, never talk or agent-ops endpoints", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const spy = asked(source);
    const store = new Store(source, { afterPaint: async () => {} });
    await store.refresh();
    expect(spy.reads).toEqual(["items", "items:final:50", "agents", "approvals"]);
    expect(spy.reads.some((name) => name === "devices")).toBe(false);
    expect(spy.talks).toEqual([]);
    store.want([["report", "rep_1"], ["reports", "k-101"], ["item", "T2"]]);
    await waitFor(() => expect(store.get("item", "T2")).toBeTruthy());
    expect(spy.reads.filter((name) => name.startsWith("report"))).toEqual([]);
    expect(spy.reads).toContain("item:T2");
  });

  test("the work home has no talk or status tabs, no running or agent rows, and no talk or retry controls", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const spy = asked(source);
    const { view } = await open("#/", source);
    expect(view.container.querySelector("[data-lina-mode=work]")).toBeTruthy();
    expect(view.queryByTestId("tabs")).toBeNull();
    expect(view.queryByTestId("tab-talk")).toBeNull();
    expect(view.queryByTestId("tab-status")).toBeNull();
    expect(view.queryByTestId("nav-running")).toBeNull();
    expect(view.queryByTestId("nav-status")).toBeNull();
    expect(view.queryByTestId("nav-settings")).toBeNull();
    expect(view.container.querySelector("[data-testid^=nav-agent-]")).toBeNull();
    expect(view.container.querySelector("[data-testid^=nav-talk-]")).toBeNull();
    expect(view.queryByTestId("nav-inbox")).toBeNull();
    expect(view.getByTestId("nav-due")).toBeTruthy();
    expect(view.getByTestId("nav-done")).toBeTruthy();
    expect(view.getByTestId("nav-goals")).toBeTruthy();
    expect(view.getByTestId("nav-today")).toBeTruthy();
    expect(view.queryByTestId("retry")).toBeNull();
    expect(view.queryByTestId("screen-status")).toBeNull();
    expect(spy.talks).toEqual([]);
    expect(spy.reads.some((name) => name === "devices")).toBe(false);
  });

  test("deep links to talk, status, running and cards open the work home", async () => {
    for (const hash of ["#/talk", "#/talk/ag-1", "#/status", "#/settings", "#/running", "#/cards/k-101", "#/agents/ag-1", "#/reports/rep_1"]) {
      const { view } = await open(hash);
      expect(view.queryByTestId("tabs"), hash).toBeNull();
      expect(view.queryByTestId("screen-status"), hash).toBeNull();
      expect(view.queryByTestId("pick-agent"), hash).toBeNull();
      expect(view.getByTestId("screen-todos"), hash).toBeTruthy();
      expect(view.queryByTestId("screen-running"), hash).toBeNull();
      expect(parse(window.location.hash).name, hash).toBe("todos");
      expect(hash === "#/running" ? window.location.hash === "#/running" : window.location.hash === "" || window.location.hash === "#/", hash).toBe(true);
      view.unmount();
    }
  });

  test("inbox, due, today, done and goals stay", async () => {
    const inbox = await open("#/inbox");
    expect(inbox.view.getByTestId("screen-inbox")).toBeTruthy();
    inbox.view.unmount();

    const due = await open("#/due");
    expect(due.view.getByTestId("screen-due")).toBeTruthy();
    due.view.unmount();

    const today = await open("#/today");
    expect(today.view.getByTestId("screen-today")).toBeTruthy();
    expect(today.view.queryByTestId("today-running")).toBeNull();
    expect(today.view.getByTestId("today-decide")).toBeTruthy();
    expect(today.view.getByTestId("today-due")).toBeTruthy();
    expect(today.view.getByTestId("today-done")).toBeTruthy();
    today.view.unmount();

    const done = await open("#/done");
    expect(done.view.getByTestId("screen-done")).toBeTruthy();
    expect(done.view.queryByTestId("done-filter")).toBeNull();
    done.view.unmount();

    const goals = await open("#/goals");
    expect(goals.view.getByTestId("screen-goals")).toBeTruthy();
    goals.view.unmount();
  });

  test("a restored snapshot does not keep the agent-ops reads", () => {
    const stored = {
      load: () => ({
        cursor: "s.1",
        owner: "o",
        routes: {
          items: { data: { items: [] } },
          agents: { data: { agents: [] } },
          devices: { data: { machines: [] } },
        },
      }),
      save() {},
      clear() {},
    };
    const store = new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), { stored, afterPaint: async () => {} });
    expect(store.get("items")).toBeDefined();
    expect(store.get("agents")).toBeDefined();
    expect(store.get("devices")).toBeUndefined();
  });

  test("an ask, and a reply whose item is gone, open the to-do list and not 수신함", async () => {
    const store = new Store(new SyntheticSource(), { afterPaint: async () => {} });
    await store.refresh();
    const model = buildModel(store.input(), nowSeconds());
    expect(pushHref(model, { kind: "ask", target: "T2", hash: "#/inbox", tag: "ask:T2:1" })).toBe("#/todos");
    expect(pushHref(model, { kind: "reply", target: "gone", hash: "#/items/gone", tag: "reply:gone:1" })).toBe("#/todos");
  });

  test("a goal's question opens as its item and is answered there, its row leaving the inbox, with no card page in the work install", async () => {
    const { view } = await open("#/inbox");
    const link = () => view.queryAllByRole("link").find((each) => each.getAttribute("href") === href({ name: "item", id: "k-102-ask" }));
    expect(link()).toBeTruthy();
    expect(view.getAllByRole("link").some((each) => each.getAttribute("href")?.startsWith("#/cards/"))).toBe(false);
    fireEvent.click(link()!);
    await waitFor(() => expect(window.location.hash).toBe("#/items/k-102-ask"));
    const box = await waitFor(() => view.getByTestId("decision-answer"));
    const choice = box.querySelector<HTMLButtonElement>("button.choice");
    if (choice) fireEvent.click(choice);
    else {
      fireEvent.input(box.querySelector("textarea, input")!, { target: { value: "앞 여섯 자리까지" } });
      fireEvent.submit(box.querySelector("form")!);
    }
    await waitFor(() => expect(link()).toBeUndefined());
  });

  test("a goal or a finished row opened from the home list reads its record and not its reports", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    expect((await source.answer("T3", { text: "" })).ok).toBe(true);
    const spy = asked(source);
    const { view } = await open("#/", source);
    const openRow = async (row: Element) => {
      const id = row.getAttribute("data-id");
      fireEvent.click(row.querySelector("button")!);
      await waitFor(() => expect(spy.reads).toContain(`item:${id}`));
      expect(spy.reads.some((name) => name.startsWith("reports:"))).toBe(false);
      const panel = view.getByTestId("todo-panel");
      await waitFor(() => expect(panel.querySelector("[data-testid=detail-loading]")).toBeNull());
      expect(panel.querySelector("[data-testid=screen-goal], [data-testid=screen-item], [data-testid=screen-card]")).toBeTruthy();
      fireEvent.click(view.getByTestId("panel-close"));
      await waitFor(() => expect(view.queryByTestId("todo-panel")).toBeNull());
    };
    await openRow(view.getAllByTestId("goal-row")[0]);
    fireEvent.click(view.getByTestId("todo-finished-toggle"));
    await openRow(await waitFor(() => view.getAllByTestId("finished-row")[0]));
  });
});
