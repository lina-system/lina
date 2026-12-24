import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { PushMessage, PushShowMessage, PushSubscriptionRequest, PushSubscriptionResult } from "../../client/src/api/client";
import { App } from "./app";
import { BOARD_BASE } from "../../client/src/api/client";
import type { WriteResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SYNTHETIC_PUSH_KEY, SyntheticPushManager, SyntheticSource } from "./data/synthetic-source";
import { foldReason } from "../../client/src/model/fold";
import { stampManifest, WORK_ONLY } from "./mode";
import { base64UrlBytes, subscriptionBody, type CloseMatch, type OpenRequest, type PushHost, type PushManagerLike, type Shown } from "./push";
import { openProfile } from "./test/helpers";
import { clock } from "../../client/src/time";
import { Actions } from "./ui/actions";
import { approvalOf } from "./fixtures/approvals";
import { PUSH_LINE, PUSH_RECOMMEND, SEP, W } from "../../client/src/words";
import { en } from "../../client/src/words-en";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

function browser(options: { ios?: boolean; standalone?: boolean; permission?: NotificationPermission | null; answer?: NotificationPermission; manager?: PushManagerLike | null } = {}) {
  let permission = options.permission === undefined ? "default" : options.permission;
  const manager = options.manager === undefined ? new SyntheticPushManager() : options.manager;
  const asked: NotificationPermission[] = [];
  const closed: CloseMatch[] = [];
  const shown: Shown[] = [];
  const listeners = new Set<(open: OpenRequest) => void>();
  const host: PushHost = {
    ios: options.ios ?? false,
    standalone: () => options.standalone ?? false,
    permission: () => permission,
    async requestPermission() { permission = options.answer ?? "granted"; asked.push(permission); return permission; },
    manager: async () => manager,
    close: (m) => closed.push(m),
    show: (e) => shown.push(e),
    onOpen(l) { listeners.add(l); return () => listeners.delete(l); },
  };
  return { host, manager, asked, closed, shown, open: (req: OpenRequest) => listeners.forEach((l) => l(req)) };
}

async function open(source: SyntheticSource, host: PushHost, hash = "#/todos") {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: true, media: q, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} pushHost={host} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

const ALERTS = "#/settings/alerts";
const pushRow = (view: ReturnType<typeof render>) => within(view.getByTestId("setting-page")).getByTestId("push-row");
async function openPush(source: SyntheticSource, host: PushHost) {
  const view = await open(source, host, ALERTS);
  await waitFor(() => expect(pushRow(view)).toBeTruthy());
  return { view, row: () => pushRow(view), toggle: () => within(pushRow(view)).getByRole<HTMLButtonElement>("switch", { name: "알림 받기" }) };
}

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

  test("bell notices list, live arrival, pagination, retry, mark-read, sentence update and push forwarding", async () => {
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
    const lines1 = () => within(v1.getByTestId("notices")).queryAllByTestId("notice-line").map((l) => l.textContent);
    await waitFor(() => expect(lines1()).toEqual(["릴리스 노트 초안을 문서 폴더에 올렸어요.", "비밀 정보 추가 · 결제 테스트 키", "솔방울에서 탐색 툴이 실패하기 시작했어요."]));
    await waitFor(() => expect(v1.queryByTestId("bell-dot")).toBeNull());
    const at = Math.floor(Date.now() / 1000);
    act(() => s1.noticeArrives(word("6f1d2c3a-0000-4000-8000-000000000009", "회의록 요약을 목표에 붙였어요.", at)));
    await waitFor(() => expect(lines1()[0]).toBe("회의록 요약을 목표에 붙였어요."));
    expect(v1.getAllByTestId("notice")[0].textContent).toBe(`회의록 요약을 목표에 붙였어요.${clock(at)}`);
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
    const linesM = () => within(vMany.getByTestId("notices")).queryAllByTestId("notice-line").map((l) => l.textContent);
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
    await waitFor(() => expect(devPush.shown).toHaveLength(1));
    fireEvent.click(vMany.getByTestId("nav-settings"));
    fireEvent.click(within(openProfile(vMany)).getByTestId("bell"));
    await waitFor(() => expect(linesM()[0]).toBe("비밀 정보 변경 · 배포 토큰"));
    const firstLine = within(vMany.getByTestId("notices")).getAllByTestId("notice-line")[0];
    await waitFor(() => expect(firstLine.textContent).toBe("비밀 정보 변경 · 배포 토큰"));
    expect(devPush.shown[0]).toEqual({ tag: "notice:G2:6f1d2c3a-0000-4000-8000-00000000000b", body: firstLine.textContent, kind: "notice", target: "G2", navigate: "#/talk?card=G2" });
  });
});

describe("service worker & PWA manifest", () => {
  const SCOPE = "https://hub.example/app/";
  interface SwShown { readonly title: string; readonly tag: string; readonly body: string; readonly silent?: boolean; readonly lang?: string; readonly navigate?: string; readonly data: { kind?: string; target?: string; navigate?: string }; close(): void; }

  function worker(windows: { url: string; focused: boolean }[] = [], scope = SCOPE, language?: string | (() => Promise<Response>)) {
    const listeners = new Map<string, (ev: object) => void>();
    let shown: SwShown[] = [];
    const opened: string[] = [];
    const posted: unknown[] = [];
    const focused: string[] = [];
    let shows = 0;
    const registration = {
      scope,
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
    const self = { registration, clients, skipWaiting() {}, addEventListener: (t: string, l: (ev: object) => void) => listeners.set(t, l) };
    const caches = { match: async (url: string) => (!language || url !== `${scope}language` ? undefined : typeof language === "string" ? new Response(language) : language()) };
    runInNewContext(readFileSync("web/public/sw.js", "utf8"), { self, URL, console, fetch, caches });
    const dispatch = async (t: string, ev: object) => { let w: Promise<unknown> = Promise.resolve(); listeners.get(t)?.({ ...ev, waitUntil: (p: Promise<unknown>) => (w = p) }); await w; };
    return { push: (m: PushMessage | string) => dispatch("push", { data: { json: () => (typeof m === "string" ? JSON.parse(m) : m) } }), click: (n: SwShown) => dispatch("notificationclick", { notification: n }), message: (d: unknown) => dispatch("message", { data: d, source: { postMessage: (m: unknown) => posted.push(m) } }), shown: () => shown, shows: () => shows, opened, posted, focused };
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

    // Passive interruptionLevel (later digests and DND summaries) sets silent: true; urgent notifications stay audible.
    const swSilent = worker();
    await swSilent.push(show({ tag: "later-digest:1", interruptionLevel: "passive" }));
    await swSilent.push(show({ tag: "todo:urgent", interruptionLevel: "time-sensitive" }));
    expect(swSilent.shown().map((n) => [n.tag, n.silent])).toEqual([
      ["later-digest:1", true],
      ["todo:urgent", undefined],
    ]);

    // LaterDigest and DndSummary keep their title and all item lines (including English agent IDs mixed with Korean
    // titles or resolved display names) while staying silent (passive).
    const swDigest = worker();
    const mixedDigestBody = "alpha - \uC608\uC0B0\uC744 \uC2B9\uC778\uD574 \uC8FC\uC138\uC694\n\uBBFC\uC218 - \uC77C\uC815\uC744 \uD655\uC778\uD574 \uC8FC\uC138\uC694";
    const summaryBody = "Pick next week venue\n\uC608\uC0B0\uC744 \uC2B9\uC778\uD574 \uC8FC\uC138\uC694";
    await swDigest.push(
      show({
        tag: "later-digest:1700000000",
        title: "Waiting items",
        worded: true,
        body: mixedDigestBody,
        interruptionLevel: "passive",
      }),
    );
    await swDigest.push(
      show({
        tag: "dnd-summary:1700000001",
        title: "While quiet",
        worded: true,
        body: summaryBody,
        interruptionLevel: "passive",
      }),
    );
    expect(swDigest.shown().map((n) => [n.title, n.body, n.silent])).toEqual([
      ["Waiting items", `${PUSH_LINE.ask}\n${mixedDigestBody}`, true],
      ["While quiet", `${PUSH_LINE.ask}\n${summaryBody}`, true],
    ]);
  });

  test.each([
    [undefined, "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["ko", "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["xx", "ko", { PUSH_LINE, PUSH_RECOMMEND }], ["en", "en", en],
  ] as const)("with %s kept by the page, the worker speaks %s", async (kept, lang, words) => {
    const sw = worker([], SCOPE, kept);
    for (const kind of Object.keys(words.PUSH_LINE) as (keyof typeof PUSH_LINE)[]) await sw.push(show({ kind, tag: kind, recommend: "90일", body: "" }));
    expect(sw.shown().map((n) => [n.tag, n.body, n.lang])).toEqual(Object.entries(words.PUSH_LINE).map(([kind, line]) => [kind, `${line}\n${words.PUSH_RECOMMEND}${SEP}90일`, lang]));
  });

  test.each([
    ["the cache", async () => { throw new DOMException("gone", "UnknownError"); }],
    ["the kept language", async () => new Response(new ReadableStream({ start: (body) => body.error(new TypeError("cut off")) }))],
  ])("a notification still shows, in Korean, when %s cannot be read", async (_, kept) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const sw = worker([], SCOPE, kept);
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
    const sw = worker([], SCOPE, "en");
    await sw.push(show({ tag: "a", title: "Pick a release day", body: "Ship it this evening?" }));
    await sw.push(show({ tag: "b", title: "src/app.tsx changed", body: "" }));
    expect(sw.shown().map((n) => [n.title, n.body])).toEqual([["Pick a release day", "Needs decision\nShip it this evening?"], ["LINA", "Needs decision"]]);
  });

  test("an English notification shows what an approval asks for as the core words it", async () => {
    const sw = worker([], SCOPE, "en"), { text } = approvalOf("find-delete").words;
    expect(text).toMatch(/[가-힣]/);
    await sw.push(show({ tag: "a", title: text, worded: true, body: "" }));
    expect(sw.shown().map((n) => [n.title, n.body])).toEqual([[text, "Needs decision"]]);
  });

  async function inEnglish(text: string) {
    const sw = worker([], SCOPE, "en");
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
    await sw.push({ ...bare, tag: "dnd-summary:1", target: "" } as PushShowMessage);
    const at = (hash: string) => `${SCOPE}?source=synthetic${hash}`;
    const want = [at("#/talk/ag-3?card=T5"), at("#/todos?at=first"), at("#/talk/ag-1/reports/rep-1"), at("#/talk?card=T6"), at("#/todos?at=first")];
    expect(sw.shown().map((n) => [n.navigate, n.data.navigate])).toEqual(want.map((w) => [w, w]));
    for (const note of sw.shown()) await sw.click(note);
    expect(sw.opened).toEqual(want);

    // A notification the page showed itself (a notice) carries the same kind of address.
    const page = worker([{ url: `${SCOPE}#/talk/ag-1`, focused: true }]);
    await page.click({ title: "LINA", tag: "notice:G2:n1", body: "", navigate: `${SCOPE}#/talk?card=G2`, data: { kind: "notice", target: "G2", navigate: `${SCOPE}#/talk?card=G2` }, close() {} });
    expect(page.posted).toEqual([{ type: "lina-open", kind: "notice", target: "G2", hash: "#/talk?card=G2", tag: "notice:G2:n1" }]);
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
