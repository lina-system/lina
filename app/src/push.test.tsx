import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { describe, expect, test, vi } from "vitest";
import type { PushSubscriptionRequest, PushSubscriptionResult } from "./api/client";
import { App } from "./app";
import type { WriteResult } from "./data/source";
import { Store } from "./data/store";
import { SYNTHETIC_PUSH_KEY, SyntheticPushManager, SyntheticSource } from "./data/synthetic-source";
import { base64UrlBytes, subscriptionBody, type CloseMatch, type Shown, type OpenRequest, type PushHost, type PushManagerLike } from "./push";
import { clock } from "./time";
import { Actions } from "./ui/actions";

/** The browser around the row: platform, permission, a push manager (null: none) and the service worker's seams. */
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
    async requestPermission() {
      permission = options.answer ?? "granted";
      asked.push(permission);
      return permission;
    },
    manager: async () => manager,
    close: (match) => closed.push(match),
    show: (each) => shown.push(each),
    onOpen(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  return { host, manager, asked, closed, shown, open: (request: OpenRequest) => listeners.forEach((listener) => listener(request)) };
}

function setWide() {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function openBell(source: SyntheticSource, host: PushHost, hash = "#/todos") {
  setWide();
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} pushHost={host} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  fireEvent.click(view.getByTestId("bell"));
  const notices = view.getByTestId("notices");
  await waitFor(() => expect(within(notices).getByTestId("push-row")).toBeTruthy());
  return { view, row: () => within(view.getByTestId("notices")).getByTestId("push-row") };
}

describe("알림 받기", () => {
  test("push off in the core: the 알림 받기 label, no line and no switch", async () => {
    const { row } = await openBell(new SyntheticSource({ pushOff: true }), browser().host);
    expect(row().dataset.state).toBe("off");
    expect(within(row()).queryByTestId("push-line")).toBeNull();
    expect(within(row()).getByText("알림 받기")).toBeTruthy();
    expect(within(row()).queryByRole("switch")).toBeNull();
  });

  test("on iOS outside the Home Screen: how to add it, no switch, and the core is not asked", async () => {
    const source = new SyntheticSource();
    const pushKey = vi.spyOn(source, "pushKey");
    const { row } = await openBell(source, browser({ ios: true, standalone: false }).host);
    expect(row().dataset.state).toBe("home");
    expect(within(row()).getByTestId("push-line").textContent).toBe("공유 › 홈 화면에 추가 후 켤 수 있음");
    expect(within(row()).queryByRole("switch")).toBeNull();
    expect(pushKey).not.toHaveBeenCalled();
  });

  test("on iOS from the Home Screen, and on a desktop browser: the switch, off, and nothing asked on load", async () => {
    for (const device of [browser({ ios: true, standalone: true }), browser()]) {
      const { view, row } = await openBell(new SyntheticSource(), device.host);
      await waitFor(() => expect(row().dataset.state).toBe("ready"));
      expect(within(row()).getByRole("switch", { name: "알림 받기" }).getAttribute("aria-checked")).toBe("false");
      expect(within(row()).queryByTestId("push-line")).toBeNull();
      expect(device.asked).toEqual([]);
      view.unmount();
    }
  });

  test("a browser without Web Push, and notifications blocked in the browser: one line each, no switch", async () => {
    for (const [device, state, line] of [
      [browser({ manager: null }), "unsupported", "이 브라우저는 받을 수 없음"],
      [browser({ permission: null }), "unsupported", "이 브라우저는 받을 수 없음"],
      [browser({ permission: "denied" }), "blocked", "브라우저에서 알림 차단됨"],
    ] as const) {
      const { view, row } = await openBell(new SyntheticSource(), device.host);
      await waitFor(() => expect(row().dataset.state).toBe(state));
      expect(within(row()).getByTestId("push-line").textContent).toBe(line);
      expect(within(row()).queryByRole("switch")).toBeNull();
      view.unmount();
    }
  });

  test("turning it on asks once, subscribes with the core's key and sends it; off removes it in the core and unsubscribes", async () => {
    const source = new SyntheticSource();
    const device = browser();
    const subscribe = vi.spyOn(device.manager as SyntheticPushManager, "subscribe");
    const { row } = await openBell(source, device.host);
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    expect(device.asked).toEqual(["granted"]);
    expect(subscribe).toHaveBeenCalledWith({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    const held = await device.manager!.getSubscription();
    expect([...source.push.subscriptions.keys()]).toEqual([held!.endpoint]);
    expect(within(row()).getByRole("switch").getAttribute("aria-checked")).toBe("true");

    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    expect(source.push.subscriptions.size).toBe(0);
    expect(await device.manager!.getSubscription()).toBeNull();

    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    expect(device.asked).toEqual(["granted"]);
  });

  test("permission refused at the prompt: the blocked line, nothing subscribed", async () => {
    const source = new SyntheticSource();
    const device = browser({ answer: "denied" });
    const { row } = await openBell(source, device.host);
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("blocked"));
    expect(source.push.subscriptions.size).toBe(0);
    expect(await device.manager!.getSubscription()).toBeNull();
  });

  test("a later visit sends a subscription whose endpoint changed, without asking", async () => {
    const source = new SyntheticSource();
    const device = browser({ permission: "granted" });
    const first = await device.manager!.subscribe({ userVisibleOnly: true, applicationServerKey: base64UrlBytes(SYNTHETIC_PUSH_KEY) });
    source.push.subscriptions.set(first.endpoint, subscriptionBody(first)!);
    (device.manager as SyntheticPushManager).rotate();
    const changed = await device.manager!.getSubscription();
    const { row } = await openBell(source, device.host);
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    expect(source.push.subscriptions.has(changed!.endpoint)).toBe(true);
    expect(changed!.endpoint).not.toBe(first.endpoint);
    expect(device.asked).toEqual([]);
  });

  test("a subscription the core refuses is dropped again, and the row says it did not turn on", async () => {
    class Refusing extends SyntheticSource {
      override async savePushSubscription(): Promise<WriteResult<PushSubscriptionResult>> {
        return { ok: false, status: 429, detail: "too many writes" };
      }
    }
    const device = browser();
    const { row } = await openBell(new Refusing(), device.host);
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(within(row()).getByTestId("push-error").textContent).toBe("켜지 못함"));
    expect(row().dataset.state).toBe("ready");
    expect(await device.manager!.getSubscription()).toBeNull();
  });

  test("the core's checks hold for the synthetic core too: an endpoint on an unknown host is refused", async () => {
    const source = new SyntheticSource();
    const body: PushSubscriptionRequest = { endpoint: "https://push.example.com/x", keys: { p256dh: `B${"A".repeat(86)}`, auth: "A".repeat(22) } };
    expect(await source.savePushSubscription(body)).toMatchObject({ ok: false, status: 400 });
    expect(await new SyntheticSource({ pushOff: true }).savePushSubscription({ ...body, endpoint: "https://fcm.googleapis.com/fcm/send/x" })).toMatchObject({ ok: false, status: 503 });
  });
});

describe("notifications on this device", () => {

  test("an answer closes the decision's notification here once the core took it", async () => {
    const source = new SyntheticSource();
    const closed: CloseMatch[] = [];
    const actions = new Actions(new Store(source), () => {}, globalThis, (match) => closed.push(match));
    actions.answer("d1", { kind: "item", id: "T2" }, { text: "네, 오늘 해요" });
    expect(closed).toEqual([]);
    actions.endToast();
    await waitFor(() => expect(closed).toEqual([{ tags: ["blocked:T2"], prefixes: ["ask:T2:", "question:T2:"] }]));
    actions.answer("d2", { kind: "card", id: "k-102-ask" }, { text: "그렇게 해요" });
    actions.endToast();
    await waitFor(() => expect(closed).toEqual([{ tags: ["blocked:T2"], prefixes: ["ask:T2:", "question:T2:"] }, { tags: ["blocked:k-102-ask"], prefixes: ["ask:k-102-ask:", "question:k-102-ask:"] }]));
  });

  test("a notification chosen while the app is open takes the window to the chat that holds the card", async () => {
    const device = browser();
    const source = new SyntheticSource();
    await openBell(source, device.host, "#/todos");
    const chatOf = (id: string) => {
      const row = source.scene.rows.find((each) => each.id === id)!;
      return `#/talk/${row.kind === "todo" ? row.agent : (row.doer ?? row.agent)}`;
    };
    for (const [request, hash] of [
      [{ kind: "ask", target: "T2", hash: "#/todos", tag: "ask:T2:1" }, chatOf("T2")],
      [{ kind: "reply", target: "T11", hash: "#/items/T11", tag: "reply:T11:n1" }, chatOf("T11")],
      [{ kind: "reply", target: "G2", hash: "#/items/G2", tag: "reply:G2:n1" }, chatOf("G2")],
      [{ kind: "blocked", target: "k-101", hash: "#/items/k-101", tag: "blocked:k-101" }, chatOf("k-101")],
      [{ kind: "question", target: "k-102-ask", hash: "#/items/k-102-ask", tag: "question:k-102-ask:7" }, chatOf("k-102-ask")],
      [{ kind: "ask", target: "gone", hash: "#/todos", tag: "ask:gone:1" }, `#/talk/${source.scene.agents.agents[0].id}`],
    ] as const) {
      await act(async () => device.open(request));
      expect(window.location.hash).toBe(hash);
    }
  });
});

describe("the bell's notices", () => {
  const word = (id: string, sentence: string, at: number) => ({ id, agent: "a-1", kind: "word" as const, sentence, data: null, item_id: "G1", at });
  const manyNotices = (count: number, now: number) => Array.from({ length: count }, (_, index) => ({ ...word(`6f1d2c3a-0000-4000-8000-${String(count - index).padStart(12, "0")}`, `기록 ${count - index}`, now - index), read: false }));
  const atEnd = (element: HTMLElement) => {
    let top = 0;
    Object.defineProperty(element, "scrollHeight", { configurable: true, get: () => 2000 });
    Object.defineProperty(element, "clientHeight", { configurable: true, get: () => 400 });
    Object.defineProperty(element, "scrollTop", { configurable: true, get: () => top, set: (value: number) => (top = value) });
    element.scrollTop = 1600;
    fireEvent.scroll(element);
  };

  test("the bell opens the notices newest first: each row its line and its time", async () => {
    const source = new SyntheticSource();
    const { view } = await openBell(source, browser().host);
    const lines = () => within(view.getByTestId("notices")).queryAllByTestId("notice-line").map((line) => line.textContent);
    await waitFor(() => expect(lines()).toEqual(["릴리스 노트 초안을 문서 폴더에 올렸어요.", "비밀 정보 추가 · 결제 테스트 키", "솔방울에서 탐색 도구가 실패하기 시작했어요."]));
    const at = Math.floor(Date.now() / 1000);
    act(() => source.noticeArrives(word("6f1d2c3a-0000-4000-8000-000000000009", "회의록 요약을 목표에 붙였어요.", at)));
    await waitFor(() => expect(lines()[0]).toBe("회의록 요약을 목표에 붙였어요."));
    expect(view.getAllByTestId("notice")[0].textContent).toBe(`회의록 요약을 목표에 붙였어요.${clock(at)}`);
  });

  test("a dot shows on the bell while one is unread: opening the list marks them read, a new one brings it back", async () => {
    const source = new SyntheticSource();
    setWide();
    window.history.replaceState(null, "", "/app/#/todos");
    const view = render(<App store={new Store(source)} pushHost={browser().host} />);
    await waitFor(() => expect(view.getByTestId("bell-dot")).toBeTruthy());
    fireEvent.click(view.getByTestId("bell"));
    await waitFor(() => expect(view.queryByTestId("bell-dot")).toBeNull());
    expect(source.scene.notices.every((notice) => notice.read)).toBe(true);
    act(() => source.noticeArrives(word("6f1d2c3a-0000-4000-8000-00000000000a", "테스트 결과를 정리했어요.", Math.floor(Date.now() / 1000))));
    await waitFor(() => expect(view.getByTestId("bell-dot")).toBeTruthy());
  });

  test("a failed read of the notices offers 다시 시도 in the head, which brings the list and its dot back", async () => {
    const source = new SyntheticSource();
    const read = source.read.bind(source);
    let failing = true;
    source.read = ((name, id) => (failing && name === "notices" ? Promise.resolve({ kind: "failed", offline: false, at: 0 }) : read(name, id))) as typeof source.read;
    setWide();
    window.history.replaceState(null, "", "/app/#/todos");
    const view = render(<App store={new Store(source)} pushHost={browser().host} />);
    await waitFor(() => expect(view.getByTestId("read-again")).toBeTruthy());
    expect(view.queryByTestId("bell-dot")).toBeNull();
    failing = false;
    fireEvent.click(view.getByTestId("read-again"));
    await waitFor(() => expect(view.getByTestId("bell-dot")).toBeTruthy());
    expect(view.queryByTestId("read-again")).toBeNull();
  });

  test("opening the list marks read through the newest one it shows, including notices older than that page, and a notice that arrives while it is open waits for the next opening", async () => {
    const source = new SyntheticSource();
    const now = source.scene.notices[0].at;
    source.scene.notices.splice(0, source.scene.notices.length, ...manyNotices(120, now));
    const newest = source.scene.notices[0].id;
    const through = vi.spyOn(source, "markNoticesRead");
    const one = vi.spyOn(source, "markNoticeRead");
    const { view } = await openBell(source, browser().host);
    const lines = () => within(view.getByTestId("notices")).queryAllByTestId("notice-line").map((line) => line.textContent);
    await waitFor(() => expect(lines()).toHaveLength(100));
    expect(lines()[0]).toBe("기록 120");
    expect(lines()).not.toContain("기록 1");
    await waitFor(() => expect(view.queryByTestId("bell-dot")).toBeNull());
    expect(through.mock.calls.map((call) => call[0])).toEqual([newest]);
    expect(one).not.toHaveBeenCalled();
    expect(source.scene.notices.every((notice) => notice.read)).toBe(true);
    expect(within(view.getByTestId("notices")).queryByRole("button", { name: "모두 읽음" })).toBeNull();
    const arrived = "6f1d2c3a-0000-4000-8000-000000000121";
    act(() => source.noticeArrives(word(arrived, "새 기록이 도착했어요.", now + 1)));
    await waitFor(() => expect(lines()[0]).toBe("새 기록이 도착했어요."));
    expect(view.getAllByTestId("notice")[0].querySelector(".notice-dot")?.classList.contains("is-unread")).toBe(true);
    await waitFor(() => expect(view.getByTestId("bell-dot")).toBeTruthy());
    expect(through).toHaveBeenCalledTimes(1);
    fireEvent.click(view.getByTestId("bell"));
    expect(view.queryByTestId("notices")).toBeNull();
    fireEvent.click(view.getByTestId("bell"));
    await waitFor(() => expect(view.queryByTestId("bell-dot")).toBeNull());
    expect(through.mock.calls.map((call) => call[0])).toEqual([newest, arrived]);
    expect(source.scene.notices.find((notice) => notice.id === arrived)?.read).toBe(true);
  });

  test("scrolling to the end of the list reads the next older 100", async () => {
    const source = new SyntheticSource();
    const now = source.scene.notices[0].at;
    source.scene.notices.splice(0, source.scene.notices.length, ...manyNotices(150, now));
    const through = vi.spyOn(source, "markNoticesRead");
    const { view } = await openBell(source, browser().host);
    const lines = () => within(view.getByTestId("notices")).queryAllByTestId("notice-line").map((line) => line.textContent);
    await waitFor(() => expect(lines()).toHaveLength(100));
    await waitFor(() => expect(view.queryByTestId("bell-dot")).toBeNull());
    atEnd(view.getByTestId("notices"));
    await waitFor(() => expect(lines()).toHaveLength(150));
    expect(lines().at(-1)).toBe("기록 1");
    fireEvent.click(view.getByTestId("bell"));
    expect(view.queryByTestId("notices")).toBeNull();
    fireEvent.click(view.getByTestId("bell"));
    await waitFor(() => expect(lines()).toHaveLength(100));
    atEnd(view.getByTestId("notices"));
    await waitFor(() => expect(lines()).toHaveLength(150));
    expect(lines().at(-1)).toBe("기록 1");
    expect(through).toHaveBeenCalledTimes(2);
  });

  test("a sentence that arrives for a notice on an older page replaces that row's line", async () => {
    const source = new SyntheticSource();
    const now = source.scene.notices[0].at;
    const notices = manyNotices(150, now);
    source.scene.notices.splice(0, source.scene.notices.length, ...notices);
    const oldest = source.scene.notices[source.scene.notices.length - 1];
    oldest.sentence = "";
    oldest.kind = "secret_write";
    oldest.data = { action: "add", title: "결제 키", vault: "작업" };
    const { view } = await openBell(source, browser().host);
    const lines = () => within(view.getByTestId("notices")).queryAllByTestId("notice-line").map((line) => line.textContent);
    await waitFor(() => expect(lines()).toHaveLength(100));
    await waitFor(() => expect(view.queryByTestId("bell-dot")).toBeNull());
    atEnd(view.getByTestId("notices"));
    await waitFor(() => expect(lines().at(-1)).toBe("비밀 정보 추가 · 결제 키"));
    act(() => source.noticeSentence(oldest.id, "결제 키를 보관함에 넣었어요."));
    await waitFor(() => expect(lines().at(-1)).toBe("결제 키를 보관함에 넣었어요."));
  });

  test("with push on, a new notice is shown on the device with the same line as its row; one already there is not", async () => {
    const source = new SyntheticSource();
    const device = browser();
    const { view, row } = await openBell(source, device.host);
    await waitFor(() => expect(row().dataset.state).toBe("ready"));
    fireEvent.click(within(row()).getByRole("switch", { name: "알림 받기" }));
    await waitFor(() => expect(row().dataset.state).toBe("on"));
    act(() => source.noticeArrives({ id: "6f1d2c3a-0000-4000-8000-00000000000b", agent: "a-2", kind: "secret_write", sentence: "", data: { action: "change", title: "배포 토큰", vault: "작업" }, item_id: "G2", at: Math.floor(Date.now() / 1000) }));
    await waitFor(() => expect(device.shown).toHaveLength(1));
    const first = within(view.getByTestId("notices")).getAllByTestId("notice-line")[0];
    await waitFor(() => expect(first.textContent).toBe("비밀 정보 변경 · 배포 토큰"));
    expect(device.shown[0]).toEqual({ tag: "notice:G2:6f1d2c3a-0000-4000-8000-00000000000b", body: first.textContent, kind: "notice", target: "G2" });
  });
});
