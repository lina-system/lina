import { act, cleanup, fireEvent, render, waitFor, within, type RenderResult } from "@testing-library/preact";
import { render as preactRender } from "preact";
import { useState } from "preact/hooks";
import { afterEach, describe, expect, test, vi } from "vitest";
import { ITEMS_PATH, routePath, BOARD_BASE, type TalkSearch } from "../../client/src/api/client";
import { App } from "./app";
import { Boot } from "./boot";
import { HttpSource, type AppLabel } from "../../client/src/data/http-source";
import { LIVE_SETTLE_MS } from "../../client/src/data/live";
import type { ReadResult, ReportImage } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { TOKEN_KEY } from "../../client/src/data/token";
import { generateScene, SYNTHETIC_OWNER, SYNTHETIC_SEED, type SettingsScene } from "./fixtures/synthetic";
import { KoreanInput } from "./korean-input";
import type { CardRow } from "../../client/src/model";
import type { OpenRequest, PushHost } from "./push";
import { FAKE_TIMERS, openProfile, setWide } from "./test/helpers";
import { dateClock } from "../../client/src/time";
import { AgentMark, cardTime, Ctx, type AppContext } from "./ui/parts";
import { W } from "../../client/src/words";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  localStorage.removeItem(TOKEN_KEY);
  document.body.innerHTML = "";
});

class FakeSocket { constructor(readonly url: string) {} close() {} }
const openSynth = async (hash: string, wide: boolean, label?: AppLabel | null) => {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
  const view = render(label === undefined ? <App store={store} /> : <App store={store} label={label} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
};

describe("boot error boundary & token entry", () => {
  test("boot restarts once with a fresh ETag-free source on draw throw, then renders draw-failed line", async () => {
    localStorage.setItem(TOKEN_KEY, "token-a");
    window.history.replaceState(null, "", "/app/#/inbox");
    const AGENTS_PATH = routePath("agents");
    const requests: { url: string; ifNoneMatch: string | null }[] = [];
    const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const ifNoneMatch = new Headers(init?.headers).get("If-None-Match");
      requests.push({ url, ifNoneMatch });
      const body = url.split("?")[0] === ITEMS_PATH ? { items: [] } : url === AGENTS_PATH ? { agents: [{ id: "agent-a" }] } : null;
      if (!body) return new Response(null, { status: 404 });
      const etag = `"etag-${url}"`;
      return ifNoneMatch === etag ? new Response(null, { status: 304 }) : new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json", ETag: etag } });
    }) as typeof fetch;
    let restart: number | null = null;
    vi.spyOn(console, "error").mockImplementation(() => { restart ??= requests.length; });
    const sources = vi.fn(() => new HttpSource("web", { fetch: fetchImpl, token: () => "token-a", webSocket: FakeSocket as unknown as new (url: string) => WebSocket }));
    const view = render(<Boot source={sources} label={null} />);
    await waitFor(() => expect(requests.slice(restart ?? requests.length).some((r) => r.url === AGENTS_PATH)).toBe(true));
    expect(requests.slice(restart ?? requests.length).filter((r) => r.ifNoneMatch !== null)).toEqual([]);
    expect(sources).toHaveBeenCalledTimes(2);
    const frame = await view.findByTestId("draw-failed");
    expect(frame.textContent).toBe("undefined is not iterable (cannot read property Symbol(Symbol.iterator))");
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-a");
    expect(sources).toHaveBeenCalledTimes(2);
    expect(requests.filter((r) => r.ifNoneMatch !== null)).toEqual([]);
  });

  test("token entry screen: missing token, storage quota error, unsendable entry & kept unsendable token", async () => {
    const http = (fetchFn: typeof fetch) => new Store(new HttpSource("web", { fetch: fetchFn, webSocket: FakeSocket as unknown as new (url: string) => WebSocket }));
    const noopFetch = vi.fn() as unknown as typeof fetch;
    const v0 = render(<App store={http(noopFetch)} />);
    expect(v0.getByTestId("token-entry")).toBeTruthy();
    expect(v0.getByLabelText("앱 토큰").getAttribute("placeholder")).toBe("앱 토큰");
    expect(v0.queryByTestId("sidebar")).toBeNull();
    expect(noopFetch).not.toHaveBeenCalled();
    v0.unmount();

    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("quota"); });
    const vQ = render(<App store={http(noopFetch)} />);
    fireEvent.input(vQ.getByLabelText("앱 토큰"), { target: { value: "secret-token" } });
    fireEvent.click(vQ.getByRole("button", { name: "들어가기" }));
    expect(vQ.getByRole("alert").textContent).toBe(W.appTokenUnkept);
    expect(vQ.queryByTestId("sidebar")).toBeNull();
    expect(noopFetch).not.toHaveBeenCalled();
    expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
    vi.restoreAllMocks();
    vQ.unmount();

    const UNSENDABLE = ["한글토큰", "ok\u200b", "ok\u201c"];
    const vU = render(<App store={http(noopFetch)} />);
    for (const t of UNSENDABLE) {
      fireEvent.input(vU.getByLabelText("앱 토큰"), { target: { value: t } });
      fireEvent.click(vU.getByRole("button", { name: "들어가기" }));
      expect(vU.getByRole("alert").textContent).toBe(W.appTokenRefused);
      expect(vU.queryByTestId("sidebar")).toBeNull();
      expect(vU.queryByText(W.offline)).toBeNull();
      expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
    }
    expect(noopFetch).not.toHaveBeenCalled();
    vU.unmount();

    const hdrFetch = vi.fn(async (_i: RequestInfo | URL, init?: RequestInit) => {
      const token = new Headers(init?.headers).get("X-Lina-Token") ?? "";
      for (let i = 0; i < token.length; i++) if (token.charCodeAt(i) > 0xff) throw new TypeError("String contains non ISO-8859-1 code point");
      return new Response(null, { status: 401 });
    });
    for (const t of UNSENDABLE) {
      cleanup();
      localStorage.setItem(TOKEN_KEY, t);
      const vK = render(<App store={http(hdrFetch as typeof fetch)} />);
      await waitFor(() => expect(vK.getByTestId("token-entry")).toBeTruthy());
      expect(vK.getByRole("alert").textContent).toBe(W.appTokenRefused);
      expect(vK.queryByText(W.offline)).toBeNull();
    }
  });
});

describe("first screen, notifications, freshness, chrome & install label", () => {
  const SCENE_NOW = 1_800_000_000;
  const baseScene = () => generateScene(SYNTHETIC_SEED, { now: SCENE_NOW });
  const mountSettings = (settings: SettingsScene): RenderResult => {
    setWide(true);
    window.history.replaceState(null, "", "/app/");
    return render(<App store={new Store(new SyntheticSource({ scene: { ...baseScene(), settings } }))} />);
  };

  test("an installed phone leaves swipe handling to the OS and restores both Home offsets on back", async () => {
    vi.stubGlobal("innerWidth", 390);
    vi.stubGlobal("matchMedia", (media: string) => ({ matches: media === "(display-mode: standalone)", media, addEventListener() {}, removeEventListener() {} }));
    window.history.replaceState(null, "", "/app/#/talk");
    const view = render(<App store={new Store(new SyntheticSource())} />);
    const rail = view.container.querySelector<HTMLElement>(".phone-main")!;
    rail.scrollLeft = 12;
    rail.scrollTop = 137;
    fireEvent.click((await view.findByTestId("goal-talk-0")).querySelector("a")!);
    await view.findByTestId("agent-talk");
    const start = { clientX: 32, clientY: 50 };
    const end = { clientX: 188, clientY: 50 };
    fireEvent.touchStart(document, { touches: [start], changedTouches: [start] });
    fireEvent.touchMove(document, { touches: [end], changedTouches: [end] });
    fireEvent.touchEnd(document, { changedTouches: [end] });
    expect(view.container.querySelector(".swipe-preview")).toBeNull();
    expect(view.getByTestId("agent-talk")).toBeTruthy();
    window.history.back();
    await view.findByTestId("goal-list");
    const restored = view.container.querySelector<HTMLElement>(".phone-main")!;
    expect([restored.scrollLeft, restored.scrollTop]).toEqual([12, 137]);
  });

  test("first screen picks named/first agent, renders owner avatar/letter/fallback, and routes phone/notice opens", async () => {
    const scene = baseScene(), first = scene.agents.agents[0].id, named = scene.agents.agents[1].id;
    const vN = mountSettings({ ...scene.settings, linaAgent: named });
    await waitFor(() => expect(vN.container.querySelector(".goal-agent [aria-current=page]")?.getAttribute("href")).toBe(`#/talk/${named}`));
    fireEvent.click(vN.getByTestId("nav-settings"));
    const person = vN.getByTestId("person");
    expect(person.querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
    await waitFor(() => { const s = person.querySelector("img")?.getAttribute("src") ?? ""; expect(s.startsWith("data:") || s.startsWith("blob:")).toBe(true); });
    expect(person.querySelector("img")?.getAttribute("src")).not.toContain(BOARD_BASE);
    expect(person.querySelector(".mark")?.textContent).toBe(Array.from(SYNTHETIC_OWNER.name)[0]);
    vN.unmount();

    const { linaAgent: _l, ...unnamed } = scene.settings;
    for (const s of [unnamed, { ...scene.settings, linaAgent: `${first}-absent` }]) {
      const v = mountSettings(s);
      await waitFor(() => expect(v.container.querySelector(".goal-agent [aria-current=page]")?.getAttribute("href")).toBe(`#/talk/${first}`));
      v.unmount();
    }
    const { personPicture: _p, ...nameOnly } = scene.settings;
    const vNoPic = mountSettings(nameOnly);
    await waitFor(() => expect(vNoPic.container.querySelector(".goal-agent [aria-current=page]")?.getAttribute("href")).toBe(`#/talk/${first}`));
    fireEvent.click(vNoPic.getByTestId("nav-settings"));
    expect(vNoPic.getByTestId("person").querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
    expect(vNoPic.getByTestId("person").querySelector(".mark")?.textContent).toBe(Array.from(SYNTHETIC_OWNER.name)[0]);
    expect(vNoPic.getByTestId("person").querySelector("img")).toBeNull();
    vNoPic.unmount();

    const { personName: _pn, personPicture: _pp, ...plain } = scene.settings;
    const vPlain = mountSettings(plain);
    await waitFor(() => expect(vPlain.container.querySelector(".goal-agent [aria-current=page]")?.getAttribute("href")).toBe(`#/talk/${first}`));
    fireEvent.click(vPlain.getByTestId("nav-settings"));
    expect(vPlain.getByTestId("person").querySelector(".mark")?.textContent).toBe(Array.from(W.me)[0]);
    expect(vPlain.getByTestId("person").querySelector(".one-line")?.textContent).toBe(W.me);
    expect(vPlain.getByTestId("person").querySelector("img")).toBeNull();
    vPlain.unmount();

    setWide(false);
    window.history.replaceState(null, "", "/app/");
    let choose: (req: OpenRequest) => void = () => {};
    const host: PushHost = { ios: false, standalone: () => false, permission: () => null, requestPermission: async () => "denied", manager: async () => null, badge: null, close() {}, onOpen: (l) => ((choose = l), () => {}) };
    const probe = new SyntheticSource();
    const agents = await probe.read("agents"), items = await probe.read("items");
    if (agents.kind !== "data" || items.kind !== "data") throw new Error("no synthetic read");
    const firstId = agents.data.agents[0].id;
    const vPhone = render(<App store={new Store(new SyntheticSource())} pushHost={host} />);
    await waitFor(() => expect(vPhone.getAllByTestId("talk-name-line").length).toBeGreaterThan(0));
    expect(window.location.hash).not.toContain("#/talk/");
    expect(vPhone.queryByTestId("agent-talk")).toBeNull();
    expect(vPhone.queryByTestId("tabs")).toBeNull();
    expect(vPhone.getByTestId("tab-bar")).toBeTruthy();
    const card = items.data.items.find((it) => it.kind === "task" && (it.doer ?? it.agent) !== firstId)!;
    if (card.kind !== "task") throw new Error("no task");
    await act(async () => choose({ kind: "blocked", target: card.id, hash: `#/talk?card=${card.id}`, tag: `blocked:${card.id}` }));
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${card.doer ?? card.agent}?card=${card.id}`));
    vPhone.unmount();

    const waitItem = items.data.items.find((it) => it.kind === "todo" && it.on_person && it.agent !== firstId)!;
    window.history.replaceState(null, "", `/app/#/talk?card=${waitItem.id}`);
    const vWait = render(<App store={new Store(new SyntheticSource())} pushHost={host} />);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${waitItem.agent}?card=${waitItem.id}`));
    vWait.unmount();

    const nSrc = new SyntheticSource();
    const notice = nSrc.scene.notices.find((e) => e.item_id === "G2")!, goal = nSrc.scene.rows.find((r) => r.id === "G2")!;
    expect(goal.agent).not.toBe(nSrc.scene.agents.agents[0].id);
    window.history.replaceState(null, "", `/app/#/talk?card=${notice.item_id}`);
    render(<App store={new Store(nSrc)} pushHost={host} />);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${goal.agent}?card=G2`));
  });

  test("freshness line shows 연결 중 until stream opens, then 갱신 지연 only after settle time", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    setWide(true);
    window.history.replaceState(null, "", "/app/#/todos");
    const sDown = new SyntheticSource({ live: "down" });
    const v1 = render(<App store={new Store(sDown)} />);
    const line = () => v1.queryByTestId("freshness-line")?.textContent ?? "";
    const seen = [line()];
    const obs = new MutationObserver(() => { if (seen.at(-1) !== line()) seen.push(line()); });
    obs.observe(v1.container, { subtree: true, childList: true, characterData: true });
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(v1.getByTestId("freshness-line").textContent).toBe("연결 중");
    await act(async () => { await vi.advanceTimersByTimeAsync(2_500); });
    sDown.setStreamDown(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS * 4); });
    obs.disconnect();
    expect(v1.getByTestId("freshness-line").textContent).toBe("");
    expect(seen.filter((w) => w !== "불러오는 중")).toEqual(["연결 중", ""]);
    v1.unmount();

    const sLive = new SyntheticSource();
    const v2 = render(<App store={new Store(sLive)} />);
    await act(async () => { await vi.advanceTimersByTimeAsync(100); });
    expect(v2.getByTestId("freshness-line").textContent).toBe("");
    sLive.setStreamDown(true);
    await act(async () => sLive.dropStreams());
    await act(async () => { await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS - 1); });
    expect(v2.getByTestId("freshness-line").textContent).toBe("");
    await act(async () => { await vi.advanceTimersByTimeAsync(1); });
    expect(v2.getByTestId("freshness-line").textContent).toBe("갱신 지연");
    expect(v2.getByTestId("connection-banner").textContent).toContain("실시간 연결을 다시 잇는 중");
    expect(v2.getAllByTestId("todo-row").length).toBeGreaterThan(0);
    sLive.setStreamDown(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS * 4); });
    expect(v2.queryByTestId("connection-banner")).toBeNull();
  });

  test("tab-root heads and install-label placement across narrow and wide viewports", async () => {
    const vChat = await openSynth("#/talk/ag-1", false);
    const bar = vChat.container.querySelector(".navbar") as HTMLElement;
    const back = within(bar).getByRole("button", { name: "뒤로" });
    expect(back.textContent).toBe("");
    expect(back.querySelector("svg")).not.toBeNull();
    expect(bar.firstElementChild).toBe(back);
    expect(within(bar).getByTestId("talk-panel").getAttribute("aria-pressed")).toBe("false");
    expect(within(bar).queryByTestId("bell")).toBeNull();
    expect(within(bar).queryByTestId("menu")).toBeNull();
    vChat.unmount();

    const vList = await openSynth("#/talk", false);
    expect(vList.queryByTestId("back")).toBeNull();
    expect(vList.getByTestId("screen-title").textContent).toBe(W.home);
    expect(vList.queryByTestId("person")).toBeNull();
    expect(vList.getByTestId("chat-search")).toBeTruthy();
    fireEvent.click(vList.getByTestId("nav-settings"));
    expect(within(openProfile(vList)).getByTestId("bell")).toBeTruthy();
    vList.unmount();

    const vWideTodo = await openSynth("#/todos", true);
    expect(within(vWideTodo.container.querySelector(".toolbar") as HTMLElement).getByTestId("screen-title").textContent).toBe("내 할 일");
    vWideTodo.unmount();

    const chipIn = (el: Element) => { const c = el.querySelector<HTMLElement>("[data-testid=install-label]")!; expect(c, "chip in the head").toBeTruthy(); return c; };
    for (const hash of ["#/todos", "#/settings", "#/talk/ag-1"]) {
      const v = await openSynth(hash, true, { text: "시험 사본", kind: "test" });
      const chip = chipIn(v.container.querySelector(".content > .toolbar .toolbar-tools")!);
      expect(chip.textContent, hash).toBe("시험 사본");
      expect(chip.classList.contains("is-test"), hash).toBe(true);
      expect(v.getAllByTestId("install-label"), hash).toHaveLength(1);
      v.unmount();
    }
    for (const hash of ["#/talk", "#/settings", "#/todos", "#/items/T4"]) {
      const v = await openSynth(hash, false, { text: "실제 · 읽기 전용", kind: "real" });
      const chip = chipIn(v.container.querySelector(".navbar")!);
      expect(chip.textContent, hash).toBe("실제 · 읽기 전용");
      expect(chip.classList.contains("is-test"), hash).toBe(false);
      expect(v.getAllByTestId("install-label"), hash).toHaveLength(1);
      v.unmount();
    }
    const vNeutral = await openSynth("#/todos", false, { text: "사본", kind: null });
    expect(vNeutral.getByTestId("install-label").className).toBe("install-label");
    vNeutral.unmount();
    for (const wide of [false, true]) {
      const vNone = await openSynth("#/items/T4", wide, null);
      expect(vNone.queryByTestId("install-label")).toBeNull();
      expect(vNone.container.querySelector(".install-label")).toBeNull();
      vNone.unmount();
    }
  });

  test("Control+K opens search from initial sidebar draw and shows 결과 없음 on miss", async () => {
    setWide(false);
    window.history.replaceState(null, "", "/app/#/talk");
    const root1 = document.body.appendChild(document.createElement("div"));
    const drawn = new Promise<void>((resolve) => {
      const observer = new MutationObserver(() => {
        if (!root1.querySelector("[data-testid=sidebar]")) return;
        observer.disconnect();
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
        resolve();
      });
      observer.observe(root1, { childList: true, subtree: true });
    });
    preactRender(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />, root1);
    await drawn;
    await waitFor(() => expect(document.querySelector("[data-testid=search-palette]")).not.toBeNull());
    preactRender(null, root1);
    window.history.replaceState(null, "", "/app/#/talk");
    root1.remove();

    const root2 = document.body.appendChild(document.createElement("div"));
    preactRender(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />, root2);
    await waitFor(() => expect(root2.querySelector("[data-testid=sidebar]")).not.toBeNull());
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }));
    await waitFor(() => expect(document.querySelector("[data-testid=search-palette]")).not.toBeNull());
    expect(document.querySelector("[data-testid=search-none]")).toBeNull();
    const field = document.querySelector<HTMLInputElement>("[data-testid=search-palette] input")!;
    field.value = "zzzz-no-such-title";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    await waitFor(() => expect(document.querySelector("[data-testid=search-none]")?.textContent).toBe("결과 없음"));
    expect(document.querySelectorAll("[data-testid=search-row]")).toHaveLength(0);
    preactRender(null, root2);
    root2.remove();
  });
});

describe("KoreanInput, cardTime & AgentMark", () => {
  test("KoreanInput handles Hangul composition, single commit, multiline Enter/Shift+Enter & auto-height", () => {
    function Host() {
      const [value, setValue] = useState(""), [tick, setTick] = useState(0);
      return <div><button type="button" onClick={() => setTick((n) => n + 1)}>tick {tick}</button><KoreanInput label="Note" value={value} onValue={setValue} /><output>{value}</output></div>;
    }
    const v1 = render(<Host />), inp1 = v1.getByRole("textbox", { name: "Note" }) as HTMLInputElement;
    fireEvent.compositionStart(inp1);
    inp1.value = "ㅎ";
    fireEvent.input(inp1, { data: "ㅎ", inputType: "insertCompositionText", isComposing: true });
    fireEvent.click(v1.getByRole("button", { name: /tick/ }));
    expect(inp1.value).toBe("ㅎ");
    expect(v1.container.querySelector("output")?.textContent).toBe("");
    inp1.value = "한";
    fireEvent.compositionEnd(inp1, { data: "한" });
    fireEvent.input(inp1, { data: "한", inputType: "insertText", isComposing: false });
    expect([inp1.value, v1.container.querySelector("output")?.textContent]).toEqual(["한", "한"]);
    v1.unmount();

    const v2 = render(<Host />), inp2 = v2.getByRole("textbox", { name: "Note" }) as HTMLInputElement;
    inp2.value = "한글";
    fireEvent.input(inp2, { data: "한글", inputType: "insertText", isComposing: false });
    fireEvent.input(inp2, { data: "한글", inputType: "insertText", isComposing: false });
    expect(v2.container.querySelector("output")?.textContent).toBe("한글");
    v2.unmount();

    const vIme = render(<Host />), inpIme = vIme.getByRole("textbox", { name: "Note" }) as HTMLInputElement;
    fireEvent.compositionStart(inpIme);
    inpIme.value = "한";
    fireEvent.keyDown(inpIme, { key: "Enter", keyCode: 229, isComposing: true });
    expect([inpIme.value, vIme.container.querySelector("output")?.textContent]).toEqual(["한", ""]);
    vIme.unmount();

    function Field({ sent }: { sent: string[] }) {
      const [value, setValue] = useState("");
      return <KoreanInput label="Note" value={value} onValue={setValue} onEnter={() => sent.push(value)} multiline />;
    }
    const sent: string[] = [];
    const vM = render(<Field sent={sent} />), fld = vM.getByRole("textbox", { name: "Note" }) as HTMLTextAreaElement;
    expect(fld.tagName).toBe("TEXTAREA");
    fireEvent.compositionStart(fld);
    fld.value = "한";
    expect(fireEvent.keyDown(fld, { key: "Enter", keyCode: 229, isComposing: true })).toBe(true);
    expect(sent).toEqual([]);
    fireEvent.compositionEnd(fld, { data: "한" });
    expect(fireEvent.keyDown(fld, { key: "Enter", shiftKey: true })).toBe(true);
    expect(sent).toEqual([]);
    fld.value = "한\n줄";
    fireEvent.input(fld);
    expect(fireEvent.keyDown(fld, { key: "Enter" })).toBe(false);
    expect(sent).toEqual(["한\n줄"]);
    Object.defineProperty(fld, "scrollHeight", { configurable: true, get: () => fld.value.split("\n").length * 20 });
    fld.value = "하나\n둘\n셋";
    fireEvent.input(fld);
    expect(fld.style.height).toBe("60px");
    fld.value = "하나";
    fireEvent.input(fld);
    expect(fld.style.height).toBe("20px");
  });

  test("cardTime omits planned rows & AgentMark deduplicates and releases pictures", async () => {
    const base: CardRow = { key: "card:x", kind: "card", work: "code", id: "x", href: "#/items/x", title: null, name: "코드 작업", agent: null, state: "planned", reason: null, startedAt: null, stateAt: 1_000, endedAt: null, now: null };
    expect(cardTime(base, 1_000 + 30 * 60)).toBe("");
    expect(cardTime({ ...base, startedAt: 500 }, 1_000 + 30 * 60)).toBe("");
    expect(cardTime({ ...base, state: "in_progress", startedAt: 1_000, stateAt: null }, 1_000 + 30 * 60)).toBe("30분 전 시작");

    const core = () => {
      const read: string[] = [], released: string[] = [];
      const picture = async (path: string): Promise<ReportImage> => { read.push(path); const url = `blob:picture-${read.length}`; return { ok: true, url, release: () => released.push(url) }; };
      return { read, released, source: { picture } };
    };
    const marks = (source: ReturnType<typeof core>["source"], agent: string, count: number) => {
      const app = { model: { agents: [{ id: agent, avatar: true, index: 0, face: 0, letter: "L" }] }, store: { source } } as unknown as AppContext;
      const view = render(<Ctx.Provider value={app}>{Array.from({ length: count }, (_, i) => <AgentMark key={i} id={agent} />)}</Ctx.Provider>);
      return { view, drawn: () => [...view.container.querySelectorAll("img")].map((img) => img.getAttribute("src")) };
    };
    const c1 = core(), m1 = marks(c1.source, "ag-replaced", 2);
    await waitFor(() => expect(m1.drawn()).toEqual(["blob:picture-1", "blob:picture-1"]));
    expect(c1.read).toHaveLength(1);
    expect(c1.released).toEqual([]);
    m1.view.unmount();
    await waitFor(() => expect(c1.released).toEqual(["blob:picture-1"]));
    const m2 = marks(c1.source, "ag-replaced", 1);
    await waitFor(() => expect(m2.drawn()).toEqual(["blob:picture-2"]));
    expect(c1.read).toHaveLength(2);
    expect(c1.released).toEqual(["blob:picture-1"]);
    m2.view.unmount();

    const c2 = core(), mEarly = marks(c2.source, "ag-early", 1);
    expect(c2.read).toHaveLength(1);
    mEarly.view.unmount();
    await waitFor(() => expect(c2.released).toEqual(["blob:picture-1"]));
  });
});

describe("search palette: visible conversations", () => {
  type Found = ReadResult<TalkSearch>;
  type Match = TalkSearch["matches"][number];
  const found = (...matches: Match[]): Found => ({ kind: "data", at: 0, data: { matches } });
  const match = (agent: string, preview: string, extra: Partial<Match> = {}): Match => ({ agent, session_id: "sess-raw-1", id: "msg-raw-1", timestamp: new Date(2026, 2, 5, 14, 7).getTime() / 1000, preview, ...extra });
  const deferred = () => { let resolve!: (r: Found) => void; const promise = new Promise<Found>((r) => { resolve = r; }); return { promise, resolve }; };

  const openPalette = async (source: SyntheticSource) => {
    setWide(false);
    window.history.replaceState(null, "", "/app/#/talk");
    const view = render(<App store={new Store(source)} />);
    await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
    fireEvent.click(view.getByTestId("chat-search"));
    const field = await waitFor(() => { const f = document.querySelector<HTMLInputElement>("[data-testid=search-palette] input"); expect(f).not.toBeNull(); return f!; });
    const type = (value: string) => fireEvent.input(field, { target: { value } });
    const kinds = () => view.queryAllByTestId("search-row").map((row) => row.getAttribute("data-kind"));
    return { view, type, kinds };
  };
  const newSource = () => new SyntheticSource({ now: Math.floor(Date.now() / 1000) });

  test("conversation rows follow local rows with agent, label, date and time, and preview, then open the hit", async () => {
    const source = newSource(), [a, b] = source.scene.agents.agents;
    const search = vi.spyOn(source, "searchTalk").mockResolvedValue(found(match(b.id, "preview text one"), match("ag-gone", "preview of an unlisted agent", { id: "msg-raw-2" })));
    const { view, type, kinds } = await openPalette(source);
    type(a.name);
    await waitFor(() => expect(kinds()).toContain("talk"));
    expect(search).toHaveBeenCalledTimes(1);
    expect(search).toHaveBeenCalledWith(a.name, expect.any(AbortSignal));
    const all = kinds(), first = all.indexOf("talk");
    expect(first).toBeGreaterThan(0);
    expect(all.slice(0, first)).toContain("agent");
    expect(all.slice(first)).toEqual(["talk"]);
    const row = view.getAllByTestId("search-row")[first];
    expect(row.textContent).toContain(b.name);
    expect(row.textContent).toContain(W.talk);
    expect(row.textContent).toContain(dateClock(match(b.id, "").timestamp));
    expect(row.textContent).toContain("preview text one");
    for (const raw of ["sess-raw-1", "msg-raw-1", b.id, "ag-gone", "preview of an unlisted agent"]) expect(document.body.textContent).not.toContain(raw);
    fireEvent.click(row);
    expect(view.queryByTestId("search-palette")).toBeNull();
    expect(window.location.hash).toBe(`#/talk/${b.id}?session=sess-raw-1&message=msg-raw-1`);
    await waitFor(() => expect(view.getByTestId("no-turns").textContent).toBe(W.historyFailed));
    expect(view.queryByText("preview text one")).toBeNull();
  });

  test("a repeated selection checks the open chat again and clears the message when access ends", async () => {
    const source = newSource(), agent = source.scene.agents.agents[0];
    const history = vi.spyOn(source, "agentTalkHistory");
    const open = async () => {
      fireEvent.click(view.getByTestId("chat-search"));
      const field = within(view.getByTestId("search-palette")).getByRole("textbox");
      fireEvent.input(field, { target: { value: "phrase" } });
      fireEvent.click(await view.findByText("preview phrase"));
    };
    vi.spyOn(source, "searchTalk").mockResolvedValue(found(match(agent.id, "preview phrase")));
    history.mockResolvedValue({ kind: "data", at: 0, data: { agent: agent.id, session_id: "sess-raw-1", messages: [
      { role: "assistant", content: "first phrase", id: "msg-raw-1", timestamp: 123 },
      { role: "assistant", content: "second phrase", id: "msg-raw-2", timestamp: 124 },
    ] } });
    setWide(true);
    window.history.replaceState(null, "", `/app/#/talk/${agent.id}`);
    const view = render(<App store={new Store(source)} />);
    await within(view.getByTestId("agent-talk")).findByText("second phrase");
    await open();
    await waitFor(() => expect(view.container.querySelector("[data-search-hit]")?.textContent).toBe("first phrase"));
    history.mockResolvedValue({ kind: "failed", at: 0, denied: true, offline: false });
    await open();
    await waitFor(() => expect(view.getByTestId("no-turns").textContent).toBe(W.historyFailed));
    expect(view.container.querySelector("[data-search-hit]")).toBeNull();
    expect(view.queryByText("first phrase")).toBeNull();
    expect(view.queryByText("second phrase")).toBeNull();
  });

  test("opening a hit in another chat marks that message, and back returns to the chat it left", async () => {
    const source = newSource(), [a, b] = source.scene.agents.agents;
    vi.spyOn(source, "searchTalk").mockResolvedValue(found(match(b.id, "other preview")));
    const history = source.agentTalkHistory.bind(source);
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (id) => id !== b.id ? history(id) : { kind: "data", at: 0, data: { agent: b.id, session_id: "sess-raw-1", messages: [
      { role: "assistant", id: "msg-raw-1", content: "matched message", timestamp: 123 },
      { role: "assistant", id: "msg-raw-2", content: "later message", timestamp: 124 },
    ] } });
    setWide(true);
    window.history.replaceState(null, "", `/app/#/talk/${a.id}`);
    const view = render(<App store={new Store(source)} />);
    const before = (await within(view.getByTestId("agent-talk")).findAllByTestId("talk-reply")).map((line) => line.textContent);
    fireEvent.click(view.getByTestId("chat-search"));
    fireEvent.input(within(view.getByTestId("search-palette")).getByRole("textbox"), { target: { value: "other" } });
    fireEvent.click(await view.findByText("other preview"));
    await waitFor(() => expect(view.container.querySelector("[data-search-hit]")?.textContent).toBe("matched message"));
    expect(window.location.hash).toBe(`#/talk/${b.id}?session=sess-raw-1&message=msg-raw-1`);
    window.history.back();
    await view.findByDisplayValue("other");
    window.history.back();
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${a.id}`));
    await waitFor(() => expect(within(view.getByTestId("agent-talk")).getAllByTestId("talk-reply").map((line) => line.textContent)).toEqual(before));
    expect(view.queryByText("matched message")).toBeNull();
    expect(view.container.querySelector("[data-search-hit]")).toBeNull();
  });

  test.each(["before leaving", "on arrival"])("a chat that disappears %s leaves the other chat's draft intact", async (when) => {
    const source = newSource(), [a, b] = source.scene.agents.agents;
    vi.spyOn(source, "searchTalk").mockResolvedValue(found(match(b.id, "other preview")));
    const history = source.agentTalkHistory.bind(source);
    let allowOnce = false;
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (id) => {
      if (id !== b.id) return history(id);
      if (!allowOnce) return { kind: "missing", at: 0 };
      allowOnce = false;
      return { kind: "data", at: 0, data: { agent: b.id, session_id: "sess-raw-1", messages: [{ role: "assistant", id: "msg-raw-1", content: "other private message", timestamp: 123 }] } };
    });
    setWide(true);
    window.history.replaceState(null, "", `/app/#/talk/${a.id}`);
    const store = new Store(source), view = render(<App store={store} />);
    const chat = within(view.getByTestId("agent-talk"));
    await chat.findByTestId("talk-reply");
    fireEvent.input(chat.getByRole("textbox"), { target: { value: "unsent words" } });
    fireEvent.click(view.getByTestId("chat-search"));
    fireEvent.input(within(view.getByTestId("search-palette")).getByRole("textbox"), { target: { value: "other" } });
    const row = await view.findByText("other preview");
    allowOnce = when === "on arrival";
    fireEvent.click(row);
    if (when === "on arrival") {
      await view.findByTestId("no-turns");
      expect(view.queryByText("other private message")).toBeNull();
      expect(view.queryByDisplayValue("unsent words")).toBeNull();
      window.history.back();
      await view.findByDisplayValue("unsent words");
      fireEvent.click(await view.findByTestId("search-close"));
    } else {
      await view.findByTestId("search-failed");
      fireEvent.click(view.getByTestId("search-close"));
    }
    expect(view.queryByText("other preview")).toBeNull();
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${a.id}`));
    expect(store.denied).toBe(false);
    expect(view.getByDisplayValue("unsent words")).toBeTruthy();
    expect(view.getByTestId("talk-reply")).toBeTruthy();
  });

  test("waits for a pause in typing, aborts the older query, and never shows an older answer", async () => {
    const source = newSource(), b = source.scene.agents.agents[1];
    const answers = new Map<string, ReturnType<typeof deferred>>(["zzq", "zzqq", "zzqqq"].map((q) => [q, deferred()]));
    const search = vi.spyOn(source, "searchTalk").mockImplementation((q) => answers.get(q)!.promise);
    const { view, type, kinds } = await openPalette(source);
    type("zzq");
    expect(search).not.toHaveBeenCalled();
    await waitFor(() => expect(search).toHaveBeenCalledTimes(1));
    answers.get("zzq")!.resolve(found(match(b.id, "first preview")));
    await view.findByText("first preview");

    type("zzqq");
    await waitFor(() => expect(view.queryByText("first preview")).toBeNull());
    expect(view.queryByTestId("search-none")).toBeNull();
    await waitFor(() => expect(search).toHaveBeenCalledTimes(2));
    const signal = search.mock.calls[1][1]!;
    expect(signal.aborted).toBe(false);

    type("zzqqq");
    await waitFor(() => expect(search).toHaveBeenCalledTimes(3));
    expect(signal.aborted).toBe(true);
    await act(async () => answers.get("zzqqq")!.resolve(found(match(b.id, "newest preview"))));
    await view.findByText("newest preview");
    await act(async () => answers.get("zzqq")!.resolve(found(match(b.id, "stale preview"))));
    expect(view.queryByText("stale preview")).toBeNull();
    expect(kinds()).toEqual(["talk"]);
  });

  test("a search with no match offers one button that empties the query and refocuses the field; a failed search offers none", async () => {
    const source = newSource();
    vi.spyOn(source, "searchTalk").mockImplementation(async (q) => (q === "zzfail" ? { kind: "failed", offline: false, at: 0 } : found()));
    const { view, type } = await openPalette(source);
    const field = document.querySelector<HTMLInputElement>("[data-testid=search-palette] input")!;
    type("zzfail");
    await view.findByTestId("search-failed");
    expect(view.queryByTestId("search-clear")).toBeNull();

    type("zzempty");
    await waitFor(() => expect(view.getByTestId("search-none")).toBeTruthy());
    expect(view.getAllByRole("button", { name: W.searchClear })).toHaveLength(1);
    fireEvent.click(view.getByTestId("search-clear"));
    expect(field.value).toBe("");
    expect(document.activeElement).toBe(field);
    expect(view.queryByTestId("search-none")).toBeNull();
    expect(view.queryByTestId("search-clear")).toBeNull();
  });

  test("a failed search shows its own line, keeps local rows, hides the error and clears on the next query", async () => {
    const source = newSource(), a = source.scene.agents.agents[0];
    const offline = deferred();
    const search = vi.spyOn(source, "searchTalk").mockImplementation(async (q) => {
      if (q === a.name || q === "zzfail") return { kind: "failed", offline: false, at: 0 };
      if (q === "zzoffline") return offline.promise;
      if (q === "zzthrow") throw new Error("secret-detail-xyz");
      return q === "zzmissing" ? { kind: "missing", at: 0 } : found();
    });
    const { view, type, kinds } = await openPalette(source);
    type(a.name);
    await waitFor(() => expect(view.getByTestId("search-failed").textContent).toBe(W.readFailed()));
    expect(kinds()).toContain("agent");
    expect(view.queryByTestId("search-none")).toBeNull();

    type("zzfail");
    await waitFor(() => expect(view.getByTestId("search-failed").textContent).toBe(W.readFailed()));
    expect(kinds()).toEqual([]);
    expect(view.queryByTestId("search-none")).toBeNull();

    type("zzoffline");
    await waitFor(() => expect(view.queryByTestId("search-failed")).toBeNull());
    await waitFor(() => expect(search).toHaveBeenCalledWith("zzoffline", expect.any(AbortSignal)));
    await act(async () => offline.resolve({ kind: "failed", offline: true, at: 0 }));
    await waitFor(() => expect(view.getByTestId("search-failed").textContent).toBe(W.offline));

    type("zzthrow");
    await waitFor(() => expect(view.getByTestId("search-failed").textContent).toBe(W.readFailed()));
    expect(document.body.textContent).not.toContain("secret-detail-xyz");

    for (const q of ["zzmissing", "zzempty"]) {
      type(q);
      await waitFor(() => expect(view.getByTestId("search-none").textContent).toBe(W.searchNone));
      expect(view.queryByTestId("search-failed")).toBeNull();
      type(`${q}-next`);
      await waitFor(() => expect(view.queryByTestId("search-none")).toBeNull());
    }
  });
});
