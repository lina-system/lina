import { act, cleanup, fireEvent, render, waitFor, within, type RenderResult } from "@testing-library/preact";
import { render as preactRender } from "preact";
import { useState } from "preact/hooks";
import { afterEach, describe, expect, test, vi } from "vitest";
import { ITEMS_PATH, routePath, BOARD_BASE } from "./api/client";
import { App } from "./app";
import { Boot } from "./boot";
import { HttpSource, type AppLabel } from "./data/http-source";
import { LIVE_SETTLE_MS } from "./data/live";
import type { ReportImage } from "./data/source";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { TOKEN_KEY } from "./data/token";
import { generateScene, SYNTHETIC_OWNER, SYNTHETIC_SEED, type SettingsScene } from "./fixtures/synthetic";
import { KoreanInput } from "./korean-input";
import type { CardRow } from "./model";
import { noticeTag, type OpenRequest, type PushHost } from "./push";
import { FAKE_TIMERS, setWide } from "./test/helpers";
import { AgentMark, cardTime, Ctx, type AppContext } from "./ui/parts";
import { W } from "./words";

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

  test("first screen picks named/first agent, renders owner avatar/letter/fallback, and routes phone/notice opens", async () => {
    const scene = baseScene(), first = scene.agents.agents[0].id, named = scene.agents.agents[1].id;
    const vN = mountSettings({ ...scene.settings, linaAgent: named });
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${named}`));
    const person = vN.getByTestId("person");
    expect(person.querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
    await waitFor(() => { const s = person.querySelector("img")?.getAttribute("src") ?? ""; expect(s.startsWith("data:") || s.startsWith("blob:")).toBe(true); });
    expect(person.querySelector("img")?.getAttribute("src")).not.toContain(BOARD_BASE);
    expect(person.querySelector(".mark")?.textContent).toBe(Array.from(SYNTHETIC_OWNER.name)[0]);
    vN.unmount();

    const { linaAgent: _l, ...unnamed } = scene.settings;
    for (const s of [unnamed, { ...scene.settings, linaAgent: `${first}-absent` }]) {
      const v = mountSettings(s);
      await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
      v.unmount();
    }
    const { personPicture: _p, ...nameOnly } = scene.settings;
    const vNoPic = mountSettings(nameOnly);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
    expect(vNoPic.getByTestId("person").querySelector(".one-line")?.textContent).toBe(SYNTHETIC_OWNER.name);
    expect(vNoPic.getByTestId("person").querySelector(".mark")?.textContent).toBe(Array.from(SYNTHETIC_OWNER.name)[0]);
    expect(vNoPic.getByTestId("person").querySelector("img")).toBeNull();
    vNoPic.unmount();

    const { personName: _pn, personPicture: _pp, ...plain } = scene.settings;
    const vPlain = mountSettings(plain);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${first}`));
    expect(vPlain.getByTestId("person").querySelector(".mark")?.textContent).toBe(Array.from(W.me)[0]);
    expect(vPlain.getByTestId("person").querySelector(".one-line")?.textContent).toBe(W.me);
    expect(vPlain.getByTestId("person").querySelector("img")).toBeNull();
    vPlain.unmount();

    setWide(false);
    window.history.replaceState(null, "", "/app/");
    let choose: (req: OpenRequest) => void = () => {};
    const host: PushHost = { ios: false, standalone: () => false, permission: () => null, requestPermission: async () => "denied", manager: async () => null, close() {}, show() {}, onOpen: (l) => ((choose = l), () => {}) };
    const probe = new SyntheticSource();
    const agents = await probe.read("agents"), items = await probe.read("items");
    if (agents.kind !== "data" || items.kind !== "data") throw new Error("no synthetic read");
    const firstId = agents.data.agents[0].id;
    const vPhone = render(<App store={new Store(new SyntheticSource())} pushHost={host} />);
    await waitFor(() => expect(vPhone.getAllByTestId("talk-name-line").length).toBeGreaterThan(0));
    expect(window.location.hash).not.toContain("#/talk/");
    expect(vPhone.queryByTestId("agent-talk")).toBeNull();
    expect(vPhone.queryByTestId("tabs")).toBeNull();
    expect(vPhone.container.querySelector(".phone-main > .app-sidebar")).not.toBeNull();
    const card = items.data.items.find((it) => it.kind === "task" && (it.doer ?? it.agent) !== firstId)!;
    if (card.kind !== "task") throw new Error("no task");
    await act(async () => choose({ kind: "blocked", target: card.id, hash: `#/items/${card.id}`, tag: `blocked:${card.id}` }));
    expect(window.location.hash).toBe(`#/talk/${card.doer ?? card.agent}`);
    vPhone.unmount();

    const waitItem = items.data.items.find((it) => it.kind === "todo" && it.on_person && it.agent !== firstId)!;
    window.history.replaceState(null, "", `/app/?open=${encodeURIComponent(`todo:${waitItem.id}`)}#/todos`);
    const vWait = render(<App store={new Store(new SyntheticSource())} pushHost={host} />);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${waitItem.agent}`));
    expect(window.location.search).toBe("");
    vWait.unmount();

    const nSrc = new SyntheticSource();
    const notice = nSrc.scene.notices.find((e) => e.item_id === "G2")!, goal = nSrc.scene.rows.find((r) => r.id === "G2")!;
    expect(goal.agent).not.toBe(nSrc.scene.agents.agents[0].id);
    window.history.replaceState(null, "", `/app/?open=${encodeURIComponent(noticeTag(notice))}#/cards/G2`);
    render(<App store={new Store(nSrc)} pushHost={host} />);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${goal.agent}`));
    expect(window.location.search).toBe("");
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
    expect(vList.container.querySelector(".navbar")).toBeNull();
    const head = vList.container.querySelector(".sidebar-head") as HTMLElement;
    expect(within(head).getByTestId("wordmark")).toBeTruthy();
    expect(within(head).getByTestId("bell")).toBeTruthy();
    expect(vList.getByTestId("chat-search")).toBeTruthy();
    vList.unmount();

    const vWideTodo = await openSynth("#/todos", true);
    expect(within(vWideTodo.container.querySelector(".toolbar") as HTMLElement).getByTestId("screen-title").textContent).toBe("할 일");
    vWideTodo.unmount();

    const chipIn = (el: Element) => { const c = el.querySelector<HTMLElement>("[data-testid=install-label]")!; expect(c, "chip in the head").toBeTruthy(); return c; };
    for (const hash of ["#/todos", "#/settings", "#/talk/ag-1"]) {
      const v = await openSynth(hash, true, { text: "시험 사본", kind: "test" });
      const chip = chipIn(v.container.querySelector(".toolbar-tools")!);
      expect(chip.textContent, hash).toBe("시험 사본");
      expect(chip.classList.contains("is-test"), hash).toBe(true);
      expect(v.getAllByTestId("install-label"), hash).toHaveLength(1);
      v.unmount();
    }
    for (const hash of ["#/talk", "#/settings", "#/todos", "#/items/T4"]) {
      const v = await openSynth(hash, false, { text: "실제 · 읽기 전용", kind: "real" });
      const chip = chipIn(v.container.querySelector(hash === "#/talk" ? ".sidebar-head" : ".navbar")!);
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
      const app = { model: { agents: [{ id: agent, avatar: true, index: 0, letter: "L" }] }, store: { source } } as unknown as AppContext;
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
