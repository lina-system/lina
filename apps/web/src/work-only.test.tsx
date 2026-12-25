import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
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

import type { RouteName } from "../../client/src/api/client";
import { App, pushHref } from "./app";
import { nowSeconds } from "../../client/src/data/source";
import { AGENT_OPS_ROUTES, LIST_ROUTES, SLOW_ROUTES, Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { WORK_ONLY } from "./mode";
import { buildModel } from "../../client/src/model";
import { href, parse } from "./router";
import { TOKEN_KEY } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { settle, signedIn, typeText } from "./test/helpers";

beforeEach(() => {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: true, media: q, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/");
});

afterEach(() => { cleanup(); vi.unstubAllGlobals(); localStorage.clear(); });

function spySource(source: SyntheticSource) {
  const reads: string[] = [];
  const talks: string[] = [];
  const r = source.read.bind(source);
  source.read = ((n: RouteName, id?: string) => (reads.push(id === undefined ? n : `${n}:${id}`), r(n, id))) as SyntheticSource["read"];
  const t = source.talk.bind(source);
  source.talk = (async (...a: Parameters<SyntheticSource["talk"]>) => (talks.push(a[0]), t(...a))) as SyntheticSource["talk"];
  const at = source.agentTalk.bind(source);
  source.agentTalk = (async (...a: Parameters<SyntheticSource["agentTalk"]>) => (talks.push(`agent:${a[0]}`), at(...a))) as SyntheticSource["agentTalk"];
  const h = source.agentTalkHistory.bind(source);
  source.agentTalkHistory = (async (...a: Parameters<SyntheticSource["agentTalkHistory"]>) => (talks.push(`history:${a[0]}`), h(...a))) as SyntheticSource["agentTalkHistory"];
  return { reads, talks };
}

async function openWork(hash: string, source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return { view, source };
}

describe("work-only mode", () => {
  test("startup, routing, routes, snapshot filtering and push notifications exclude talk/settings/ops", async () => {
    expect([WORK_ONLY, LIST_ROUTES, SLOW_ROUTES, AGENT_OPS_ROUTES.has("report"), AGENT_OPS_ROUTES.has("reports")]).toEqual([true, [["items"], ["items", "final:50"], ["agents"]], [], true, true]);
    expect([parse("#/talk"), parse("#/status"), parse("#/cards/k-101"), parse("#/reports/rep_1"), href({ name: "home" })]).toEqual([{ name: "todos" }, { name: "todos" }, { name: "item", id: "k-101" }, { name: "todos" }, "#/"]);

    const srcStart = new SyntheticSource();
    const sStart = spySource(srcStart);
    const { view: vStart } = await openWork("", srcStart);
    expect([vStart.getByTestId("screen-todos") !== null, vStart.queryByTestId("screen-running"), window.location.hash]).toEqual([true, null, ""]);
    expect(sStart.reads).toEqual(["items", "items:final:50", "agents", "notices", "status", "items", "items:final:50", "agents", "notices"]);
    expect(sStart.talks).toEqual([]);
    vStart.unmount();

    const srcRef = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const sRef = spySource(srcRef);
    const storeRef = new Store(srcRef, { afterPaint: async () => {} });
    await storeRef.refresh();
    storeRef.want([["report", "rep_1"], ["reports", "k-101"], ["item", "T2"]]);
    await waitFor(() => expect(storeRef.get("item", "T2")).toBeTruthy());
    expect([sRef.reads.some((n) => n.startsWith("report")), sRef.reads.includes("item:T2"), sRef.talks]).toEqual([false, true, []]);

    const srcHome = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const sHome = spySource(srcHome);
    const { view: vHome } = await openWork("#/", srcHome);
    expect(vHome.container.querySelector("[data-lina-mode=work]")).toBeTruthy();
    for (const sel of ["tabs", "tab-talk", "tab-status", "nav-running", "nav-status", "nav-settings", "retry", "screen-status", "nav-inbox", "nav-today", "nav-due", "nav-goals", "nav-done"]) expect(vHome.queryByTestId(sel), sel).toBeNull();
    expect([vHome.container.querySelector("[data-testid^=nav-agent-]"), vHome.container.querySelector("[data-testid^=nav-talk-]"), vHome.getByTestId("nav-todos") !== null, sHome.talks]).toEqual([null, null, true, []]);
    vHome.unmount();

    const snapStore = new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), {
      stored: { load: () => ({ app: "test", cursor: "s.1", owner: "o", routes: { items: { data: { items: [] } }, agents: { data: { agents: [] } }, settings: { data: {} } } }), save() {}, loadTalks: () => ({}), saveTalks() {}, mark: () => null, clear() {} },
      afterPaint: async () => {},
    });
    expect([Boolean(snapStore.get("items")), Boolean(snapStore.get("agents")), snapStore.get("settings")]).toEqual([true, true, undefined]);

    const modelStore = new Store(new SyntheticSource(), { afterPaint: async () => {} });
    await modelStore.refresh();
    const model = buildModel(modelStore.input(), nowSeconds());
    expect(pushHref(model, { kind: "ask", target: "T2", hash: "#/inbox", tag: "ask:T2:1" })).toBe("#/todos");
    expect(pushHref(model, { kind: "reply", target: "gone", hash: "#/items/gone", tag: "reply:gone:1" })).toBe("#/todos");
  });

  test("deep links resolve onto work home, cards open items, and panel reads item record without reports", async () => {
    for (const h of ["#/talk", "#/talk/ag-1", "#/status", "#/settings", "#/agents/ag-1", "#/reports/rep_1", "#/inbox", "#/today", "#/due", "#/goals", "#/done", "#/done?agent=ag-1", "#/running", "#/home"]) {
      const { view } = await openWork(h);
      expect([view.queryByTestId("tabs"), view.queryByTestId("screen-status"), view.queryByTestId("pick-agent"), view.getByTestId("screen-todos") !== null, parse(window.location.hash).name]).toEqual([null, null, null, true, "todos"]);
      view.unmount();
    }
    for (const h of ["#/cards/k-101", "#/group/k-101?agent=ag-1"]) {
      const { view } = await openWork(h);
      await waitFor(() => expect(view.container.querySelector("article.detail"), h).not.toBeNull());
      view.unmount();
    }

    const src = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    expect((await src.answer("T3", { text: "" })).ok).toBe(true);
    const spy = spySource(src);
    const { view } = await openWork("#/", src);
    const openRow = async (row: Element) => {
      const id = row.getAttribute("data-id");
      fireEvent.click(row.querySelector(".row-button")!);
      await waitFor(() => expect(spy.reads).toContain(`item:${id}`));
      expect(spy.reads.some((n) => n.startsWith("reports:"))).toBe(false);
      await waitFor(() => expect(view.getByTestId("todo-panel").querySelector("[data-testid=detail-loading]")).toBeNull());
      expect(view.getByTestId("todo-panel").querySelector("[data-testid=screen-goal], [data-testid=screen-item], [data-testid=screen-card]")).toBeTruthy();
      fireEvent.click(view.getByTestId("panel-close"));
      await waitFor(() => expect(view.queryByTestId("todo-panel")).toBeNull());
    };
    await openRow(view.getAllByTestId("goal-row")[0]);
    fireEvent.click(view.getByTestId("todo-finished-toggle"));
    await openRow(await waitFor(() => view.getAllByTestId("finished-row")[0]));
  });
});

test("a typed answer still waiting for its undo never goes out once someone else signed in", async () => {
  const core = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), answer = vi.spyOn(core, "answer");
  const question = core.scene.rows.find((row) => row.id === "T2")!;
  if (question.kind !== "todo") throw Error("missing question");
  Object.assign(question.todo, { options: [], recommend: "" });
  window.history.replaceState(null, "", "/app/#/items/T2");
  const restart = vi.fn(), view = render(<App store={new Store(signedIn(core))} restart={restart} />);
  const field = within(await view.findByTestId("decision-answer")).getByRole("textbox") as HTMLTextAreaElement;
  typeText(field, "비밀 답");
  fireEvent.submit(field.closest("form")!);
  expect(await view.findByRole("button", { name: W.undo })).toBeTruthy();
  localStorage.setItem(TOKEN_KEY, "token-b");
  await act(async () => { window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, oldValue: "token-a", newValue: "token-b" })); });
  fireEvent.input(await view.findByLabelText(W.appToken), { target: { value: "token-b" } });
  fireEvent.click(view.getByRole("button", { name: W.enter }));
  // Closing the page sends at once whatever still waits for its undo.
  await act(async () => { window.dispatchEvent(new Event("pagehide")); await settle(); });
  expect(answer).not.toHaveBeenCalled();
  expect(restart).toHaveBeenCalledTimes(1);
  expect(view.container.textContent).not.toContain("비밀 답");
});

test("the answer form refuses what the core does not take from this device and says why (lina#1770)", async () => {
  for (const [device, refused] of [["other", true], ["owner", false]] as const) {
    const core = new SyntheticSource({ now: nowSeconds(), layout: true, device }), answer = vi.spyOn(core, "answer");
    window.history.replaceState(null, "", "/app/#/items/l-waiting");
    const view = render(<App store={new Store(signedIn(core))} restart={vi.fn()} />), form = within(await view.findByTestId("decision-answer"));
    const approve = form.getByRole("button", { name: W.approvalApprove });
    expect(approve.getAttribute("aria-disabled")).toBe(refused ? "true" : null);
    expect(form.queryByTestId("refused-why")?.textContent).toBe(refused ? W.answerRefused.not_owner_device : undefined);
    fireEvent.click(approve);
    // Closing the page sends at once whatever still waits for its undo.
    await act(async () => { window.dispatchEvent(new Event("pagehide")); await settle(); });
    expect(answer).toHaveBeenCalledTimes(refused ? 0 : 1);
    cleanup();
  }
});

test("a refused text field stays in the tab order and names its reason (lina#1770)", async () => {
  const core = new SyntheticSource({ now: nowSeconds(), layout: true }), answer = vi.spyOn(core, "answer"), row = core.scene.rows.find((each) => each.id === "l-waiting")!;
  if (row.kind !== "todo") throw Error("missing approval");
  row.todo.options = [];
  window.history.replaceState(null, "", "/app/#/items/l-waiting");
  const view = render(<App store={new Store(signedIn(core))} restart={vi.fn()} />), field = within(await view.findByTestId("decision-answer")).getByRole("textbox") as HTMLInputElement;
  expect([field.disabled, field.readOnly, field.getAttribute("aria-disabled")]).toEqual([false, true, "true"]);
  expect(document.getElementById(field.getAttribute("aria-describedby")!)!.textContent).toBe(W.answerRefused.no_answer);
  typeText(field, "네");
  fireEvent.submit(field.closest("form")!);
  await act(async () => { window.dispatchEvent(new Event("pagehide")); await settle(); });
  expect(answer).not.toHaveBeenCalled();
});

test("the work-only build names the side to update too (lina#2047)", async () => {
  const { view } = await openWork("#/todos", new SyntheticSource({ now: Math.floor(Date.now() / 1000), core: "0.0.1-alpha.1.1" }));
  await waitFor(() => expect(view.getByTestId("version-notice").textContent).toBe("코어 업데이트 필요"));
});

describe("the work-only bell", () => {
  test("its notice rows stay text: the build has no chats to open them in", async () => {
    const { view } = await openWork("#/todos");
    fireEvent.click(view.getByTestId("bell"));
    await waitFor(() => expect(view.getAllByTestId("notice").length).toBeGreaterThan(0));
    expect(view.container.querySelector("[data-testid=notices] a")).toBeNull();
  });
});
