import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { OutgoingBadge, PushMessage, PushShowMessage, PushSubscriptionRequest, PushSubscriptionResult, Routes } from "../../client/src/api/client";
import { App } from "./app";
import { BOARD_BASE, noticesBefore } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import type { ReadResult, WriteResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { SYNTHETIC_PUSH_KEY, SyntheticPushManager, SyntheticSource } from "./data/synthetic-source";
import { foldReason } from "../../client/src/model/fold";
import { stampManifest, WORK_ONLY } from "./mode";
import { base64UrlBytes, browserPushHost, Outgoing, Push, subscriptionBody, type CloseMatch, type OpenRequest, type PushHost, type PushManagerLike } from "./push";
import { openApp, openGate, openProfile, settle, setWide, signedIn } from "./test/helpers";
import { shareSession } from "./pwa";
import { navigate } from "./router";
import { clock } from "../../client/src/time";
import { Actions } from "./ui/actions";
import { approvalOf } from "./fixtures/approvals";
import { REPORT_IDS } from "./fixtures/reports";
import { PUSH_LINE, PUSH_RECOMMEND, SEP, W } from "../../client/src/words";
import { en } from "../../client/src/words-en";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
  localStorage.removeItem(TOKEN_KEY);
  document.body.innerHTML = "";
});

function browser(options: { ios?: boolean; standalone?: boolean; permission?: NotificationPermission | null; answer?: NotificationPermission; manager?: PushManagerLike | null } = {}) {
  let permission = options.permission === undefined ? "default" : options.permission;
  const manager = options.manager === undefined ? new SyntheticPushManager() : options.manager;
  const asked: NotificationPermission[] = [];
  const closed: CloseMatch[] = [];
  const listeners = new Set<(open: OpenRequest) => void>();
  const host: PushHost = {
    ios: options.ios ?? false,
    standalone: () => options.standalone ?? false,
    permission: () => permission,
    async requestPermission() { permission = options.answer ?? "granted"; asked.push(permission); return permission; },
    manager: async () => manager,
    badge: null,
    close: (m) => closed.push(m),
    onOpen(l) { listeners.add(l); return () => listeners.delete(l); },
  };
  return { host, manager, asked, closed, open: (req: OpenRequest) => listeners.forEach((l) => l(req)) };
}

/** The real host over a browser with a service worker and, unless `badge` is false, an app icon that holds a number. */
function device(options: { badge?: boolean } = {}) {
  const icon = { number: 9 }, showNotification = vi.fn(async () => {}), raised = vi.fn(), manager = new SyntheticPushManager();
  const ready = Promise.resolve({ scope: "https://hub.example/app/", showNotification, active: null });
  const badging = { setAppBadge: async (count: number) => { icon.number = count; }, clearAppBadge: async () => { icon.number = 0; } };
  const navigator = { userAgent: "", platform: "", maxTouchPoints: 0, serviceWorker: { ready, addEventListener() {}, removeEventListener() {} }, ...(options.badge === false ? {} : badging) };
  const host = browserPushHost({ matchMedia: () => ({ matches: false }), navigator, Notification: Object.assign(raised, { permission: "granted" }), PushManager: class {} } as never, manager);
  return { host, manager, icon, ready, showNotification, raised };
}

async function open(source: SyntheticSource, host: PushHost, hash = "#/todos") {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: true, media: q, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(source), view = render(<App store={store} pushHost={host} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return Object.assign(view, { store });
}

/** Moves to the address and returns once the browser has told the app, which it does a moment later. */
const go = (hash: string) => act(async () => {
  const told = new Promise((done) => window.addEventListener("hashchange", done, { once: true }));
  window.location.hash = hash;
  await told;
});

const ALERTS = "#/settings/alerts";
const pushRow = (view: ReturnType<typeof render>) => within(view.getByTestId("setting-page")).getByTestId("push-row");
async function openPush(source: SyntheticSource, host: PushHost) {
  const view = await open(source, host, ALERTS);
  await waitFor(() => expect(pushRow(view)).toBeTruthy());
  return { view, row: () => pushRow(view), toggle: () => within(pushRow(view)).getByRole<HTMLButtonElement>("switch", { name: "알림 받기" }) };
}

/** Each row of the open notice list as one line: what happened, then the thing it happened to. */
const noticeLines = (view: { getByTestId(id: string): HTMLElement }) => within(view.getByTestId("notices")).queryAllByTestId("notice")
  .map((row) => ["notice-line", "notice-object"].flatMap((id) => within(row).queryByTestId(id)?.textContent ?? []).join(" · "));

describe("push notifications and bell notices", () => {
  test("a push key that could not be read claims neither on nor off, and the next start shows the true state", async () => {
    const source = new SyntheticSource(), dev = browser(), failed = { kind: "failed", offline: false, at: 1 } as const;
    vi.spyOn(source, "pushKey").mockResolvedValueOnce(failed).mockResolvedValueOnce(failed);
    const { view, row } = await openPush(source, dev.host), control = () => within(row()).getByTestId<HTMLButtonElement>("push-switch");
    await waitFor(() => expect(row().dataset.state).toBe("unknown"));
    expect([control().textContent, control().disabled, within(row()).getByTestId("push-line").textContent]).toEqual([W.pushRow, true, W.pushUnknown]);
    expect(row().querySelector("[role=switch], [role=checkbox], [aria-checked], [aria-pressed]")).toBeNull();
    view.unmount();
    const index = await open(new SyntheticSource(), dev.host, "#/settings");
    await waitFor(() => expect(index.getByTestId("index-alerts").textContent).toBe(`${W.bell}${W.pushRow} ${W.switchOff}`));
    index.unmount();
    const unread = await open(source, dev.host, "#/settings");
    await waitFor(() => expect(unread.getByTestId("index-alerts").textContent).toBe(`${W.bell}${W.pushUnknown}`));
    unread.unmount();
    const again = await openPush(new SyntheticSource(), dev.host);
    await waitFor(() => expect(again.row().dataset.state).toBe("ready"));
    expect([again.toggle().disabled, again.toggle().getAttribute("aria-checked")]).toEqual([false, "false"]);
  });

  test("nothing claims a state while the push key is still being read", async () => {
    const source = new SyntheticSource(), dev = browser(), key = await source.pushKey();
    let answer = () => {};
    vi.spyOn(source, "pushKey").mockReturnValue(new Promise((resolve) => { answer = () => resolve(key); }));
    const view = await open(source, dev.host, "#/settings"), line = () => view.getByTestId("index-alerts").textContent;
    await waitFor(() => expect(source.pushKey).toHaveBeenCalled());
    expect(line()).toBe(W.bell);
    fireEvent.click(within(view.getByTestId("index-alerts")).getByRole("link"));
    const page = await view.findByTestId("setting-page");
    expect([page.dataset.page, within(page).queryByTestId("push-switch"), page.querySelector("[role=switch]")]).toEqual(["alerts", null, null]);
    await act(async () => { answer(); });
    await waitFor(() => expect(within(page).getByRole("switch", { name: W.pushRow }).getAttribute("aria-checked")).toBe("false"));
  });

  test("push row states across platform/permission/core and toggle lifecycle + validation", async () => {
    const offOut = await openPush(new SyntheticSource({ pushOff: true }), browser().host);
    expect([offOut.row().dataset.state, within(offOut.row()).getByTestId("push-line").textContent]).toEqual(["off", "코어에서 꺼짐"]);
    expect([offOut.toggle().disabled, offOut.toggle().getAttribute("aria-checked")]).toEqual([true, "false"]);
    offOut.view.unmount();
    const iosSrc = new SyntheticSource();
    const pushKey = vi.spyOn(iosSrc, "pushKey");
    const iosOut = await openPush(iosSrc, browser({ ios: true, standalone: false }).host);
    expect([iosOut.row().dataset.state, within(iosOut.row()).getByTestId("push-line").textContent]).toEqual(["home", "홈 화면에 추가 안 됨"]);
    expect(iosOut.toggle().disabled).toBe(true);
    fireEvent.click(iosOut.toggle());
    expect(pushKey).not.toHaveBeenCalled();
    iosOut.view.unmount();

    for (const dev of [browser({ ios: true, standalone: true }), browser()]) {
      const { view, row, toggle } = await openPush(new SyntheticSource(), dev.host);
      await waitFor(() => expect(row().dataset.state).toBe("ready"));
      expect([toggle().disabled, toggle().getAttribute("aria-checked")]).toEqual([false, "false"]);
      expect(within(row()).queryByTestId("push-line")).toBeNull();
      expect(dev.asked).toEqual([]);
      view.unmount();
    }
    for (const [dev, state, line] of [
      [browser({ manager: null }), "unsupported", "이 브라우저는 받을 수 없음"],
      [browser({ permission: null }), "unsupported", "이 브라우저는 받을 수 없음"],
      [browser({ permission: "denied" }), "blocked", "알림 차단됨 · 기기나 브라우저 설정에서 허용 필요"],
    ] as const) {
      const { view, row, toggle } = await openPush(new SyntheticSource(), dev.host);
      await waitFor(() => expect(row().dataset.state).toBe(state));
      expect(within(row()).getByTestId("push-line").textContent).toBe(line);
      expect(toggle().disabled).toBe(true);
      view.unmount();
    }

    const source = new SyntheticSource();
    const dev = browser();
    const subSpy = vi.spyOn(dev.manager as SyntheticPushManager, "subscribe");
    const { view: vSub, row } = await openPush(source, dev.host);
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    expect(dev.asked).toEqual(["granted"]);
    expect(subSpy).toHaveBeenCalledWith({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const held = await dev.manager!.getSubscription();
    expect([...source.push.subscriptions.keys()]).toEqual([held!.endpoint]);
    expect(within(row()).getByRole("switch").getAttribute("aria-checked")).toBe("true");
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    expect(source.push.subscriptions.size).toBe(0);
    expect(await dev.manager!.getSubscription()).toBeNull();
    vSub.unmount();

    const deniedSrc = new SyntheticSource();
    const denied = browser({ answer: "denied" });
    const dOut = await openPush(deniedSrc, denied.host);
    await waitFor(() => expect(dOut.row().dataset.state).toBe("ready"));
    fireEvent.click(within(dOut.row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(dOut.row().dataset.state).toBe("blocked"));
    expect(deniedSrc.push.subscriptions.size).toBe(0);
    expect(await denied.manager!.getSubscription()).toBeNull();
    dOut.view.unmount();

    const rotSrc = new SyntheticSource();
    const rotDev = browser({ permission: "granted" });
    const first = await rotDev.manager!.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    rotSrc.push.subscriptions.set(first.endpoint, subscriptionBody(first)!);
    (rotDev.manager as SyntheticPushManager).rotate();
    const changed = await rotDev.manager!.getSubscription();
    const rOut = await openPush(rotSrc, rotDev.host);
    await waitFor(() => expect(rOut.row().dataset.state).toBe("on"));
    expect(rotSrc.push.subscriptions.has(changed!.endpoint)).toBe(true);
    expect(changed!.endpoint).not.toBe(first.endpoint);
    expect(rotDev.asked).toEqual([]);
    rOut.view.unmount();

    class Refusing extends SyntheticSource {
      override async savePushSubscription(): Promise<WriteResult<PushSubscriptionResult>> { return { ok: false, status: 429, detail: "too many writes" }; }
    }
    const refDev = browser();
    const refOut = await openPush(new Refusing(), refDev.host);
    await waitFor(() => expect(refOut.row().dataset.state).toBe("ready"));
    fireEvent.click(within(refOut.row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(within(refOut.row()).getByTestId("push-error").textContent).toBe("켜지 못함"));
    expect(refOut.row().dataset.state).toBe("ready");
    expect(await refDev.manager!.getSubscription()).toBeNull();
    refOut.view.unmount();

    const badBody: PushSubscriptionRequest = { endpoint: "https://push.example.com/x", keys: { p256dh: `B${"A".repeat(86)}`, auth: "A".repeat(22) } };
    expect(await new SyntheticSource().savePushSubscription(badBody)).toMatchObject({ ok: false, status: 400 });
    expect(await new SyntheticSource({ pushOff: true }).savePushSubscription({ ...badBody, endpoint: "https://fcm.googleapis.com/fcm/send/x" })).toMatchObject({ ok: false, status: 503 });
  });

  test("answering closes notification and notification clicks route to owning chat", async () => {
    const source = new SyntheticSource();
    const closed: CloseMatch[] = [];
    const actions = new Actions(new Store(source), () => {}, globalThis, (m) => closed.push(m));
    actions.answer("d1", { kind: "item", id: "T2" }, { text: "네" });
    expect(closed).toEqual([]);
    actions.endToast();
    await waitFor(() => expect(closed).toEqual([{ tags: ["blocked:T2"], prefixes: ["ask:T2:", "question:T2:"] }]));
    actions.answer("d2", { kind: "card", id: "k-102-ask" }, { text: "네" });
    actions.endToast();
    await waitFor(() => expect(closed).toEqual([{ tags: ["blocked:T2"], prefixes: ["ask:T2:", "question:T2:"] }, { tags: ["blocked:k-102-ask"], prefixes: ["ask:k-102-ask:", "question:k-102-ask:"] }]));

    const dev = browser();
    const src2 = new SyntheticSource();
    await open(src2, dev.host);
    const chatOf = (id: string) => { const r = src2.scene.rows.find((e) => e.id === id)!; return `#/talk/${r.kind === "todo" ? r.agent : (r.doer ?? r.agent)}?card=${id}`; };
    // The worker hands over the address of the item's card (lina#33); an item nobody holds opens the front chat.
    for (const [req, hash] of [
      [{ kind: "ask", target: "T2", hash: "#/talk?card=T2", tag: "ask:T2:1" }, chatOf("T2")],
      [{ kind: "reply", target: "T11", hash: "#/talk?card=T11", tag: "reply:T11:n1" }, chatOf("T11")],
      [{ kind: "reply", target: "G2", hash: "#/talk?card=G2", tag: "reply:G2:n1" }, chatOf("G2")],
      [{ kind: "blocked", target: "k-101", hash: "#/talk?card=k-101", tag: "blocked:k-101" }, chatOf("k-101")],
      [{ kind: "question", target: "k-102-ask", hash: "#/talk?card=k-102-ask", tag: "question:k-102-ask:7" }, chatOf("k-102-ask")],
      [{ kind: "ask", target: "gone", hash: "#/talk?card=gone", tag: "ask:gone:1" }, "#/talk"],
    ] as const) {
      await act(async () => dev.open(req));
      await waitFor(() => expect(window.location.hash).toBe(hash));
    }
  });

  test("a new unread notice in an open page with push on raises no notification from the page (lina#177)", async () => {
    vi.stubEnv("PROD", true);
    const { host, manager, ready, showNotification, raised } = device(), source = new SyntheticSource();
    await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const { view, row } = await openPush(source, host);
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    const id = "6f1d2c3a-0000-4000-8000-0000000000c1";
    source.noticeArrives({ id, agent: "a-1", kind: "word", sentence: "회의록 요약을 목표에 붙였어요.", data: null, item_id: "G1", at: Math.floor(Date.now() / 1000) });
    await act(async () => { await view.store.refresh(); });
    await act(async () => { await ready; });
    expect(view.store.get("notices")?.notices[0]).toMatchObject({ id, read: false });
    expect(showNotification).not.toHaveBeenCalled();
    expect(raised).not.toHaveBeenCalled();
  });

  test("the app icon holds the number of open now items, loses it at zero, and is left alone where unsupported (lina#177)", async () => {
    const source = new SyntheticSource(), { host, icon } = device();
    source.outgoing.now = 2;
    const view = await open(source, host);
    await waitFor(() => expect(icon.number).toBe(2));
    source.outgoing.now = 0;
    act(() => source.noticeArrives({ id: "6f1d2c3a-0000-4000-8000-0000000000c2", agent: "a-1", kind: "word", sentence: "끝났어요.", data: null, item_id: "G1", at: Math.floor(Date.now() / 1000) }));
    await waitFor(() => expect(icon.number).toBe(0));
    view.unmount();

    const plain = new SyntheticSource(), asked = vi.spyOn(plain, "outgoingBadge"), without = device({ badge: false });
    const bare = await open(plain, without.host);
    await act(async () => { await bare.store.refresh(); });
    expect(asked).not.toHaveBeenCalled();
    expect(without.icon.number).toBe(9);
  });

  test("the app icon's number is read again when the core sends and on a resync, and is cleared on the token screen (lina#177)", async () => {
    const source = new SyntheticSource(), { host, icon } = device();
    source.outgoing.now = 2;
    const view = await open(source, host);
    await waitFor(() => expect([icon.number, source.stream.at(-1)?.open]).toEqual([2, true]));
    // Everything is read before each step, so only the count is new and no data change can stand in for the step.
    await act(async () => { await view.store.refresh(); });
    source.outgoingDispatched(3);
    await waitFor(() => expect(icon.number).toBe(3));
    await act(async () => { await view.store.refresh(); });
    source.outgoing.now = 5;
    source.resyncStreams();
    await waitFor(() => expect(icon.number).toBe(5));
    view.unmount();

    const signedOut = device(), http = new HttpSource("web", { fetch: async () => new Response("{}", { status: 401 }), token: () => null });
    render(<App store={new Store(http)} pushHost={signedOut.host} />);
    await waitFor(() => expect(signedOut.icon.number).toBe(0));
  });

  test("a count read under way gives way to a later change and to signing out; a seen call reads the count (lina#177)", async () => {
    const source = new SyntheticSource(), { host, icon } = device(), answers: ((count: number) => void)[] = [];
    vi.spyOn(source, "outgoingBadge").mockImplementation(() => new Promise<ReadResult<OutgoingBadge>>((resolve) => answers.push((count) => resolve({ kind: "data", data: { count }, at: 0 }))));
    const outgoing = new Outgoing(source, host), first = outgoing.update();
    void outgoing.update();
    expect(answers).toHaveLength(1);
    answers[0](1);
    await vi.waitFor(() => expect(answers).toHaveLength(2));
    answers[1](3);
    await first;
    expect(icon.number).toBe(3);

    const late = outgoing.update();
    outgoing.clear();
    answers[2](3);
    await late;
    expect(icon.number).toBe(0);

    outgoing.opened({ item_kind: "report", item_id: REPORT_IDS.long });
    await vi.waitFor(() => expect(answers).toHaveLength(4));
    answers[3](1);
    await vi.waitFor(() => expect(icon.number).toBe(1));
  });

  test("the icon's number belongs to the sign-in it was read under: a page whose token was replaced neither sets nor clears the next person's", async () => {
    const answers: ((count: number) => void)[] = [];
    const fetch = () => new Promise<Response>((resolve) => answers.push((count) => resolve(new Response(JSON.stringify({ count }), { headers: { "Content-Type": "application/json" } }))));
    try {
      writeToken("token-a");
      const source = new HttpSource("web", { fetch }), { host, icon } = device(), outgoing = new Outgoing(source, host);
      source.signInAs("token-a");
      const own = outgoing.update();
      answers[0](3);
      await own;
      expect(icon.number).toBe(3);

      const late = outgoing.update();
      writeToken("token-b");
      icon.number = 7;
      answers[1](4);
      await late;
      expect(icon.number).toBe(7);
      outgoing.clear();
      expect(icon.number).toBe(7);

      window.localStorage.clear();
      outgoing.clear();
      expect(icon.number).toBe(0);
    } finally { window.localStorage.clear(); }
  });

  test("opening a report or a listed card in the to-do list's chat marks it seen once; what the core marks itself is not sent (lina#177)", async () => {
    const source = new SyntheticSource({ reports: true }), todo = source.scene.rows.find((row) => row.id === "T2")!;
    const report = { item_kind: "report", item_id: REPORT_IDS.long };
    const view = await open(source, browser().host, `#/reports/${REPORT_IDS.long}`);
    await view.findByTestId("report-lead");
    await act(async () => { await view.store.refresh(); });
    expect(source.outgoing.seen).toEqual([report]);
    await go(`#/todos?chat=${todo.agent}&card=T2`);
    await waitFor(() => expect(source.outgoing.seen).toEqual([report, { item_kind: "todo", item_id: "T2" }]));
    // The core drops the rows of an item whose detail it serves.
    await go("#/items/T11");
    await waitFor(() => expect(view.store.status("item", "T11")).toBe("ok"));
    await go(`#/reports/${REPORT_IDS.long}`);
    await waitFor(() => expect(source.outgoing.seen).toEqual([report, { item_kind: "todo", item_id: "T2" }, report]));
  });

  test("expanding a to-do in the list, a goal's card in its chat and a report beside a chat are marked seen (lina#177)", async () => {
    const source = new SyntheticSource({ reports: true }), goal = source.scene.rows.find((row) => row.id === "G1")!;
    const view = await open(source, browser().host);
    const row = view.getAllByTestId("todo-row").find((each) => each.dataset.id === "T2")!;
    fireEvent.click(row.querySelector<HTMLElement>(".todo-decision")!);
    expect(view.getByTestId("todo-open")).toBeTruthy();
    await waitFor(() => expect(source.outgoing.seen).toEqual([{ item_kind: "todo", item_id: "T2" }]));
    await go(`#/todos?chat=${goal.agent}&card=G1`);
    await waitFor(() => expect(source.outgoing.seen).toContainEqual({ item_kind: "goal", item_id: "G1" }));
    await go(`#/talk/${goal.agent}/reports/${REPORT_IDS.long}`);
    await waitFor(() => expect(source.outgoing.seen).toContainEqual({ item_kind: "report", item_id: REPORT_IDS.long }));
  });

  test("an item opened again is read again, which is what drops its rows in the core (lina#177)", async () => {
    const source = new SyntheticSource(), view = await open(source, browser().host, "#/items/T2");
    await waitFor(() => expect(view.store.status("item", "T2")).toBe("ok"));
    await go("#/todos");
    await act(async () => { await view.store.refresh(); });
    const read = vi.spyOn(source, "read");
    await go("#/items/T2");
    await waitFor(() => expect(read).toHaveBeenCalledWith("item", "T2"));
  });

  test("an item asked again behind another screen is not read by id, which would mark it seen, until it is opened (lina#177)", async () => {
    class Asking extends SyntheticSource {
      askAgain(id: string, title: string) { this.scene.rows.find((row) => row.id === id)!.title = title; this.changed({ source: "goals", kind: "todo", id }); }
    }
    const source = new Asking(), view = await open(source, browser().host, "#/items/T2");
    await waitFor(() => expect(view.store.status("item", "T2")).toBe("ok"));
    await go("#/todos");
    // A card outside the lists asks the store to keep its item, which every refresh then brings up to date.
    view.store.ensure([["item", "T2"]]);
    await waitFor(() => expect(source.stream.at(-1)?.open).toBe(true));
    const read = vi.spyOn(source, "read");
    act(() => source.askAgain("T2", "다시 묻는 말"));
    await waitFor(() => expect(view.store.get("item", "T2")?.title).toBe("다시 묻는 말"));
    await act(async () => { await view.store.refresh(); });
    expect(read).toHaveBeenCalledWith("items", undefined);
    expect(read).not.toHaveBeenCalledWith("item", "T2");
    await go("#/items/T2");
    await waitFor(() => expect(read).toHaveBeenCalledWith("item", "T2"));
  });

  test("a report that fails to load is marked seen only once it is shown (lina#177)", async () => {
    const source = new SyntheticSource({ reports: true }), read = source.read.bind(source);
    let failing = true;
    source.read = ((name, id) => (failing && name === "report" ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : read(name, id))) as typeof source.read;
    const view = await open(source, browser().host, `#/reports/${REPORT_IDS.long}`);
    await waitFor(() => expect(view.store.status("report", REPORT_IDS.long)).toBe("failed"));
    await act(async () => { await view.store.refresh(); });
    expect(source.outgoing.seen).toEqual([]);
    failing = false;
    await act(async () => { await view.store.refresh(); });
    expect(await view.findByTestId("report-lead")).toBeTruthy();
    await waitFor(() => expect(source.outgoing.seen).toEqual([{ item_kind: "report", item_id: REPORT_IDS.long }]));
  });

  test("a refused seen call is logged, leaves the report on the screen, and goes again at the next change while it is open (lina#177)", async () => {
    const source = new SyntheticSource({ reports: true }), warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const mark = vi.spyOn(source, "markOutgoingSeen").mockResolvedValue({ ok: false, status: 500, detail: "store" });
    const view = await open(source, browser().host, `#/reports/${REPORT_IDS.long}`);
    await waitFor(() => expect(warn).toHaveBeenCalled());
    expect(await view.findByTestId("report-lead")).toBeTruthy();
    mark.mockRestore();
    const arrives = async (id: string) => {
      source.noticeArrives({ id, agent: "a-1", kind: "word", sentence: "끝났어요.", data: null, item_id: "G1", at: Math.floor(Date.now() / 1000) });
      await act(async () => { await view.store.refresh(); });
    };
    await arrives("6f1d2c3a-0000-4000-8000-0000000000c3");
    const report = { item_kind: "report", item_id: REPORT_IDS.long };
    await waitFor(() => expect(source.outgoing.seen).toEqual([report]));
    await arrives("6f1d2c3a-0000-4000-8000-0000000000c4");
    expect(source.outgoing.seen).toEqual([report]);
  });

  test("a seen call refused after the person has left the item is not sent again, or it would drop a newer row (lina#177)", async () => {
    const source = new SyntheticSource(), warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    let refuse = () => {};
    const mark = vi.spyOn(source, "markOutgoingSeen").mockImplementation(() => new Promise((resolve) => { refuse = () => resolve({ ok: false, status: 500, detail: "store" }); }));
    const outgoing = new Outgoing(source, device().host), leave = outgoing.opened({ item_kind: "todo", item_id: "T2" });
    leave();
    refuse();
    await vi.waitFor(() => expect(warn).toHaveBeenCalled());
    await outgoing.update();
    expect(mark).toHaveBeenCalledTimes(1);
  });

  test("bell notices list, live arrival, pagination, retry, mark-read and sentence update", async () => {
    const word = (id: string, sentence: string, at: number) => ({ id, agent: "a-1", kind: "word" as const, sentence, data: null, item_id: "G1", at });
    const many = (n: number, now: number) => Array.from({ length: n }, (_, i) => ({ ...word(`6f1d2c3a-0000-4000-8000-${String(n - i).padStart(12, "0")}`, `기록 ${n - i}`, now - i), read: false }));
    const atEnd = (el: HTMLElement) => {
      let top = 0;
      Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => 2000 });
      Object.defineProperty(el, "clientHeight", { configurable: true, get: () => 400 });
      Object.defineProperty(el, "scrollTop", { configurable: true, get: () => top, set: (v: number) => (top = v) });
      el.scrollTop = 1600;
      fireEvent.scroll(el);
    };

    const s1 = new SyntheticSource();
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: true, media: q, addEventListener() {}, removeEventListener() {} }));
    window.history.replaceState(null, "", "/app/#/todos");
    const dev1 = browser();
    const v1 = render(<App store={new Store(s1)} pushHost={dev1.host} />);
    await waitFor(() => expect(v1.getByTestId("bell-dot")).toBeTruthy());
    fireEvent.click(v1.getByTestId("nav-settings"));
    fireEvent.click(within(openProfile(v1)).getByTestId("bell"));
    const lines1 = () => noticeLines(v1);
    await waitFor(() => expect(lines1()).toEqual(["릴리스 노트 초안을 문서 폴더에 올렸어요.", "비밀 정보 추가 · 결제 테스트 키", "솔방울에서 탐색 툴이 실패하기 시작했어요."]));
    await waitFor(() => expect(v1.queryByTestId("bell-dot")).toBeNull());
    const at = Math.floor(Date.now() / 1000);
    act(() => s1.noticeArrives(word("6f1d2c3a-0000-4000-8000-000000000009", "회의록 요약을 목표에 붙였어요.", at)));
    await waitFor(() => expect(lines1()[0]).toBe("회의록 요약을 목표에 붙였어요."));
    expect(v1.getAllByTestId("notice")[0].textContent).toBe(`회의록 요약을 목표에 붙였어요.${s1.scene.rows.find((r) => r.id === "G1")!.title} · ${clock(at)}`);
    expect(v1.getAllByTestId("notice")[0].querySelector(".notice-dot")?.classList.contains("is-unread")).toBe(true);
    const laterRead = vi.spyOn(s1, "markNoticesRead");
    await waitFor(() => expect(v1.getByTestId("bell-dot")).toBeTruthy());
    expect(laterRead).not.toHaveBeenCalled();
    fireEvent.click(v1.getByTestId("close-notices"));
    fireEvent.click(v1.getByTestId("bell"));
    await waitFor(() => expect(v1.queryByTestId("bell-dot")).toBeNull());
    expect(laterRead).toHaveBeenCalledTimes(1);
    v1.unmount();

    const sFail = new SyntheticSource();
    const rFail = sFail.read.bind(sFail);
    let failing = true;
    sFail.read = ((n, id) => (failing && n === "notices" ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : rFail(n, id))) as typeof sFail.read;
    const vFail = render(<App store={new Store(sFail)} pushHost={browser().host} />);
    await waitFor(() => expect(vFail.getByTestId("read-again")).toBeTruthy());
    expect(vFail.queryByTestId("bell-dot")).toBeNull();
    failing = false;
    fireEvent.click(vFail.getByTestId("read-again"));
    await waitFor(() => expect(vFail.getByTestId("bell-dot")).toBeTruthy());
    expect(vFail.queryByTestId("read-again")).toBeNull();
    vFail.unmount();

    const sMany = new SyntheticSource();
    const now = sMany.scene.notices[0].at;
    sMany.scene.notices.splice(0, sMany.scene.notices.length, ...many(150, now));
    sMany.scene.notices.at(-1)!.sentence = "";
    sMany.scene.notices.at(-1)!.kind = "secret_write";
    sMany.scene.notices.at(-1)!.data = { action: "add", title: "결제 키", vault: "작업" };
    const oldestId = sMany.scene.notices.at(-1)!.id;
    const newestId = sMany.scene.notices[0].id;
    const through = vi.spyOn(sMany, "markNoticesRead");
    const one = vi.spyOn(sMany, "markNoticeRead");
    const devPush = browser();
    const vMany = await open(sMany, devPush.host);
    fireEvent.click(vMany.getByTestId("nav-settings"));
    fireEvent.click(within(openProfile(vMany)).getByTestId("bell"));
    expect(within(vMany.getByTestId("notices")).queryByTestId("push-row")).toBeNull();
    const linesM = () => noticeLines(vMany);
    await waitFor(() => expect(linesM()).toHaveLength(100));
    expect(linesM()[0]).toBe("기록 150");
    expect(linesM()).not.toContain("기록 1");
    await waitFor(() => expect(vMany.queryByTestId("bell-dot")).toBeNull());
    expect(one).not.toHaveBeenCalled();
    expect(through.mock.calls.map((call) => call[0])).toEqual([newestId]);
    expect(sMany.scene.notices.every((notice) => notice.read)).toBe(true);
    atEnd(vMany.getByTestId("notices"));
    await waitFor(() => expect(linesM()).toHaveLength(150));
    expect(linesM().at(-1)).toBe("비밀 정보 추가 · 결제 키");
    fireEvent.click(vMany.getByTestId("close-notices"));
    expect(vMany.queryByTestId("notices")).toBeNull();
    fireEvent.click(vMany.getByTestId("bell"));
    await waitFor(() => expect(linesM()).toHaveLength(100));
    expect(through).toHaveBeenCalledTimes(2);
    atEnd(vMany.getByTestId("notices"));
    await waitFor(() => expect(linesM()).toHaveLength(150));
    expect(linesM().at(-1)).toBe("비밀 정보 추가 · 결제 키");
    act(() => sMany.noticeSentence(oldestId, "결제 키를 보관함에 넣었어요."));
    await waitFor(() => expect(linesM().at(-1)).toBe("결제 키를 보관함에 넣었어요."));

    act(() => { window.location.hash = ALERTS; });
    await waitFor(() => expect(pushRow(vMany).dataset.state).toBe("ready"));
    fireEvent.click(within(pushRow(vMany)).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(pushRow(vMany).dataset.state).toBe("on"));
    act(() => sMany.noticeArrives({ id: "6f1d2c3a-0000-4000-8000-00000000000b", agent: "a-2", kind: "secret_write", sentence: "", data: { action: "change", title: "배포 토큰", vault: "작업" }, item_id: "G2", at: Math.floor(Date.now() / 1000) }));
    fireEvent.click(vMany.getByTestId("nav-settings"));
    fireEvent.click(within(openProfile(vMany)).getByTestId("bell"));
    await waitFor(() => expect(linesM()[0]).toBe("비밀 정보 변경 · 배포 토큰"));
  });

  const openList = async (source: SyntheticSource) => {
    const view = await openApp("#/me", { source });
    fireEvent.click(await within(openProfile(view)).findByTestId("bell"));
    return view;
  };
  const arrival = (id: string) => ({ id: `6f1d2c3a-0000-4000-8000-0000000000${id}`, agent: "ag-1", kind: "word" as const, sentence: `새 소식 ${id}`, data: null, item_id: null, at: Math.floor(Date.now() / 1000) + 1 });

  test("a list whose read has not ended or failed never reads as empty, and marks the notices once they are read", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source), gate = openGate();
    let answer: "hold" | "fail" | "pass" = "hold";
    source.read = (async (name, id) => {
      if (name !== "notices" || answer === "pass") return read(name, id);
      if (answer === "hold") await gate.promise;
      return { kind: "failed", offline: false, at: 0 };
    }) as typeof source.read;
    const marked = vi.spyOn(source, "markNoticesRead");
    setWide();
    window.history.replaceState(null, "", "/app/#/me");
    const view = render(<App store={new Store(source)} pushHost={browser().host} />);
    fireEvent.click(await view.findByTestId("person"));
    fireEvent.click(view.getByTestId("bell"));
    expect(view.getByTestId("notices-wait").textContent).toBe(W.loading);
    answer = "fail";
    gate.open();
    expect((await view.findByTestId("notices-failed")).textContent).toContain(W.readFailed());
    expect(view.queryByTestId("notice-none")).toBeNull();
    expect(marked).not.toHaveBeenCalled();
    answer = "pass";
    fireEvent.click(view.getByTestId("notices-retry"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(3));
    expect(view.queryByTestId("notices-failed")).toBeNull();
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
  });

  test("the agent's name leads a notice sent in parts and follows a finished sentence", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openList(source);
    await waitFor(() => expect(noticeLines(view)).toHaveLength(3));
    const title = (id: string) => source.scene.rows.find((r) => r.id === id)!.title;
    const rows = view.getAllByTestId("notice").map((row) => [within(row).queryByTestId("notice-agent")?.textContent, within(row).getByTestId("notice-context").textContent]);
    expect(rows).toEqual([
      [undefined, `Pesk · ${title("G1")}`],
      ["Mirel", title("G2")],
      [undefined, "Quenna · 기기 · 솔방울"],
    ]);
  });

  test("the unread tab holds what was unread at opening and what came since; mark all is offered only while a notice is left to mark", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openList(source);
    const tab = (which: "all" | "unread") => view.getByTestId(`notice-tab-${which}`);
    await waitFor(() => expect(source.scene.notices.every((n) => n.read)).toBe(true));
    expect([tab("all").textContent, tab("unread").textContent]).toEqual([`${W.noticesAll}3`, `${W.noticesUnread}2`]);
    expect(view.queryByTestId("notices-mark-all")).toBeNull();
    act(() => source.noticeArrives(arrival("c1")));
    await waitFor(() => expect(tab("unread").textContent).toBe(`${W.noticesUnread}3`));
    fireEvent.click(tab("unread"));
    expect(noticeLines(view)).toEqual(["새 소식 c1", "릴리스 노트 초안을 문서 폴더에 올렸어요.", "비밀 정보 추가 · 결제 테스트 키"]);
    const refused = vi.spyOn(source, "markNoticesRead").mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    fireEvent.click(view.getByTestId("notices-mark-all"));
    expect((await view.findByTestId("write-error")).textContent).toBe(W.saveFailed);
    expect(noticeLines(view)).toHaveLength(3);
    fireEvent.click(view.getByTestId("notices-mark-all"));
    await waitFor(() => expect(view.queryByTestId("notices-mark-all")).toBeNull());
    expect(refused).toHaveBeenCalledTimes(2);
    expect(source.scene.notices.every((n) => n.read)).toBe(true);
    expect(view.queryByTestId("write-error")).toBeNull();
    expect([tab("unread").textContent, view.getByTestId("notice-none").textContent]).toEqual([`${W.noticesUnread}0`, W.empty]);
  });

  test("a paged list shows no total until its end is read, and an older page that failed can be read again", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source), now = Math.floor(Date.now() / 1000);
    source.scene.notices.splice(0, source.scene.notices.length, ...Array.from({ length: 120 }, (_, i) => ({ ...arrival("00"), id: `6f1d2c3a-0000-4000-8000-${String(200 - i).padStart(12, "0")}`, at: now - i, read: true })));
    let failing = true;
    source.read = ((name, id) => (failing && name === "notices" && id ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : read(name, id))) as typeof source.read;
    const view = await openList(source), all = () => view.getByTestId("notice-tab-all").textContent;
    await waitFor(() => expect(noticeLines(view)).toHaveLength(100));
    expect(all()).toBe(W.noticesAll);
    fireEvent.scroll(view.getByTestId("notices"));
    const again = await view.findByTestId("notices-older-retry");
    failing = false;
    fireEvent.click(again);
    await waitFor(() => expect(noticeLines(view)).toHaveLength(120));
    expect(all()).toBe(`${W.noticesAll}120`);
    expect(view.queryByTestId("notices-older-retry")).toBeNull();
  });

  /** `length` notices, the newest `readFirst` of them read; a page holds 100. */
  const longList = (readFirst = 0, length = 150) => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), now = Math.floor(Date.now() / 1000);
    source.scene.notices.splice(0, source.scene.notices.length, ...Array.from({ length }, (_, i) => ({ ...arrival("00"), id: `6f1d2c3a-0000-4000-8000-${String(900 - i).padStart(12, "0")}`, at: now - i, read: i < readFirst })));
    return source;
  };

  for (const [name, readFirst, unread] of [["150 unread", 0, 150], ["50 unread, all on the older page", 100, 50]] as const) {
    test(`${name}: the unread tab holds and counts every one before and after the list's end is read`, async () => {
      const source = longList(readFirst), view = await openList(source), tab = () => view.getByTestId("notice-tab-unread");
      await waitFor(() => expect(noticeLines(view)).toHaveLength(100));
      fireEvent.scroll(view.getByTestId("notices"));
      await waitFor(() => expect(noticeLines(view)).toHaveLength(150));
      await waitFor(() => expect(source.scene.notices.every((n) => n.read)).toBe(true));
      expect(tab().textContent).toBe(`${W.noticesUnread}${unread}`);
      fireEvent.click(tab());
      expect(noticeLines(view)).toHaveLength(unread);
      expect(view.getAllByTestId("notice").every((row) => row.classList.contains("is-unread"))).toBe(true);
      fireEvent.click(view.getByTestId("close-notices"));
      source.scene.notices.forEach((n, i) => { n.read = i < readFirst; });
      await act(async () => view.store.refresh());
      fireEvent.click(view.getByTestId("bell"));
      fireEvent.click(tab());
      await waitFor(() => expect([noticeLines(view).length, tab().textContent]).toEqual([unread, `${W.noticesUnread}${unread}`]));
    });
  }

  test("an older page that fails is said in both tabs, the unread tab claims no end or count, and nothing is marked until it is read", async () => {
    const source = longList(100), read = source.read.bind(source), marked = vi.spyOn(source, "markNoticesRead");
    let failing = true;
    source.read = ((name, id) => (failing && name === "notices" && id ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : read(name, id))) as typeof source.read;
    const view = await openList(source), tab = () => view.getByTestId("notice-tab-unread");
    await view.findByTestId("notices-older-retry");
    fireEvent.click(tab());
    expect(view.getByTestId("notices-older-retry")).toBeTruthy();
    expect([tab().textContent, view.queryByTestId("notice-none")]).toEqual([W.noticesUnread, null]);
    expect(marked).not.toHaveBeenCalled();
    failing = false;
    fireEvent.click(view.getByTestId("notices-older-retry"));
    await waitFor(() => expect(tab().textContent).toBe(`${W.noticesUnread}50`));
    expect(noticeLines(view)).toHaveLength(50);
    await waitFor(() => expect(view.queryByTestId("notices-older-retry")).toBeNull());
    await waitFor(() => expect(source.scene.notices.every((n) => n.read)).toBe(true));
    expect(noticeLines(view)).toHaveLength(50);
  });

  /** Holds the reads of older pages until the gate opens; one that set out while `failing` fails. */
  const olderPages = (source: SyntheticSource) => {
    const read = source.read.bind(source), older = { failing: false, reads: 0, gate: null as ReturnType<typeof openGate> | null };
    source.read = (async (name, id) => {
      if (name !== "notices" || !id) return read(name, id);
      const fails = older.failing;
      older.reads += 1;
      await older.gate?.promise;
      return fails ? { kind: "failed", offline: false, at: 0 } : read(name, id);
    }) as typeof source.read;
    return older;
  };
  const unreadTab = (view: { getByTestId(id: string): HTMLElement }) => view.getByTestId("notice-tab-unread");
  const reopen = (view: { getByTestId(id: string): HTMLElement }) => { fireEvent.click(view.getByTestId("close-notices")); fireEvent.click(view.getByTestId("bell")); };

  test("after a failed older page, a scroll to the list's end goes on with the marking as the retry does", async () => {
    const source = longList(), older = olderPages(source);
    older.failing = true;
    const view = await openList(source);
    fireEvent.click(unreadTab(view));
    await view.findByTestId("notices-older-retry");
    older.failing = false;
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}150`));
    expect(within(view.getByTestId("notices")).queryByText(W.loading)).toBeNull();
    expect(view.queryByTestId("notices-older-retry")).toBeNull();
    await waitFor(() => expect(source.scene.notices.every((n) => n.read)).toBe(true));
  });

  test("a list opened again while older pages are read joins the marking that is going", async () => {
    const source = longList(0, 350), older = olderPages(source), marked = vi.spyOn(source, "markNoticesRead");
    older.gate = openGate();
    const view = await openList(source);
    await waitFor(() => expect(older.reads).toBe(1));
    reopen(view);
    older.gate.open();
    await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}350`));
    await act(async () => view.store.refresh());
    expect([unreadTab(view).textContent, marked.mock.calls.length]).toEqual([`${W.noticesUnread}350`, 1]);
  });

  test("a retry pressed twice reads on once and marks once", async () => {
    const source = longList(0, 350), older = olderPages(source), marked = vi.spyOn(source, "markNoticesRead");
    older.failing = true;
    const view = await openList(source), retry = await view.findByTestId("notices-older-retry");
    older.failing = false;
    older.reads = 0;
    fireEvent.click(retry);
    fireEvent.click(retry);
    await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}350`));
    await act(async () => view.store.refresh());
    expect([older.reads, marked.mock.calls.length]).toEqual([3, 1]);
  });

  test("another device marks the notices while older pages are read: the unread tab shows no count and stops loading", async () => {
    const source = longList(), older = olderPages(source), marked = vi.spyOn(source, "markNoticesRead");
    older.gate = openGate();
    const view = await openList(source);
    await waitFor(() => expect(older.reads).toBe(1));
    source.scene.notices.forEach((n) => { n.read = true; });
    older.gate.open();
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    await act(async () => { await marked.mock.results[0].value; });
    fireEvent.click(unreadTab(view));
    expect([unreadTab(view).textContent, noticeLines(view).length]).toEqual([W.noticesUnread, 100]);
    expect(within(view.getByTestId("notices")).queryByText(W.loading)).toBeNull();
  });

  for (const down of [false, true]) {
    test(`a list opened again as soon as its marking is confirmed shows nothing unread${down ? ", with the change stream down" : ""}`, async () => {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), marked = vi.spyOn(source, "markNoticesRead"), view = await openApp("#/me", { source });
      if (down) act(() => { source.setStreamDown(true); source.dropStreams(); });
      fireEvent.click(within(openProfile(view)).getByTestId("bell"));
      await act(async () => { await marked.mock.results[0].value; });
      expect([unreadTab(view).textContent, view.container.querySelectorAll(".notice-item.is-unread").length]).toEqual([`${W.noticesUnread}2`, 2]);
      reopen(view);
      expect([unreadTab(view).textContent, view.container.querySelectorAll(".notice-item.is-unread").length]).toEqual([`${W.noticesUnread}0`, 0]);
      expect(view.queryByTestId("bell-dot")).toBeNull();
    });
  }

  test("a confirmed marking leaves a newer notice of the same second unread, and a refused one changes nothing", async () => {
    for (const [answer, read, unread] of [[{ ok: true, data: { unread: 1 } }, [false, true, true, true], 1], [{ ok: false, status: 500, detail: "" }, [false, false, false, true], 3]] as const) {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), gate = openGate();
      const marked = vi.spyOn(source, "markNoticesRead").mockImplementation(async () => { await gate.promise; return answer as Awaited<ReturnType<typeof source.markNoticesRead>>; });
      const view = await openList(source);
      act(() => source.noticeArrives({ ...arrival("ff"), id: "ffffffff-0000-4000-8000-000000000000", at: source.scene.notices[0].at }));
      await waitFor(() => expect(noticeLines(view)).toHaveLength(4));
      gate.open();
      await act(async () => { await marked.mock.results[0].value; });
      const held = view.store.get("notices")!;
      expect([held.notices.map((n) => n.read), held.unread]).toEqual([read, unread]);
      expect(view.getByTestId("bell-dot")).toBeTruthy();
      view.unmount();
    }
  });

  test("a list read that was on its way when the marking was confirmed does not bring the marked notices back", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), marked = vi.spyOn(source, "markNoticesRead"), view = await openApp("#/me", { source });
    const read = source.read.bind(source), gate = openGate(), answered = openGate();
    act(() => { source.setStreamDown(true); source.dropStreams(); source.noticeArrives(arrival("c3")); });
    source.read = (async (name, id) => { const result = await read(name, id); if (name === "notices") { answered.open(); await gate.promise; } return result; }) as typeof source.read;
    const late = view.store.invalidate([["notices"]]);
    await answered.promise;
    fireEvent.click(within(openProfile(view)).getByTestId("bell"));
    await act(async () => { await marked.mock.results[0].value; gate.open(); await late; });
    reopen(view);
    expect([noticeLines(view).length, unreadTab(view).textContent]).toEqual([4, `${W.noticesUnread}1`]);
  });

  test("a list read that was on its way through two markings keeps what the newer one marked", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), marked = vi.spyOn(source, "markNoticesRead"), view = await openApp("#/me", { source });
    const read = source.read.bind(source), gate = openGate(), answered = openGate(), kinds: string[] = [];
    act(() => { source.setStreamDown(true); source.dropStreams(); source.noticeArrives(arrival("c4")); });
    source.read = (async (name, id) => { const result = await read(name, id); if (name === "notices") { kinds.push(result.kind); answered.open(); await gate.promise; } return result; }) as typeof source.read;
    const late = view.store.invalidate([["notices"]]);
    await answered.promise;
    fireEvent.click(within(openProfile(view)).getByTestId("bell"));
    await act(async () => { await marked.mock.results[0].value; });
    fireEvent.click(within(view.getAllByTestId("notice")[1]).getByRole("link"));
    await act(async () => { await marked.mock.results[1].value; gate.open(); await late; });
    expect([kinds, marked.mock.calls.map(([id]) => id)]).toEqual([["data"], source.scene.notices.slice(1, 3).map((n) => n.id)]);
    const held = view.store.get("notices")!;
    expect([held.notices.map((n) => n.read), held.unread]).toEqual([[false, true, true, true], 1]);
    expect(source.scene.notices.map((n) => n.read)).toEqual([false, true, true, true]);
  });

  test("mark all after a failed older page leaves the failure and its retry, and no word that the tab is empty", async () => {
    const source = longList(), older = olderPages(source);
    older.failing = true;
    const view = await openList(source);
    await view.findByTestId("notices-older-retry");
    fireEvent.click(unreadTab(view));
    fireEvent.click(view.getByTestId("notices-mark-all"));
    await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}0`));
    expect(view.getByTestId("notices-older-retry")).toBeTruthy();
    expect(view.queryByTestId("notice-none")).toBeNull();
  });

  for (const [name, readFirst, reopened] of [["all read", 150, false], ["unread", 0, false], ["unread, the list opened again meanwhile", 0, true]] as const) {
    test(`a retry pressed while a scroll's read is going reads once more when that read fails: ${name}`, async () => {
      const source = longList(readFirst), older = olderPages(source);
      older.failing = true;
      const view = await openList(source);
      await waitFor(() => expect(noticeLines(view)).toHaveLength(100));
      fireEvent.scroll(view.getByTestId("notices"));
      await view.findByTestId("notices-older-retry");
      const before = older.reads, gate = older.gate = openGate();
      fireEvent.scroll(view.getByTestId("notices"));
      await waitFor(() => expect(older.reads).toBe(before + 1));
      if (reopened) reopen(view);
      older.failing = false;
      fireEvent.click(view.getByTestId("notices-older-retry"));
      gate.open();
      await waitFor(() => expect(noticeLines(view)).toHaveLength(150));
      expect(view.queryByTestId("notices-older-retry")).toBeNull();
      expect(older.reads).toBe(before + 2);
    });
  }

  for (const [name, laterId, earlierId] of [["lower", "50", "99"], ["higher", "99", "50"]] as const) {
    test(`mark all covers two notices of one second, the later one with the ${name} id`, async () => {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source), later = arrival(laterId), earlier = { ...arrival(earlierId), at: later.at };
      source.scene.notices.forEach((n) => { n.read = true; });
      // The core lists and marks by its exact time and serves whole seconds.
      const exact = (n: { id: string; at: number }) => n.at + (n.id === later.id ? 0.4 : n.id === earlier.id ? 0.1 : 0);
      source.read = (async (name, id) => {
        const result = await read(name, id);
        if (name === "notices" && result.kind === "data") (result.data as Routes["notices"]).notices.sort((a, b) => exact(b) - exact(a));
        return result;
      }) as typeof source.read;
      const marked = vi.spyOn(source, "markNoticesRead").mockImplementation(async (through) => {
        const cursor = source.scene.notices.find((n) => n.id === through)!;
        for (const n of source.scene.notices) if (exact(n) <= exact(cursor)) n.read = true;
        return { ok: true, data: { unread: source.scene.notices.filter((n) => !n.read).length } };
      });
      const view = await openList(source);
      act(() => { source.noticeArrives(earlier); source.noticeArrives(later); });
      await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}2`));
      marked.mockClear();
      fireEvent.click(view.getByTestId("notices-mark-all"));
      await act(async () => { await marked.mock.results[0].value; });
      expect([source.scene.notices.filter((n) => !n.read).length, unreadTab(view).textContent]).toEqual([0, `${W.noticesUnread}0`]);
      expect(view.queryByTestId("notices-mark-all")).toBeNull();
    });
  }

  /** `length` notices in one displayed second, ordered by an exact core time outside the JSON payload. */
  const sameSecondList = (length: number, options: { itemAt?: number; swapAtBoundary?: boolean } = {}) => {
    const at = Math.floor(Date.now() / 1000), source = new SyntheticSource({ now: at }), exact = new Map<string, number>();
    const notices = Array.from({ length }, (_, i) => {
      const id = options.swapAtBoundary && i === 99 ? `6f1d2c3a-0000-4000-8000-${String(100).padStart(12, "0")}`
        : options.swapAtBoundary && i === 100 ? `6f1d2c3a-0000-4000-8000-${String(200).padStart(12, "0")}`
        : `6f1d2c3a-0000-4000-8000-${String(900 - i).padStart(12, "0")}`;
      exact.set(id, at + (length - i) / (length + 10));
      return { ...arrival(String(i)), id, at, sentence: `같은 초 알림 ${i}`, item_id: i === options.itemAt ? "G1" : null, read: false };
    });
    source.scene.notices.splice(0, source.scene.notices.length, ...notices);
    const ordered = () => [...source.scene.notices].sort((a, b) => (exact.get(b.id) ?? b.at) - (exact.get(a.id) ?? a.at));
    const read = source.read.bind(source);
    source.read = (async (name, id) => {
      if (name !== "notices") return read(name, id);
      const list = ordered(), unread = list.filter((n) => !n.read).length;
      if (id === undefined) return { kind: "data", at, data: { notices: list.slice(0, 100).map((n) => ({ ...n })), unread } };
      const cursor = id.startsWith("before:") ? exact.get(id.slice("before:".length)) : undefined;
      if (cursor === undefined) return { kind: "missing", at };
      return { kind: "data", at, data: { notices: list.filter((n) => (exact.get(n.id) ?? n.at) < cursor).slice(0, 100).map((n) => ({ ...n })), unread } };
    }) as typeof source.read;
    const marked = vi.spyOn(source, "markNoticesRead").mockImplementation(async (through) => {
      const limit = exact.get(through) ?? -Infinity;
      for (const n of source.scene.notices) if ((exact.get(n.id) ?? n.at) <= limit) n.read = true;
      return { ok: true, data: { unread: source.scene.notices.filter((n) => !n.read).length } };
    });
    return { source, at, exact, marked, notices };
  };

  test("pressing the last notice of a page clears a notice of the same second on the next loaded page", async () => {
    const { source, marked, notices } = sameSecondList(102, { itemAt: 99, swapAtBoundary: true });
    // Let opening's automatic mark-all fail so all rows stay unread until the owner presses row 99.
    marked.mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(102));
    act(() => { source.setStreamDown(true); source.dropStreams(); });
    const row = view.getAllByTestId("notice").find((el) => el.textContent?.includes("같은 초 알림 99"))!;
    fireEvent.click(within(row).getByRole("link"));
    await act(async () => { await marked.mock.results[1].value; });
    const older = view.store.get("notices", noticesBefore(notices[99].id))!;
    expect(source.scene.notices.filter((n) => !n.read)).toHaveLength(99);
    expect([older.notices.map((n) => n.read), older.unread]).toEqual([[true, true], 99]);
  });

  test("mark all clears over 100 notices of the same second across two loaded pages and matches the core count", async () => {
    const { source, marked, notices } = sameSecondList(120);
    marked.mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(120));
    act(() => { source.setStreamDown(true); source.dropStreams(); });
    fireEvent.click(view.getByTestId("notices-mark-all"));
    await act(async () => { await marked.mock.results[1].value; });
    const first = view.store.get("notices")!, older = view.store.get("notices", noticesBefore(notices[99].id))!;
    expect(source.scene.notices.filter((n) => !n.read)).toHaveLength(0);
    expect([first.notices.every((n) => n.read), first.unread, older.notices.every((n) => n.read), older.unread]).toEqual([true, 0, true, 0]);
    expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}0`);
    expect(view.queryByTestId("notices-mark-all")).toBeNull();
  });

  test("marking through the newest loaded notice leaves notices that arrived later unread", async () => {
    const { source, at, exact, marked, notices } = sameSecondList(120);
    marked.mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(120));
    const originalNewest = notices[0];
    const laterSameSecond = { ...arrival("fe"), id: "6f1d2c3a-0000-4000-8000-000000000001", at, sentence: "같은 초 나중 알림", read: false };
    const laterNextSecond = { ...arrival("ff"), id: "6f1d2c3a-0000-4000-8000-000000000002", at: at + 1, sentence: "다음 초 나중 알림", read: false };
    exact.set(laterSameSecond.id, at + 0.99);
    exact.set(laterNextSecond.id, at + 1);
    act(() => {
      source.setStreamDown(true);
      source.dropStreams();
      source.scene.notices.unshift(laterNextSecond, laterSameSecond);
    });
    await act(async () => { await view.store.markNoticesRead(originalNewest); });
    const first = view.store.get("notices")!, older = view.store.get("notices", noticesBefore(notices[99].id))!;
    expect(source.scene.notices.filter((n) => !n.read).map((n) => n.id).sort()).toEqual([laterSameSecond.id, laterNextSecond.id].sort());
    expect([first.notices.every((n) => n.read), first.unread, older.notices.every((n) => n.read), older.unread]).toEqual([true, 2, true, 2]);
    await act(async () => { await view.store.invalidate([["notices"]]); });
    const reloaded = view.store.get("notices")!;
    expect(reloaded.notices.slice(0, 2).map((n) => [n.id, n.read])).toEqual([[laterNextSecond.id, false], [laterSameSecond.id, false]]);
    expect(reloaded.notices.slice(2).every((n) => n.read)).toBe(true);
    expect(reloaded.unread).toBe(2);
  });

  /** Adds `count` newer notices in the same second as `sameSecondList`, ahead of every earlier notice. */
  const sameSecondBurst = (scene: SyntheticSource["scene"], exact: Map<string, number>, at: number, count: number) => {
    const base = Math.max(...exact.values()), span = (at + 0.9999 - base) / (count + 1);
    const added = Array.from({ length: count }, (_, i) => {
      const id = `7f1d2c3a-0000-4000-8000-${String(900 - i).padStart(12, "0")}`;
      exact.set(id, base + (count - i) * span);
      return { ...arrival("bb"), id, at, sentence: `폭주 같은 초 알림 ${i}`, item_id: null, read: false };
    });
    scene.notices.unshift(...added);
    return added;
  };

  test("a burst of more than 100 notices in the same second that replaces the first page still lets mark all clear every loaded page", async () => {
    const { source, at, exact, marked, notices } = sameSecondList(120);
    marked.mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(120));
    const added = sameSecondBurst(source.scene, exact, at, 105);
    await act(async () => { await view.store.invalidate([["notices"]]); });
    act(() => { source.setStreamDown(true); source.dropStreams(); });
    expect(view.store.get("notices")!.notices[0].id).toBe(added[0].id);
    fireEvent.click(view.getByTestId("notices-mark-all"));
    await act(async () => { await marked.mock.results[1].value; });
    const first = view.store.get("notices")!, older = view.store.get("notices", noticesBefore(notices[99].id))!;
    expect(source.scene.notices.filter((n) => !n.read)).toHaveLength(0);
    expect([first.notices.every((n) => n.read), first.unread, older.notices.every((n) => n.read), older.unread]).toEqual([true, 0, true, 0]);
    expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}0`);
  });

  test("marking through an older page notice leaves a same-second burst on the replaced first page unread", async () => {
    const { source, at, exact, marked, notices } = sameSecondList(120);
    marked.mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    fireEvent.scroll(view.getByTestId("notices"));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(120));
    sameSecondBurst(source.scene, exact, at, 105);
    await act(async () => { await view.store.invalidate([["notices"]]); });
    act(() => { source.setStreamDown(true); source.dropStreams(); });
    await act(async () => { await view.store.markNoticesRead(notices[99]); });
    const first = view.store.get("notices")!, older = view.store.get("notices", noticesBefore(notices[99].id))!;
    const coreUnread = source.scene.notices.filter((n) => !n.read).length;
    expect(coreUnread).toBe(105 + 99);
    expect([first.notices.every((n) => !n.read), first.unread, older.notices.every((n) => n.read), older.unread]).toEqual([true, coreUnread, true, coreUnread]);
  });

  test("an out-of-order first-page notice read cannot overwrite a newer burst or link the burst as older", async () => {
    const { source, at, exact, notices } = sameSecondList(120);
    const read = source.read.bind(source), staleGate = openGate(), staleStarted = openGate();
    let holdFirst = true;
    source.read = (async (name, id) => {
      const result = await read(name, id);
      if (name === "notices" && id === undefined && holdFirst) {
        holdFirst = false;
        staleStarted.open();
        await staleGate.promise;
      }
      return result;
    }) as typeof source.read;
    const store = new Store(source);
    const stale = store.invalidate([["notices"]]);
    await staleStarted.promise;
    const added = sameSecondBurst(source.scene, exact, at, 105);
    store.want([["notices"]]);
    await waitFor(() => expect(store.get("notices")?.notices[0].id).toBe(added[0].id));
    staleGate.open();
    await stale;
    expect(store.get("notices")!.notices[0].id).toBe(added[0].id);
    await store.markNoticesRead(notices[0]);
    const first = store.get("notices")!;
    expect(first.notices.every((n) => !n.read)).toBe(true);
    expect(first.unread).toBe(105);
  });

  /** `count` notices that arrive between two reads of the list. */
  const burst = (source: SyntheticSource, count: number) => {
    const at = source.scene.notices[0].at;
    source.scene.notices.unshift(...Array.from({ length: count - 1 }, (_, i) => ({ ...arrival("00"), id: `7f1d2c3a-0000-4000-8000-${String(900 - i).padStart(12, "0")}`, at: at + count - 1 - i, read: false })));
    source.noticeArrives({ ...arrival("00"), id: "7f1d2c3a-0000-4000-8000-000000000999", at: at + count });
  };

  for (const length of [4, 150]) {
    test(`120 notices arrive at once over ${length} read ones: no tab counts while some are on no page the list holds`, async () => {
      const source = longList(length, length), view = await openList(source), all = () => view.getByTestId("notice-tab-all").textContent;
      await waitFor(() => expect(noticeLines(view)).toHaveLength(Math.min(length, 100)));
      if (length > 100) fireEvent.scroll(view.getByTestId("notices"));
      await waitFor(() => expect(all()).toBe(`${W.noticesAll}${length}`));
      act(() => burst(source, 120));
      await waitFor(() => expect(noticeLines(view)).toHaveLength(length + 100));
      const older = vi.spyOn(source, "read");
      fireEvent.scroll(view.getByTestId("notices"));
      if (length < 100) await waitFor(() => expect(older).toHaveBeenCalled());
      await act(async () => view.store.refresh());
      expect([all(), unreadTab(view).textContent]).toEqual([W.noticesAll, W.noticesUnread]);
    });
  }

  test("a list opened again while its marking is unanswered shows no unread count that leaves out what arrived meanwhile", async () => {
    const source = longList(), gate = openGate(), send = source.markNoticesRead.bind(source);
    const marked = vi.spyOn(source, "markNoticesRead").mockImplementation(async (through) => { await gate.promise; return send(through); });
    const view = await openList(source);
    await waitFor(() => expect(unreadTab(view).textContent).toBe(`${W.noticesUnread}150`));
    act(() => burst(source, 5));
    await waitFor(() => expect(view.store.get("notices")!.unread).toBe(155));
    reopen(view);
    expect(unreadTab(view).textContent).toBe(W.noticesUnread);
    gate.open();
    await act(async () => { await marked.mock.results[0].value; });
  });

  test("mark all clears a row that an arrival pushed off the first page", async () => {
    const source = longList(0, 120), marked = vi.spyOn(source, "markNoticesRead").mockResolvedValueOnce({ ok: false, status: 500, detail: "" } as Awaited<ReturnType<typeof source.markNoticesRead>>);
    const view = await openList(source);
    await waitFor(() => expect(marked).toHaveBeenCalledTimes(1));
    act(() => source.noticeArrives(arrival("c5")));
    await waitFor(() => expect(noticeLines(view)).toHaveLength(101));
    fireEvent.click(view.getByTestId("notices-mark-all"));
    await act(async () => { await marked.mock.results[1].value; });
    await act(async () => view.store.refresh());
    expect([unreadTab(view).textContent, view.container.querySelectorAll(".notice-item.is-unread").length]).toEqual([`${W.noticesUnread}0`, 0]);
    expect(view.queryByTestId("notices-mark-all")).toBeNull();
  });

  test("a list read as empty whose refresh fails says only that, with its retry", async () => {
    const source = longList(0, 0), read = source.read.bind(source), view = await openList(source);
    expect((await view.findByTestId("notice-none")).textContent).toBe(W.empty);
    source.read = ((name, id) => (name === "notices" ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : read(name, id))) as typeof source.read;
    await act(async () => view.store.invalidate([["notices"]]));
    expect(view.getByTestId("notices-retry")).toBeTruthy();
    expect(view.queryByTestId("notice-none")).toBeNull();
  });

  test("mark all hands its focus to the chosen tab when it goes", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openList(source);
    await waitFor(() => expect(source.scene.notices.every((n) => n.read)).toBe(true));
    act(() => source.noticeArrives(arrival("c2")));
    const markAll = await view.findByTestId("notices-mark-all");
    markAll.focus();
    fireEvent.click(markAll);
    await waitFor(() => expect(view.queryByTestId("notices-mark-all")).toBeNull());
    expect(document.activeElement).toBe(view.getByTestId("notice-tab-all"));
  });
});

describe("push and the sign-in: the browser holds one subscription and one icon for all its windows (lina#177)", () => {
  afterEach(() => { window.localStorage.clear(); window.sessionStorage.clear(); });
  const json = (body: object, status = 200) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
  const hostOf = (manager: PushManagerLike, badge: PushHost["badge"] = null): PushHost => ({
    ios: false, standalone: () => true, permission: () => "granted", requestPermission: async () => "granted", manager: async () => manager, close() {}, onOpen: () => () => {}, badge,
  });
  const as = (token: string, fetch: typeof globalThis.fetch) => { writeToken(token); const source = new HttpSource("web", { fetch }); source.signInAs(token); return source; };
  const pushCore = (saves: Record<string, () => Promise<Response>>): typeof globalThis.fetch => async (url, init) =>
    String(url).endsWith("/push/key") ? json({ version: 1, enabled: true, publicKey: SYNTHETIC_PUSH_KEY }) : saves[new Headers(init?.headers).get("X-Lina-Token")!]();
  const saved = async () => json({ ok: true, id: "0", created: true });

  test("forgetting the device ends its notifications, and the same token entered again finds them off", async () => {
    const scene = new SyntheticSource(), manager = scene.pushManager;
    await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const view = await openApp("#/talk/ag-1", { source: signedIn(scene) as never, pushHost: hostOf(manager) });
    await waitFor(() => expect(scene.push.subscriptions.size).toBe(1));
    await go("#/settings/devices");
    fireEvent.click(await view.findByTestId("forget-device"));
    const entry = await view.findByTestId("token-entry");
    await waitFor(async () => expect(await manager.getSubscription()).toBeNull());
    fireEvent.input(entry.querySelector("input")!, { target: { value: "token-a" } });
    await act(async () => { fireEvent.submit(entry); });
    await go("#/settings/alerts");
    await waitFor(() => expect(view.getByTestId("push-row").dataset.state).toBe("ready"));
  });

  test("a save refused after another window signed in leaves that sign-in's subscription", async () => {
    const manager = new SyntheticPushManager(), gate = openGate();
    const fetch = pushCore({ "token-a": async () => { await gate.promise; return json({ error: { code: "unauthorized" } }, 401); }, "token-b": saved });
    const first = new Push(as("token-a", fetch), hostOf(manager), () => {});
    await first.start();
    const turning = first.turnOn();
    await settle();
    const second = new Push(as("token-b", fetch), hostOf(manager), () => {});
    await second.start();
    const held = await manager.getSubscription();
    expect([second.state, held === null]).toEqual(["on", false]);
    gate.open();
    await turning;
    expect(await manager.getSubscription()).toBe(held);
  });

  test("a save answered after the device was forgotten leaves no subscription behind", async () => {
    const manager = new SyntheticPushManager(), gate = openGate();
    const push = new Push(as("token-a", pushCore({ "token-a": async () => { await gate.promise; return saved(); } })), hostOf(manager), () => {});
    await push.start();
    const turning = push.turnOn();
    await settle();
    window.localStorage.clear();
    push.signedOut();
    gate.open();
    await turning;
    await settle();
    expect([await manager.getSubscription(), push.state]).toEqual([null, "unknown"]);
  });

  test("a start answered after the device was forgotten does not show notifications as on", async () => {
    const manager = new SyntheticPushManager(), gate = openGate();
    await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const push = new Push(as("token-a", pushCore({ "token-a": async () => { await gate.promise; return saved(); } })), hostOf(manager), () => {});
    const starting = push.start();
    await settle();
    window.localStorage.clear();
    push.signedOut();
    gate.open();
    await starting;
    expect([await manager.getSubscription(), push.state]).toEqual([null, "unknown"]);
  });

  test("a second start finds the key when the core answers unchanged", async () => {
    const fetch: typeof globalThis.fetch = async (_url, init) => new Headers(init?.headers).get("If-None-Match") ? new Response(null, { status: 304 })
      : new Response(JSON.stringify({ version: 1, enabled: true, publicKey: SYNTHETIC_PUSH_KEY }), { headers: { "Content-Type": "application/json", ETag: '"k1"' } });
    const push = new Push(as("token-a", fetch), hostOf(new SyntheticPushManager()), () => {});
    await push.start();
    expect(push.state).toBe("ready");
    push.signedOut();
    await push.start();
    expect(push.state).toBe("ready");
  });

  test("turning off refused after the device was forgotten does not show notifications as on", async () => {
    const manager = new SyntheticPushManager(), gate = openGate(), core = pushCore({ "token-a": saved });
    await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const push = new Push(as("token-a", async (url, init) => {
      if (!String(url).endsWith("/remove")) return core(url, init);
      await gate.promise;
      return json({}, 503);
    }), hostOf(manager), () => {});
    await push.start();
    const turning = push.turnOff();
    await settle();
    window.localStorage.clear();
    push.signedOut();
    await settle();
    gate.open();
    await turning;
    expect([await manager.getSubscription(), push.state]).toEqual([null, "unknown"]);
  });

  test("turning notifications off late leaves the subscription of the sign-in stored since", async () => {
    const manager = new SyntheticPushManager(), gate = openGate(), core = pushCore({ "token-a": saved, "token-b": saved });
    await manager.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const push = new Push(as("token-a", async (url, init) => {
      if (String(url).endsWith("/remove")) { await gate.promise; return json({ ok: true, removed: true }); }
      return core(url, init);
    }), hostOf(manager), () => {});
    await push.start();
    expect(push.state).toBe("on");
    const turning = push.turnOff();
    await settle();
    await new Push(as("token-b", core), hostOf(manager), () => {}).start();
    const held = await manager.getSubscription();
    gate.open();
    await turning;
    expect([held === null, await manager.getSubscription() === held, push.state]).toEqual([false, true, "ready"]);
  });

  test("a different token takes the old number off the icon before its own is read", async () => {
    const icon = { number: 0 }, atRestart: number[] = [], scene = new SyntheticSource();
    scene.outgoing.now = 3;
    const view = await openApp("#/talk/ag-1", { source: signedIn(scene) as never, restart: () => { atRestart.push(icon.number); }, pushHost: hostOf(scene.pushManager, (count) => { icon.number = count; }) });
    await waitFor(() => expect(icon.number).toBe(3));
    await act(async () => {
      writeToken("token-c");
      window.dispatchEvent(new StorageEvent("storage", { key: "lina-app:token", newValue: "token-c" }));
    });
    const entry = await view.findByTestId("token-entry");
    expect(icon.number).toBe(3);
    fireEvent.input(entry.querySelector("input")!, { target: { value: "token-b" } });
    await act(async () => { fireEvent.submit(entry); });
    await waitFor(() => expect(atRestart).toEqual([0]));
  });
});

describe("service worker & PWA manifest", () => {
  const SCOPE = "https://hub.example/app/";
  interface SwShown { readonly title: string; readonly tag: string; readonly body: string; readonly silent?: boolean; readonly lang?: string; readonly navigate?: string; readonly data: { kind?: string; target?: string; navigate?: string }; close(): void; }

  // The page's and the worker's one cache storage, keyed by path: the app keeps its session there for the worker.
  function sessionCaches() {
    const kept = new Map<string, string>();
    const path = (key: string) => new URL(key, SCOPE).pathname;
    const cache = {
      match: async (key: string) => (kept.has(path(key)) ? new Response(kept.get(path(key))) : undefined),
      put: async (key: string, response: Response) => void kept.set(path(key), await response.text()),
      delete: async (key: string) => kept.delete(path(key)),
    };
    return { kept, open: async () => cache };
  }

  interface CoreSide { readonly fetch?: typeof fetch; readonly caches?: { open(): Promise<unknown> }; readonly script?: string; readonly language?: string | (() => Promise<Response>); }
  function worker(windows: { url: string; focused: boolean }[] = [], scope = SCOPE, core: CoreSide = {}) {
    let unsubscribed = 0;
    const { language } = core;
    const listeners = new Map<string, (ev: object) => void>();
    let shown: SwShown[] = [];
    const opened: string[] = [];
    const posted: unknown[] = [];
    const focused: string[] = [];
    let shows = 0;
    const badges: number[] = [];
    const registration = {
      scope,
      pushManager: { getSubscription: async () => ({ unsubscribe: async () => { unsubscribed += 1; return true; } }) },
      async showNotification(title: string, opts: { tag: string; body: string; silent?: boolean; lang?: string; navigate?: string; data: SwShown["data"] }) {
        shows += 1;
        const note: SwShown = { title, tag: opts.tag, body: opts.body, silent: opts.silent, lang: opts.lang, navigate: opts.navigate, data: opts.data, close: () => (shown = shown.filter((e) => e !== note)) };
        shown = [...shown.filter((e) => e.tag !== opts.tag), note];
      },
      async getNotifications(f?: { tag?: string }) { return shown.filter((n) => !f?.tag || n.tag === f.tag); },
    };
    const clients = {
      async matchAll() { return windows.map((e) => ({ ...e, postMessage: (m: unknown) => posted.push(m), focus: async () => focused.push(e.url) })); },
      async openWindow(u: string) { opened.push(u); return null; },
      async claim() {},
    };
    const self = { registration, clients, navigator: { setAppBadge: async (count: number) => { badges.push(count); } }, skipWaiting() {}, addEventListener: (t: string, l: (ev: object) => void) => listeners.set(t, l) };
    const kept = core.caches ?? sessionCaches();
    const caches = { open: () => kept.open(), match: async (url: string) => (!language || url !== `${scope}language` ? undefined : typeof language === "string" ? new Response(language) : language()) };
    runInNewContext(readFileSync(core.script ?? "web/public/sw.js", "utf8"), { self, URL, console, AbortSignal, fetch: core.fetch ?? fetch, caches });
    const dispatch = async (t: string, ev: object) => { let w: Promise<unknown> = Promise.resolve(); listeners.get(t)?.({ ...ev, waitUntil: (p: Promise<unknown>) => (w = p) }); await w; };
    return { unsubscribed: () => unsubscribed, push: (m: PushMessage | PushShowMessage | string) => dispatch("push", { data: { json: () => (typeof m === "string" ? JSON.parse(m) : m) } }), click: (n: SwShown) => dispatch("notificationclick", { notification: n }), message: (d: unknown) => dispatch("message", { data: d, source: { postMessage: (m: unknown) => posted.push(m) } }), shown: () => shown, shows: () => shows, badges, opened, posted, focused };
  }
  const show = (o: Partial<PushShowMessage> = {}): PushShowMessage => ({ v: 1, type: "show", tag: "ask:T2:1700000000", kind: "ask", target: "T2", at: 1700000000, title: "배포 순서 정하기", body: "오늘 저녁에 배포할까요?", navigate: "#/talk/ag-1?card=T2", ...o });

  test.each(["app", "app-next"])("sw.js reuses only successful font subsets under /%s/ offline", async (base) => {
    const scope = `https://hub.example/${base}/`;
    const listeners = new Map<string, (e: object) => void>();
    const saved = new Map<string, Response>();
    const cache = {
      match: async (req: Request) => saved.get(req.url),
      put: async (req: Request, res: Response) => saved.set(req.url, res),
    };
    const network = vi.fn().mockResolvedValueOnce(new Response(null, { status: 404 }))
      .mockResolvedValueOnce(new Response("subset")).mockRejectedValue(new Error("offline"));
    runInNewContext(readFileSync("web/public/sw.js", "utf8"), {
      self: { registration: { scope }, addEventListener: (t: string, l: (e: object) => void) => listeners.set(t, l) },
      URL, console, fetch: network, caches: { open: async () => cache },
    });
    function get(url: string) {
      let result: Promise<Response> | undefined;
      listeners.get("fetch")!({ request: new Request(url), respondWith: (p: Promise<Response>) => (result = p) });
      return result!;
    }
    const path = "fonts/pretendard/woff2-dynamic-subset/PretendardVariable.subset.1.woff2";
    expect((await get(scope + path)).status).toBe(404);
    expect(await (await get(scope + path)).text()).toBe("subset");
    expect(await (await get(scope + path)).text()).toBe("subset");
    expect(network).toHaveBeenCalledTimes(2);
    for (const url of [`${scope}index.html`, `${scope}other.woff2`, `https://hub.example/other/${path}`]) {
      saved.set(url, new Response("unrelated"));
      await expect(get(url)).rejects.toThrow("offline");
    }
  });

  test("sw.js network fetch, push deduplication, close, readable filter, client close & focus", async () => {
    const listeners = new Map<string, (e: object) => void>();
    const requested: unknown[] = [];
    runInNewContext(readFileSync("web/public/sw.js", "utf8"), { self: { registration: { scope: SCOPE }, clients: {}, skipWaiting() {}, addEventListener: (t: string, l: (e: object) => void) => listeners.set(t, l) }, URL, console, fetch: async (req: unknown) => { requested.push(req); return "from the network"; } });
    const req = { method: "GET", url: `${SCOPE}index.html` };
    let ans: Promise<unknown> | undefined;
    listeners.get("fetch")?.({ request: req, respondWith: (p: Promise<unknown>) => (ans = p) });
    expect(await ans).toBe("from the network");
    expect(requested).toEqual([req]);

    const sw = worker();
    await sw.push(show({ kind: "blocked", tag: "blocked:k-101", target: "k-101", title: "에이전트 · 결제 화면", body: "승인을 기다려요" }));
    await sw.push(show({ kind: "blocked", tag: "blocked:k-101", target: "k-101", title: "에이전트 · 결제 화면", body: "키를 기다려요" }));
    await sw.push(show());
    expect(sw.shown().map((n) => [n.tag, n.body])).toEqual([["blocked:k-101", "중단됨 · 승인 필요\n키를 기다려요"], ["ask:T2:1700000000", "결정 필요\n오늘 저녁에 배포할까요?"]]);
    await sw.push({ v: 1, type: "close", tag: "ask:T2:1700000000" });
    expect(sw.shown().map((n) => n.tag)).toEqual(["blocked:k-101"]);

    await sw.push({ v: 2, type: "show" } as unknown as PushMessage);
    await sw.push(show({ tag: "a", body: "src/app.tsx 고침" }));
    await sw.push(show({ tag: "b", title: "fix flaky test", body: "" }));
    expect(sw.shown().slice(1).map((n) => [n.title, n.body])).toEqual([["배포 순서 정하기", "결정 필요"], ["LINA", "결정 필요"]]);

    for (const kind of Object.keys(PUSH_LINE) as (keyof typeof PUSH_LINE)[]) {
      for (const [i, body] of ["확인했어요. 반영할게요.", "GitHub 확인함", "src/app.tsx 고침", "`npm test` 돌림", "자르는 중…", "  "].entries()) {
        const s = worker();
        await s.push(show({ kind, tag: `${kind}:${i}`, body }));
        expect(s.shown()[0].body).toBe(Boolean(body) && !foldReason(body) ? `${PUSH_LINE[kind]}\n${body}` : PUSH_LINE[kind]);
      }
    }

    // An approval's words come from the core and show as written, a command included; a question shows its recommended
    // option under the line, and an agent's title that reads as code is still folded (lina#323).
    const words = approvalOf("find-delete").words.text;
    const swWords = worker();
    await swWords.push(show({ tag: "w1", title: words, worded: true, body: "에이전트" }));
    await swWords.push(show({ tag: "w2", title: words, body: "에이전트" }));
    await swWords.push(show({ tag: "w3", title: "오래된 스냅숏은 얼마나 남길까요?", recommend: "90일", body: "에이전트 · 백업" }));
    expect(swWords.shown().map((n) => [n.title, n.body])).toEqual([
      [words, `${PUSH_LINE.ask}\n에이전트`], ["LINA", `${PUSH_LINE.ask}\n에이전트`], ["오래된 스냅숏은 얼마나 남길까요?", `${PUSH_LINE.ask}\n${PUSH_RECOMMEND}${SEP}90일\n에이전트 · 백업`],
    ]);

    const swClose = worker();
    await swClose.push(show({ tag: "ask:T2:1" }));
    await swClose.push(show({ kind: "question", tag: "question:k-102:7", target: "k-102" }));
    await swClose.push(show({ kind: "blocked", tag: "blocked:k-102", target: "k-102" }));
    await swClose.message({ type: "lina-close", tags: ["blocked:k-102"], prefixes: ["question:k-102:"] });
    expect(swClose.shown().map((n) => n.tag)).toEqual(["ask:T2:1"]);

    const swOpen = worker([], `${SCOPE}?source=synthetic`);
    await swOpen.push(show({ kind: "reply", tag: "reply:T4:n1", target: "T4", navigate: "#/talk/ag-2?card=T4" }));
    await swOpen.click(swOpen.shown()[0]);
    expect(swOpen.opened).toEqual([`${SCOPE}?source=synthetic#/talk/ag-2?card=T4`]);

    const swWin = worker([{ url: "https://hub.example/other/", focused: true }, { url: `${SCOPE}#/due`, focused: false }, { url: `${SCOPE}?source=synthetic#/running`, focused: true }]);
    await swWin.push(show({ kind: "blocked", tag: "blocked:k-101", target: "k-101", navigate: "#/talk/ag-1?card=k-101" }));
    await swWin.click(swWin.shown()[0]);
    expect(swWin.focused).toEqual([`${SCOPE}?source=synthetic#/running`]);
    expect(swWin.posted).toEqual([{ type: "lina-open", kind: "blocked", target: "k-101", hash: "#/talk/ag-1?card=k-101", tag: "blocked:k-101" }]);

    // Passive interruptionLevel (later digests) sets silent: true; urgent notifications stay audible.
    const swSilent = worker();
    await swSilent.push(show({ tag: "later-digest:1", interruptionLevel: "passive" }));
    await swSilent.push(show({ tag: "todo:urgent", interruptionLevel: "time-sensitive" }));
    expect(swSilent.shown().map((n) => [n.tag, n.silent])).toEqual([
      ["later-digest:1", true],
      ["todo:urgent", undefined],
    ]);

    // LaterDigest keeps its title and all item lines (including English agent IDs mixed with Korean titles or resolved
    // display names) while staying silent (passive).
    const swDigest = worker();
    const mixedDigestBody = "alpha - \uC608\uC0B0\uC744 \uC2B9\uC778\uD574 \uC8FC\uC138\uC694\n\uBBFC\uC218 - \uC77C\uC815\uC744 \uD655\uC778\uD574 \uC8FC\uC138\uC694";
    await swDigest.push(
      show({
        tag: "later-digest:1700000000",
        title: "Waiting items",
        worded: true,
        body: mixedDigestBody,
        interruptionLevel: "passive",
      }),
    );
    expect(swDigest.shown().map((n) => [n.title, n.body, n.silent])).toEqual([
      ["Waiting items", `${PUSH_LINE.ask}\n${mixedDigestBody}`, true],
    ]);
  });

  test.each([
    [undefined, "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["ko", "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["xx", "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["en", "en", en],
  ] as const)("with %s kept by the page, the worker speaks %s", async (kept, lang, words) => {
    const sw = worker([], SCOPE, { language: kept });
    for (const kind of Object.keys(words.PUSH_LINE) as (keyof typeof PUSH_LINE)[]) await sw.push(show({ kind, tag: kind, recommend: "90일", body: "" }));
    expect(sw.shown().map((n) => [n.tag, n.body, n.lang])).toEqual(Object.entries(words.PUSH_LINE).map(([kind, line]) => [kind, `${line}\n${words.PUSH_RECOMMEND}${SEP}90일`, lang]));
  });

  test.each([
    ["the cache", async () => { throw new DOMException("gone", "UnknownError"); }],
    ["the kept language", async () => new Response(new ReadableStream({ start: (body) => body.error(new TypeError("cut off")) }))],
  ])("a notification still shows, in Korean, when %s cannot be read", async (_, kept) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const sw = worker([], SCOPE, { language: kept });
    await sw.push(show({ body: "" }));
    expect(sw.shown().map((n) => [n.title, n.body, n.lang])).toEqual([["배포 순서 정하기", PUSH_LINE.ask, "ko"]]);
  });

  // A new address replaces the worker, and a reload that meets the replacement may never be answered.
  test("a new language is kept for the worker and leaves its address as it is", async () => {
    const register = vi.fn(async () => {}), kept = new Map<string, string>();
    vi.stubEnv("PROD", true);
    vi.stubGlobal("navigator", { language: "ko-KR", languages: ["ko-KR"], serviceWorker: { register } });
    vi.stubGlobal("caches", { open: async () => ({ put: async (url: string, response: Response) => kept.set(url, await response.text()) }) });
    try {
      for (const language of ["ko", "en"]) {
        localStorage.setItem("lina-app:language", language);
        vi.resetModules();
        (await import("./pwa")).registerServiceWorker();
        window.dispatchEvent(new Event("load"));
        await waitFor(() => expect([...kept.values()]).toEqual([language]));
      }
      expect(new Set(register.mock.calls.map(([address]: unknown[]) => address)).size).toBe(1);
    } finally { vi.unstubAllEnvs(); vi.unstubAllGlobals(); vi.resetModules(); localStorage.removeItem("lina-app:language"); }
  });

  test.each([
    ["ko", true, "LINA 작업"], ["en", true, "LINA Work"], ["ko", undefined, "LINA"], ["en", undefined, "LINA"],
  ])("in %s, with work-only %s, the running page is named %s", async (language, workOnly, name) => {
    const built = new DOMParser().parseFromString(readFileSync("web/index.html", "utf8"), "text/html").querySelector("meta[name=apple-mobile-web-app-title]")!;
    document.head.append(built);
    localStorage.setItem("lina-app:language", language);
    vi.resetModules();
    try {
      (await import("./pwa")).nameApp(workOnly);
      expect([document.title, built.getAttribute("content")]).toEqual([name, name]);
    } finally { built.remove(); document.title = ""; localStorage.removeItem("lina-app:language"); vi.resetModules(); }
  });

  test("an English notification shows English words and still folds a path", async () => {
    const sw = worker([], SCOPE, { language: "en" });
    await sw.push(show({ tag: "a", title: "Pick a release day", body: "Ship it this evening?" }));
    await sw.push(show({ tag: "b", title: "src/app.tsx changed", body: "" }));
    expect(sw.shown().map((n) => [n.title, n.body])).toEqual([["Pick a release day", "Needs decision\nShip it this evening?"], ["LINA", "Needs decision"]]);
  });

  test("an English notification shows what an approval asks for as the core words it", async () => {
    const sw = worker([], SCOPE, { language: "en" }), { text } = approvalOf("find-delete").words;
    expect(text).toMatch(/[가-힣]/);
    await sw.push(show({ tag: "a", title: text, worded: true, body: "" }));
    expect(sw.shown().map((n) => [n.title, n.body])).toEqual([[text, "Needs decision"]]);
  });

  async function inEnglish(text: string) {
    const sw = worker([], SCOPE, { language: "en" });
    await sw.push(show({ title: text, recommend: text, body: text }));
    return sw.shown().map((n) => [n.title, n.body]);
  }

  test.each([
    "git push origin main", "Run npm run build now", "sudo reboot the server", "cargo test failed", "Then bun install and brew upgrade",
    "root@buildhost 배포", "Copy to root@buildhost", "Open localhost:4173 to check", "Open localhost 4173", "Port open on buildhost:8080",
    "Server at 192.0.2.10 is down", "Server at 192.0.2.10:8443 is down", "Server at 2001:db8::1 is down",
    "Set API_TOKEN=abcd1234efgh", "Set TOKEN=abcd", "Key sk-proj-AbCdEfGhIjKlMn is set", "Key Zx9Qw8Er7Ty6Ui5Op is set", "Token AbCdEfGh-IjKlMnOp is set",
    "Fixed foldReason in talk", "The max_retries value is wrong", "Renamed SettingsEditsForStore",
    "Git push origin main", "Docker compose up", "Npm run build failed", "Sudo reboot the server", "Cargo test failed", "Brew upgrade is done",
    "Yarn add preact", "Bun install failed", "Pip uninstall x", "Pip3 install x", "Apt install jq",
    "TOKEN: abcd", "Password = hunter", "The api key: abcd", "Passcode: abcd", "Client secret: abcd", "PIN: 4821", "pwd: hunter", "passwd: hunter", "Passphrase: hunter", "OTP: 123456", "Secret key: abcd", "Private key = abcd", "Login code: 123456", "Verification code: 123456", "Bearer abcdefgh12", "Key sk-proj-abc is set", "Server at 2001:db8:0:0:0:0:0:1 is down",
  ])("an English notification does not show %j", async (text) => {
    expect(await inEnglish(text)).toEqual([["LINA", "Needs decision"]]);
  });

  test.each([
    "Is the GitHub sign-in on iPhone and macOS ready?", "Update iPadOS, watchOS and iCloud tonight", "Post it on YouTube and LinkedIn, or teach JavaScript",
    "Meet at 10:30 or 14:00?", "The vote was 3:1 on 2026-12-24", "Ask @mira about the B2B-and-B2C-marketing plan", "A well-thought-out, state-of-the-art follow-up",
    "Book the cargo ship and buy yarn", "Make a test plan, then go for a run", "Note: 12 people said yes (4 did not)", "Move the Winston-Salem-based team to Q3?",
    "Ask about Docker and Git", "Yarn update: the blue wool is here", "Brew test on Friday", "Bun run this Saturday?", "Rm 12 is free", "Choose a new password", "The secret of good bread", "Key: bring the spare one", "Pin the note to the door", "The bearer of good news", "Zip code 04524 or the login page?",
  ])("an English notification shows %j", async (text) => {
    expect(await inEnglish(text)).toEqual([[text, `Needs decision\nRecommended · ${text}\n${text}`]]);
  });

  // lina#33: every notification carries the absolute address of what it is about, so a browser that navigates the
  // notification itself (no `notificationclick`, as iOS Safari is listed) opens the same card the worker would.
  test("each notification carries its absolute address: the item's card in its chat, or the first row of what waits", async () => {
    const sw = worker([], `${SCOPE}?source=synthetic`);
    await sw.push(show({ tag: "todo:T5", kind: "ask", target: "T5", navigate: "#/talk/ag-3?card=T5" }));
    await sw.push(show({ tag: "later-digest:1", target: "", navigate: "#/todos?at=first", interruptionLevel: "passive" }));
    await sw.push(show({ tag: "outgoing:9", target: "9", navigate: "#/talk/ag-1/reports/rep-1" }));
    // A message from a core that sends no address yet: its item's card in whichever chat holds it, or the list.
    const { navigate: _drop, ...bare } = show({ tag: "todo:T6", target: "T6" });
    await sw.push(bare as PushShowMessage);
    await sw.push({ ...bare, tag: "later-digest:2", target: "" } as PushShowMessage);
    const at = (hash: string) => `${SCOPE}?source=synthetic${hash}`;
    const want = [at("#/talk/ag-3?card=T5"), at("#/todos?at=first"), at("#/talk/ag-1/reports/rep-1"), at("#/talk?card=T6"), at("#/todos?at=first")];
    expect(sw.shown().map((n) => [n.navigate, n.data.navigate])).toEqual(want.map((w) => [w, w]));
    for (const note of sw.shown()) await sw.click(note);
    expect(sw.opened).toEqual(want);
  });

  test("a digest with an agent's notice shows its words, and a tap hands the open app the list of what waits", async () => {
    const sw = worker([{ url: `${SCOPE}#/me`, focused: true }]), navigate = `${SCOPE}#/todos?at=first`;
    // The core sends no notice alone: one that alerts is a line of the later digest, which belongs to no item.
    await sw.push(show({ tag: "later-digest:1700000000", target: "", title: "Waiting items", worded: true, body: "Pesk - 새 소식을 정리했어요.", navigate: "#/todos?at=first", interruptionLevel: "passive" }));
    const [note] = sw.shown();
    expect([note.tag, note.title, note.body, note.navigate, note.data]).toEqual(["later-digest:1700000000", "Waiting items", `${PUSH_LINE.ask}\nPesk - 새 소식을 정리했어요.`, navigate, { kind: "ask", target: "", navigate }]);
    await sw.click(note);
    expect(sw.posted).toEqual([{ type: "lina-open", kind: "ask", target: "", hash: "#/todos?at=first", tag: "later-digest:1700000000" }]);
  });

  test("the count of a message from a core before lina#2146 goes on the app icon, zero included, and a message without one leaves it (lina#177)", async () => {
    const network = vi.fn();
    const sw = worker([], SCOPE, { fetch: network });
    await sw.push(show({ tag: "todo:T5", badge: 3 }));
    await sw.push(show({ tag: "todo:T6" }));
    expect(sw.badges).toEqual([3]);
    await sw.push(JSON.stringify({ v: 1, type: "close", tag: "todo:T6", badge: 1 }));
    await sw.push(show({ tag: "later-digest:1", target: "", badge: 0 }));
    expect(sw.badges).toEqual([3, 1, 0]);
    expect(network).not.toHaveBeenCalled();
  });

  // lina#177 with lina#2146: the push names no number, so the worker reads it with the message, or alone after a close.
  test("the icon's number comes with the message a wake-up reads and from the core's count after a close, and stays when it cannot be read", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const caches = sessionCaches();
    caches.kept.set("/app/session", "token-a");
    const asked: string[] = [], counts: OutgoingBadge[] = [{ count: 1 }, { count: 0 }];
    const core = (async (url: URL, init: RequestInit) => {
      asked.push(`${url.pathname} ${new Headers(init.headers).get("X-Lina-Token")}`);
      if (url.pathname.endsWith("/outgoing/badge")) { const count = counts.shift(); return count ? Response.json(count) : new Response(null, { status: 500 }); }
      return Response.json(show({ badge: 2 }));
    }) as typeof fetch;
    const sw = worker([], SCOPE, { caches, fetch: core });
    await sw.push(wake);
    expect(sw.badges).toEqual([2]);
    await sw.push({ v: 1, type: "close", tag: ID });
    await sw.push({ v: 1, type: "close", tag: ID });
    expect(sw.badges).toEqual([2, 1, 0]);
    await sw.push({ v: 1, type: "close", tag: ID });
    expect(sw.badges).toEqual([2, 1, 0]);
    expect(asked).toEqual([`/api/lina/push/messages/${ID} token-a`, ...Array(3).fill("/api/lina/outgoing/badge token-a")]);
  });

  const ID = "6f1d2c3a-0000-4000-8000-000000000001";
  const wake: PushMessage = { v: 1, type: "show", kind: "ask", tag: ID, wake: 2 };
  const generic = [["LINA", ID, PUSH_LINE.ask, `${SCOPE}#/todos?at=first`]];
  const drawn = (sw: ReturnType<typeof worker>) => sw.shown().map((n) => [n.title, n.tag, n.body, n.navigate]);

  // lina#2146: a push says nothing of its item; the worker reads it from the core with the session the app shares.
  test("a wake-up shows what the core answers over the app's session, and its close takes it away", async () => {
    const caches = sessionCaches();
    vi.stubGlobal("caches", caches);
    vi.stubEnv("BASE_URL", "/app/");
    await shareSession("token-a");
    const asked: unknown[] = [];
    const core = (async (url: URL, init: RequestInit) => {
      asked.push([url.href, new Headers(init.headers).get("X-Lina-Token")]);
      return Response.json(show({ tag: "todo:T5", target: "T5", navigate: "#/talk/ag-3?card=T5" }));
    }) as typeof fetch;
    const sw = worker([], SCOPE, { caches, fetch: core });
    await sw.push(wake);
    expect(asked).toEqual([[`https://hub.example/api/lina/push/messages/${ID}`, "token-a"]]);
    expect(drawn(sw)).toEqual([["배포 순서 정하기", ID, `${PUSH_LINE.ask}\n오늘 저녁에 배포할까요?`, `${SCOPE}#/talk/ag-3?card=T5`]]);
    await sw.push({ v: 1, type: "close", tag: ID });
    expect(sw.shown()).toEqual([]);
    await shareSession(null);
    expect(caches.kept.size).toBe(0);
  });

  test.each<[string, string | null, () => Promise<Response>, number]>([
    ["offline", "token-a", async () => { throw new TypeError("network"); }, 0],
    ["signed out", null, async () => new Response(null, { status: 401 }), 0],
    ["revoked", "token-a", async () => new Response(null, { status: 401 }), 1],
    ["no longer waiting", "token-a", async () => new Response(null, { status: 404 }), 0],
    ["behind a sign-in page", "token-a", async () => new Response("<html>sign in</html>"), 0],
  ])("a wake-up the device cannot read (%s) shows the generic line, and only a refused session ends the subscription", async (_, token, answer, ended) => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const caches = sessionCaches();
    if (token) caches.kept.set("/app/session", token);
    const sw = worker([], SCOPE, { caches, fetch: answer as typeof fetch });
    await sw.push(wake);
    expect(drawn(sw)).toEqual(generic);
    expect(sw.unsubscribed()).toBe(ended);
    expect(caches.kept.size).toBe(token && !ended ? 1 : 0);
  });

  test("a wake-up is worded in the kept language, read or not, and takes nothing but its tag from the push", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const answers = [Response.json(show({ tag: "todo:T5", title: "Order of the release", body: "Release tonight?", recommend: "Tonight" })), new Response(null, { status: 404 })];
    const sw = worker([], SCOPE, { language: "en", fetch: (async () => answers.shift()!) as unknown as typeof fetch });
    const said = { ...wake, title: "From the push", body: "Not from the core" } as unknown as PushMessage;
    await sw.push(said);
    expect(drawn(sw)).toEqual([["Order of the release", ID, `${en.PUSH_LINE.ask}\n${en.PUSH_RECOMMEND}${SEP}Tonight\nRelease tonight?`, `${SCOPE}#/talk/ag-1?card=T2`]]);
    await sw.push(wake);
    expect(drawn(sw)).toEqual([["LINA", ID, en.PUSH_LINE.ask, `${SCOPE}#/todos?at=first`]]);
  });

  test("a device saved anew loses what its earlier subscription showed, which no later push names; one the core knows keeps it", async () => {
    const sw = worker(), closing: Promise<unknown>[] = [];
    const dev = browser({ permission: "granted" });
    const source = new SyntheticSource(), push = new Push(source, { ...dev.host, close: (match) => void closing.push(sw.message({ type: "lina-close", ...match })) }, () => {});
    await sw.push(show({ tag: "earlier" }));
    await push.start();
    await push.turnOn();
    await Promise.all(closing);
    expect([push.state, sw.shown()]).toEqual(["on", []]);
    await sw.push(show({ tag: "current" }));
    await push.start();
    await Promise.all(closing);
    expect([push.state, sw.shown().map((n) => n.tag)]).toEqual(["on", ["current"]]);
    // The core dropped the device meanwhile, so the next opening saves it as a new one.
    source.push.subscriptions.clear();
    await push.start();
    await Promise.all(closing);
    expect([push.state, sw.shown()]).toEqual(["on", []]);
  });

  test("a refusal of the session before the one the app holds now leaves the new session and the subscription", async () => {
    const caches = sessionCaches();
    caches.kept.set("/app/session", "token-a");
    const core = (async () => { caches.kept.set("/app/session", "token-b"); return new Response(null, { status: 401 }); }) as unknown as typeof fetch;
    const sw = worker([], SCOPE, { caches, fetch: core });
    await sw.push(wake);
    expect(drawn(sw)).toEqual(generic);
    expect([caches.kept.get("/app/session"), sw.unsubscribed()]).toEqual(["token-b", 0]);
  });

  test("a core that never answers is given up after ten seconds, and the generic line shows", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const limit = new AbortController();
    const timeout = vi.spyOn(AbortSignal, "timeout").mockReturnValue(limit.signal);
    const silent = ((_: URL, init: RequestInit) => new Promise((_resolve, reject) => {
      init.signal!.addEventListener("abort", () => reject(limit.signal.reason));
      limit.abort(new DOMException("late", "TimeoutError"));
    })) as unknown as typeof fetch;
    const sw = worker([], SCOPE, { fetch: silent });
    await sw.push(wake);
    expect(timeout).toHaveBeenCalledWith(10_000);
    expect(drawn(sw)).toEqual(generic);
  });

  // The worker reads with the copy the app keeps it, and the core answers only the pairing the device is saved under.
  test("the app shares its session with the worker, takes it back when refused or forgotten, leaves another window's, and saves the device again after a token is entered", async () => {
    const caches = sessionCaches();
    vi.stubGlobal("caches", caches);
    vi.stubEnv("BASE_URL", "/app/");
    localStorage.setItem(TOKEN_KEY, "token-a");
    const saved: (string | null)[] = [];
    const core = (async (url: string, init: RequestInit) => {
      const headers = new Headers(init.headers), path = url.split("?")[0].slice(BOARD_BASE.length);
      if (path === "/push/subscriptions") { saved.push(headers.get("X-Lina-Token")); return Response.json({ ok: true, id: "0".repeat(32), created: false }); }
      const body = path === "/goals/items" ? { items: [] } : path === "/agents" ? { agents: [] } : path === "/push/key" ? { version: 1, enabled: true, publicKey: SYNTHETIC_PUSH_KEY } : null;
      if (!body) return new Response(null, { status: 404 });
      // The core tags its reads, so an unchanged one comes back as 304.
      return headers.get("If-None-Match") === '"same"' ? new Response(null, { status: 304 }) : Response.json(body, { headers: { ETag: '"same"' } });
    }) as unknown as typeof fetch;
    const dev = browser({ permission: "granted" });
    await dev.manager!.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const fresh = () => new Store(new HttpSource("web", { fetch: core, webSocket: class { close() {} } as unknown as new (url: string) => WebSocket }));
    let store = fresh();
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: true, media: q, addEventListener() {}, removeEventListener() {} }));
    window.history.replaceState(null, "", "/app/#/settings/devices");
    // A token other than the last one starts a new page, which signs in with the stored one.
    const restart = () => { view.unmount(); store = fresh(); view = render(<App store={store} pushHost={dev.host} restart={restart} />); };
    let view = render(<App store={store} pushHost={dev.host} restart={restart} />);
    const copy = () => caches.kept.get("/app/session");
    const enter = (token: string) => {
      fireEvent.input(view.getByLabelText("앱 토큰"), { target: { value: token } });
      fireEvent.click(view.getByRole("button", { name: "들어가기" }));
    };
    await waitFor(() => expect([copy(), saved]).toEqual(["token-a", ["token-a"]]));

    act(() => store.credentialRefused());
    await waitFor(() => expect(copy()).toBeUndefined());
    enter("token-a");
    await waitFor(() => expect([copy(), saved]).toEqual(["token-a", ["token-a", "token-a"]]));

    // Another token after a refusal: the subscription is still there, and moves to the new sign-in.
    act(() => store.credentialRefused());
    await waitFor(() => expect(copy()).toBeUndefined());
    enter("token-b");
    await waitFor(() => expect([copy(), saved]).toEqual(["token-b", ["token-a", "token-a", "token-b"]]));

    // The next person starts at the first screen, not on the page of the one before.
    expect(window.location.hash).toBe("#/talk");
    await act(async () => navigate("#/settings/devices"));
    fireEvent.click(await view.findByTestId("forget-device"));
    await waitFor(() => expect(copy()).toBeUndefined());
    enter("token-d");
    // Forgetting the device ended its subscription (lina#177), so the new sign-in has none to save.
    await waitFor(() => expect(copy()).toBe("token-d"));
    expect([saved, await dev.manager!.getSubscription()]).toEqual([["token-a", "token-a", "token-b"], null]);

    // Another window signed in and shared its session: this one asks for a token and leaves that copy.
    localStorage.setItem(TOKEN_KEY, "token-c");
    caches.kept.set("/app/session", "token-c");
    act(() => { window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, newValue: "token-c" })); });
    await view.findByLabelText("앱 토큰");
    await act(async () => { await new Promise((resolve) => setImmediate(resolve)); });
    expect(copy()).toBe("token-c");
  });

  test("a locked device whose storage cannot be opened shows the generic line and keeps its subscription", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const sw = worker([], SCOPE, { caches: { open: async () => { throw new DOMException("locked", "InvalidStateError"); } } });
    await sw.push(wake);
    expect(drawn(sw)).toEqual(generic);
    expect(sw.unsubscribed()).toBe(0);
  });

  test("a close that comes while its wake-up is still being read leaves nothing shown", async () => {
    let answer = (_: Response) => {};
    const core = ((url: URL) => (url.pathname.endsWith("/outgoing/badge") ? Promise.resolve(Response.json({ count: 0 })) : new Promise<Response>((resolve) => (answer = resolve)))) as typeof fetch;
    const sw = worker([], SCOPE, { fetch: core });
    const showing = sw.push(wake), closing = sw.push({ v: 1, type: "close", tag: ID });
    await vi.waitFor(() => { answer(Response.json(show())); expect(sw.shows()).toBe(1); });
    await Promise.all([showing, closing]);
    expect(sw.shown()).toEqual([]);
  });

  // The worker a device still runs until it next updates, as it shipped before lina#2146.
  test("a worker from before the wake-up shows it as the generic line, asks the core nothing and closes it", async () => {
    const network = vi.fn();
    const sw = worker([], SCOPE, { script: "web/src/fixtures/sw-before-2146.js", fetch: network });
    await sw.push(wake);
    expect(drawn(sw)).toEqual(generic);
    expect(network).not.toHaveBeenCalled();
    await sw.push({ v: 1, type: "close", tag: ID });
    expect([sw.shown(), sw.badges]).toEqual([[], []]);
  });

  test("manifest & icons install as PWA and stampManifest updates only for work mode", () => {
    const pngSize = (b: Buffer) => { expect(b.subarray(1, 4).toString("ascii")).toBe("PNG"); return { width: b.readUInt32BE(16), height: b.readUInt32BE(20) }; };
    const manifest = JSON.parse(readFileSync("web/public/manifest.webmanifest", "utf8")) as { display: string; start_url: string; name: string; icons: { sizes: string; purpose: string }[] };
    expect([manifest.display, manifest.start_url, manifest.name]).toEqual(["standalone", "./", "LINA"]);
    expect(manifest.icons.map((i) => `${i.sizes} ${i.purpose}`)).toEqual(["192x192 any", "512x512 any", "512x512 maskable"]);
    expect(pngSize(readFileSync("web/public/icons/icon-192.png"))).toEqual({ width: 192, height: 192 });
    expect(pngSize(readFileSync("web/public/icons/icon-512.png"))).toEqual({ width: 512, height: 512 });
    expect(pngSize(readFileSync("web/public/icons/icon-maskable-512.png"))).toEqual({ width: 512, height: 512 });
    expect(pngSize(readFileSync("web/public/icons/apple-touch-icon.png"))).toEqual({ width: 180, height: 180 });
    expect(WORK_ONLY).toBe(false);
    const stamped = JSON.parse(stampManifest(readFileSync("web/public/manifest.webmanifest", "utf8"), "LINA 작업")) as { name: string; short_name: string; description: string };
    expect([stamped.name, stamped.short_name]).toEqual(["LINA 작업", "LINA 작업"]);
    expect(stamped.description).toContain("LINA 작업");
    expect(JSON.parse(readFileSync("web/public/manifest.webmanifest", "utf8")).name).toBe("LINA");
    expect(BOARD_BASE).toBe("/api/lina");
  });
});
