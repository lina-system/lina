import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { readFileSync } from "node:fs";
import type { AgentTalkEvent, AgentTalkHistory } from "../../client/src/api/client";
import { routePath } from "../../client/src/api/client";
import { App } from "./app";
import type { ReportImage } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { APP_FIRST_LINE, SyntheticSource } from "./data/synthetic-source";
import { REPORT_IDS } from "./fixtures/reports";
import { imagesOnly, Markdown, plainLine } from "./markdown";
import { parseBlock } from "./report/blocks";
import { ownImage, ReportBody } from "./report/body";
import { messageParts, referencesAsSummaries, reportOfPage } from "./report/reference";
import { currentPath, href, isFrame, parse } from "./router";
import { holdReads, openApp, setWide, typeText } from "./test/helpers";

const mermaid = vi.hoisted(() => ({ initialize: vi.fn(), render: vi.fn() }));
vi.mock("mermaid", () => ({ default: mermaid }));

beforeEach(() => {
  mermaid.initialize.mockReset();
  mermaid.render.mockReset().mockResolvedValue({ svg: '<svg viewBox="0 0 100 40"></svg>' });
});

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  sessionStorage.clear();
  document.body.innerHTML = "";
});

describe("report viewer, references, versions, inspector and live report card", () => {
  const stack = currentPath;
  const openRep = async (hash: string, wide: boolean, prepare: (s: SyntheticSource) => void = () => {}) => {
    vi.stubGlobal("matchMedia", (q: string) => ({ matches: wide && !q.includes("prefers-color-scheme"), media: q, addEventListener() {}, removeEventListener() {} }));
    window.history.replaceState(null, "", `/app/${hash}`);
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), reports: true });
    prepare(source);
    const view = render(<App store={new Store(source)} />);
    await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
    return { view, source };
  };

  function observeCards(initiallyVisible = false) {
    const visibility = new Map<Element, (shown: boolean) => void>();
    vi.stubGlobal("IntersectionObserver", class {
      constructor(private readonly seen: IntersectionObserverCallback) {}
      observe(target: Element) {
        visibility.set(target, (isIntersecting) => this.seen([{ target, isIntersecting } as IntersectionObserverEntry], this as unknown as IntersectionObserver));
        if (initiallyVisible) visibility.get(target)!(true);
      }
      disconnect() {}
    });
    return (card: Element, shown: boolean) => visibility.get(card)!(shown);
  }

  test("only visible cards follow refreshes and edits, including after a missed change", async () => {
    const show = observeCards();
    const source = new SyntheticSource({ reports: true }), read = vi.spyOn(source, "read");
    const reports = () => read.mock.calls.filter(([name]) => name === "report").map(([, id]) => id);
    const view = await openApp("#/talk/ag-1", { source });
    const [card] = await view.findAllByTestId("report-card");
    await waitFor(() => expect(view.store.refreshes).toBeGreaterThan(1));
    expect(reports()).toEqual([]);
    await act(async () => show(card, true));
    await waitFor(() => expect(card.textContent).toContain("차트, 흐름도, 확인 기록까지"));
    expect(card.textContent).toContain("Pesk");
    expect(reports()).toEqual([REPORT_IDS.long]);

    source.reportEditedElsewhere(REPORT_IDS.long);
    await waitFor(() => expect(card.textContent).toContain("추가 문단 1개"));
    show(card, false);
    read.mockClear();
    const before = view.store.refreshes;
    source.reportEditedElsewhere(REPORT_IDS.long);
    source.resyncStreams();
    await waitFor(() => expect(view.store.refreshes).toBeGreaterThan(before));
    expect(reports()).toEqual([]);
    await act(async () => show(card, true));
    await waitFor(() => expect(card.textContent).toContain("추가 문단 2개"));
    expect(reports()).toEqual([REPORT_IDS.long]);
  });

  test("opening a report before its card intersects bypasses a pending refresh and shares the read", async () => {
    const source = new SyntheticSource({ reports: true });
    const view = await openApp("#/talk/ag-1", { source });
    const [card] = await view.findAllByTestId("report-card");
    await waitFor(() => expect(view.store.refreshes).toBeGreaterThan(1));
    const gate = holdReads(source, "items"), refresh = view.store.refresh();
    const reports = () => vi.mocked(source.read).mock.calls.filter(([name]) => name === "report");
    try {
      await waitFor(() => expect(gate.waiting()).toBe(true));
      fireEvent.click(card);
      await view.findByTestId("report-lead");
      expect(reports()).toEqual([["report", REPORT_IDS.long]]);
    } finally {
      gate.open();
      await act(async () => refresh);
    }
    expect(reports()).toEqual([["report", REPORT_IDS.long]]);
  });

  test("reference parsing, routing, report card in chat/detail, links and version history", async () => {
    const text = `보고를 올렸어요.\n[[report:${REPORT_IDS.long}|https://hub.invalid/reports/${REPORT_IDS.long}/page|중간 보고]]\n끝.`;
    expect(messageParts(text)).toEqual([
      { kind: "text", text: "보고를 올렸어요." },
      { kind: "report", reference: { id: REPORT_IDS.long, page: `https://hub.invalid/reports/${REPORT_IDS.long}/page`, summary: "중간 보고" } },
      { kind: "text", text: "끝." },
    ]);
    expect(messageParts("[[report:rep_123|x|y]]")).toEqual([{ kind: "text", text: "[[report:rep_123|x|y]]" }]);
    expect(referencesAsSummaries(text)).toBe("보고를 올렸어요.\n중간 보고\n끝.");
    expect(reportOfPage(`https://hub.invalid/reports/${REPORT_IDS.long}/page`)).toBe(REPORT_IDS.long);
    expect(reportOfPage("https://hub.invalid/r/old-note")).toBeNull();
    expect(parse(`#/reports/${REPORT_IDS.long}?v=2`)).toEqual({ name: "report", id: REPORT_IDS.long, version: 2 });
    expect(href({ name: "report", id: REPORT_IDS.long, version: 2 })).toBe(`#/reports/${REPORT_IDS.long}?v=2`);
    expect(isFrame({ name: "report", id: REPORT_IDS.long })).toBe(true);
    expect(routePath("report", `${REPORT_IDS.long}@2`)).toBe(`/api/lina/reports/${REPORT_IDS.long}?version=2`);
    expect(routePath("reports", "k-101")).toBe("/api/lina/reports?item=k-101");

    observeCards(true);
    const v1 = (await openRep("#/talk/ag-1", true)).view;
    const talk = within(v1.getByTestId("agent-talk"));
    await waitFor(() => expect(talk.getAllByTestId("report-card")).toHaveLength(2));
    const [long, legacy] = talk.getAllByTestId("report-card");
    await waitFor(() => expect(long.querySelector(".report-card-title")?.textContent).toBe("차트, 흐름도, 확인 기록까지"));
    expect(long.querySelector(".report-card-line")?.textContent).not.toContain("업데이트");
    expect(v1.getByTestId("agent-talk").textContent).not.toContain("[[report:");
    const depth = stack().length;
    fireEvent.click(long);
    await waitFor(() => expect(within(v1.getByTestId("side-panel")).getByTestId("side-title").textContent).toBe("가상 릴리스 변경 정리 · 중간 보고"));
    expect(stack()).toHaveLength(depth + 1);
    expect(v1.getByRole("textbox", { name: "메시지" })).toBeTruthy();
    fireEvent.click(legacy);
    await waitFor(() => expect(within(v1.getByTestId("side-panel")).getByTestId("side-title").textContent).toBe("가상 백업 점검 메모"));
    expect(stack()).toHaveLength(depth + 1);
    fireEvent.click(within(v1.getByTestId("side-panel")).getByTestId("side-close"));
    await waitFor(() => expect(v1.queryByTestId("side-panel")).toBeNull());

    const link = await waitFor(() => v1.getByRole("link", { name: "오류 예시" }));
    const old = v1.getByRole("link", { name: "옛 보고서" });
    expect([old.getAttribute("href"), old.getAttribute("target")]).toEqual(["https://hub.invalid/r/old-note", "_blank"]);
    (link.firstChild as Text).dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, button: 0 }));
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/ag-1/reports/${REPORT_IDS.broken}`));
    await waitFor(() => expect(within(v1.getByTestId("side-panel")).getAllByTestId("report-block-broken").length).toBeGreaterThan(3));
    v1.unmount();

    const { view: vEd, source: sEd } = await openRep(`#/reports/${REPORT_IDS.long}`, true);
    const rep = await waitFor(() => vEd.getByTestId("report"));
    await waitFor(() => expect(rep.dataset.version).toBe("3"));
    expect(sEd.reportEditedElsewhere(REPORT_IDS.long)).toBe(true);
    await waitFor(() => expect(vEd.getByTestId("report").dataset.version).toBe("4"));
    expect(vEd.getByTestId("report").textContent).toContain("추가된 문단 1");
    fireEvent.click(vEd.getByTestId("report-updated"));
    expect(vEd.queryByTestId("report-updated")).toBeNull();
    const vers = within(vEd.getByTestId("report-versions")).getAllByRole("button");
    expect(vers.map((b) => [b.textContent, b.getAttribute("aria-pressed")])).toEqual([["v1", "false"], ["v2", "false"], ["v3", "false"], ["v4 현재", "true"]]);
    fireEvent.click(vers[0]);
    await waitFor(() => expect(vEd.getByTestId("report-older").textContent).toContain("이전 버전 v1을 보는 중"));
    expect(window.location.hash).toBe(`#/reports/${REPORT_IDS.long}?v=1`);
    fireEvent.click(within(vEd.getByTestId("report-older")).getByRole("button", { name: "최신 보기" }));
    await waitFor(() => expect(vEd.queryByTestId("report-older")).toBeNull());
    vEd.unmount();

    const { view: vK } = await openRep("#/items/k-101", true);
    await waitFor(() => expect(within(vK.getByTestId("card-reports")).getByTestId("report-card").textContent).toContain("차트, 흐름도, 확인 기록까지"));
    vK.unmount();

    const { view: vTime, source: sTime } = await openRep(`#/reports/${REPORT_IDS.long}?v=1`, true);
    const ver1 = sTime.scene.reports[REPORT_IDS.long].versions[0];
    const newest = sTime.scene.reports[REPORT_IDS.long].versions.at(-1)!;
    await waitFor(() => expect(vTime.getByTestId("report").dataset.version).toBe("1"));
    expect(vTime.getByTestId("report-time").getAttribute("dateTime")).toBe(new Date(ver1.at * 1000).toISOString());
    expect(vTime.getByTestId("report-time").getAttribute("dateTime")).not.toBe(new Date(newest.at * 1000).toISOString());
    vTime.unmount();

    const { view: vNest } = await openRep(`#/reports/${REPORT_IDS.nested}`, true);
    await waitFor(() => expect(vNest.getByTestId("report-image-failed").textContent).toBe("[그림: 불러오지 못하는 그림] 그림을 불러오지 못함"));
    expect(vNest.getByTestId("report").querySelectorAll(".report-body img")).toHaveLength(3);
    vNest.unmount();

    const { view: vNeg } = await openRep(`#/reports/${REPORT_IDS.negative}`, true);
    await waitFor(() => expect(vNeg.getAllByTestId("report-block-broken")).toHaveLength(2));
    expect(vNeg.getAllByTestId("report-block-broken").map((b) => b.querySelector(".report-block-error")?.textContent)).toEqual(['차트 블록을 그리지 못함: 비율 차트에 음수 값 "-10"', '차트 블록을 그리지 못함: 비율 차트에 음수 값 "−2"']);
    expect([...vNeg.getByTestId("report").querySelectorAll(".chart")].map((c) => c.getAttribute("data-kind"))).toEqual(["bar", "line"]);
  });

  test("inspector width clamping, narrow sheet fallback, phone pages, Esc priority and live images/versions", async () => {
    window.localStorage.setItem("lina.report.width", "680");
    for (const [room, expectSheet] of [[1039.5, false], [680.4, true], [681, false]] as const) {
      const rect = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
        const width = this.querySelector(":scope > [data-testid=panes]") ? room : 0;
        return { x: 0, y: 0, left: 0, top: 0, right: width, bottom: 0, width, height: 0, toJSON: () => ({}) } as DOMRect;
      });
      const computedStyle = window.getComputedStyle.bind(window), style = vi.spyOn(window, "getComputedStyle");
      try {
        const { view } = await openRep("#/talk/ag-1", true);
        // The divider as a 2x screen computes it: jsdom's screen is 1x, where a border is never thinner than 1px.
        const chat = view.container.querySelector<HTMLElement>(".talk-pane")!;
        style.mockImplementation((element, pseudo) => {
          const computed = computedStyle(element, pseudo);
          return element === chat ? Object.defineProperty(computed, "borderRightWidth", { value: "0.5px" }) : computed;
        });
        const talk = within(view.getByTestId("agent-talk"));
        await waitFor(() => expect(talk.getAllByTestId("report-card")).toHaveLength(2));
        fireEvent.click(talk.getAllByTestId("report-card")[0]);
        if (expectSheet) {
          const frame = await waitFor(() => view.getByTestId("side-panel"));
          expect([frame.getAttribute("data-form"), frame.getAttribute("role"), frame.getAttribute("data-height")]).toEqual(["page", null, null]);
          expect(view.queryByTestId("side-resize")).toBeNull();
          fireEvent.click(within(frame).getByTestId("side-close"));
          await waitFor(() => expect(view.queryByTestId("side-panel")).toBeNull());
        } else {
          const edge = await waitFor(() => view.getByTestId("side-resize"));
          const max = room === 1039.5 ? "679" : "320";
          await waitFor(() => expect(edge.getAttribute("aria-valuenow")).toBe(max));
          expect(edge.getAttribute("aria-valuemax")).toBe(max);
          if (room === 1039.5) {
            expect(view.getByTestId("panes").style.getPropertyValue("--inspector")).toBe("679px");
            fireEvent.keyDown(edge, { key: "ArrowLeft" });
            expect(edge.getAttribute("aria-valuenow")).toBe("679");
            fireEvent.keyDown(edge, { key: "ArrowRight" });
            expect(edge.getAttribute("aria-valuenow")).toBe("647");
            window.localStorage.setItem("lina.report.width", "680");
          }
        }
        view.unmount();
      } finally {
        rect.mockRestore();
        style.mockRestore();
      }
    }
    window.localStorage.removeItem("lina.report.width");

    const { view: vPh } = await openRep("#/talk/ag-1", false);
    await waitFor(() => expect(vPh.getAllByTestId("report-card")).toHaveLength(2));
    fireEvent.click(vPh.getAllByTestId("report-card")[0]);
    const sh = await waitFor(() => vPh.getByTestId("side-panel"));
    expect([sh.dataset.form, sh.dataset.frame, sh.dataset.height]).toEqual(["page", "page", undefined]);
    expect(vPh.queryByTestId("side-grab")).toBeNull();
    expect(vPh.queryByTestId("side-expand")).toBeNull();
    expect(await within(sh).findByTestId("report")).toBeTruthy();
    fireEvent.click(vPh.getByTestId("side-close"));
    await waitFor(() => expect(vPh.queryByTestId("side-panel")).toBeNull());
    fireEvent.click(vPh.getAllByTestId("report-card")[1]);
    await waitFor(() => expect(vPh.getByTestId("side-panel").dataset.frame).toBe("page"));
    vPh.unmount();

    const released: string[] = [];
    const { view: vImg, source: sImg } = await openRep(`#/reports/${REPORT_IDS.long}`, true, (syn) => {
      const r = syn.reportImage.bind(syn);
      syn.reportImage = async (id, pos, version) => { const img = await r(id, pos, version); return img.ok ? { ...img, release: () => released.push(img.url) } : img; };
    });
    const shownImgs = () => [...vImg.getByTestId("report").querySelectorAll(".report-body img")].map((i) => i.getAttribute("src") ?? "");
    await waitFor(() => expect(shownImgs()).toHaveLength(3));
    const before = shownImgs();
    expect(sImg.reportImagesChangedElsewhere(REPORT_IDS.long)).toBe(true);
    await waitFor(() => expect(shownImgs().every((s, i) => s !== before[i])).toBe(true));
    expect(decodeURIComponent(shownImgs()[0])).toContain("교체 1");
    expect(new Set(released)).toEqual(new Set(before));
    vImg.unmount();

    const { view: vIns, source: sIns } = await openRep("#/talk/ag-1", true);
    fireEvent.click(await waitFor(() => vIns.getAllByTestId("report-card")[0]));
    const ins = () => vIns.getByTestId("side-panel");
    await waitFor(() => expect(within(ins()).getByTestId("report").dataset.version).toBe("3"));
    expect([within(ins()).getByTestId("side-title").textContent, within(ins()).getByTestId("report-lead").textContent]).toEqual(["가상 릴리스 변경 정리 · 중간 보고", "차트, 흐름도, 확인 기록까지"]);
    fireEvent.click(within(within(ins()).getByTestId("report-versions")).getAllByRole("button")[0]);
    await waitFor(() => expect(within(ins()).getByTestId("report").dataset.version).toBe("1"));
    const body1 = within(ins()).getByTestId("report").querySelector(".report-body")!.textContent;
    sIns.reportEditedElsewhere(REPORT_IDS.long);
    const listed = () => within(within(ins()).getByTestId("report-versions")).getAllByRole("button");
    await waitFor(() => expect(listed().map((b) => [b.textContent, b.getAttribute("aria-pressed")])).toEqual([["v1", "true"], ["v2", "false"], ["v3", "false"], ["v4 현재", "false"]]));
    expect(within(ins()).getByTestId("report").querySelector(".report-body")!.textContent).toBe(body1);
    fireEvent.click(listed()[2]);
    await waitFor(() => expect(within(ins()).getByTestId("report").dataset.version).toBe("3"));
    fireEvent.click(listed()[3]);
    await waitFor(() => expect(within(ins()).getByTestId("report").dataset.version).toBe("4"));
    expect(within(ins()).queryByTestId("report-older")).toBeNull();
    fireEvent.click(within(ins()).getAllByRole("button", { name: /^그림 크게 보기/ })[0]);
    expect(document.querySelector("[data-testid=report-lightbox]")).not.toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.querySelector("[data-testid=report-lightbox]")).toBeNull();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(vIns.queryByTestId("side-panel")).toBeNull());
  });

  test("live report card updates as agent writes, drops on failure, and recovers on reload", async () => {
    vi.useFakeTimers();
    const session = { session_id: "app-ag-1", run_id: "run-report", seq: 1, ts: 1_700_000_000 };
    const f = (event: string, data: Record<string, unknown> = {}) => ({ event, data: { ...session, ...data } }) as AgentTalkEvent;
    const card = (title: string, line: string) => f("report.card", { call_id: "call-1", title, line });
    class Writing extends SyntheticSource {
      private readonly queue: AgentTalkEvent[] = [];
      private wake: () => void = () => undefined;
      send(...frames: AgentTalkEvent[]) { this.queue.push(...frames); this.wake(); }
      override agentTalk(): ReturnType<SyntheticSource["agentTalk"]> {
        const next = async () => { while (!this.queue.length) await new Promise<void>((r) => (this.wake = r)); return this.queue.shift()!; };
        return Promise.resolve({ ok: true, events: (async function* () { yield { event: "talk.started", data: { agent: "ag-1", session_id: session.session_id, message_id: "u-report" } } as AgentTalkEvent; for (;;) yield await next(); })() });
      }
    }
    const pass = async (ms = 4_000) => { for (let p = 0; p <= ms; p += 500) await act(async () => { await vi.advanceTimersByTimeAsync(500); }); };
    const ask = async (src: Writing) => {
      setWide(true);
      window.history.replaceState(null, "", "/app/#/talk/ag-1");
      const view = render(<App store={new Store(src)} />);
      await pass(500);
      const box = within(view.getByTestId("agent-talk"));
      typeText(box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "정리해 주세요");
      fireEvent.click(box.getByRole("button", { name: "보내기" }));
      await pass(500);
      return view;
    };
    const cards = (root: ParentNode) => [...root.querySelectorAll("[data-testid=agent-talk] .report-card")].map((n) => ({ title: n.querySelector(".report-card-title")?.textContent, line: n.querySelector(".report-card-line .one-line")?.textContent, report: n.getAttribute("data-report") }));

    const s1 = new Writing();
    const v1 = await ask(s1);
    s1.send(card("", ""), f("tool.started", { call_id: "call-1", tool_name: "report", step: "other", preview: "" }));
    await pass();
    expect(cards(v1.container)).toEqual([{ title: "보고서", line: "", report: null }]);
    s1.send(card("배포 점검", "순서를 골라 주세요"));
    await pass();
    expect(cards(v1.container)).toEqual([{ title: "배포 점검", line: "순서를 골라 주세요", report: null }]);
    s1.send(f("message.started", { call_id: "call-1", message: { id: "a-report", role: "assistant", ref: { kind: "report", id: "rep_0123456789ab" } } }), f("assistant.completed", { message_id: "a-report", content: "순서를 골라 주세요." }));
    await pass();
    expect(cards(v1.container)).toEqual([{ title: "보고서", line: "순서를 골라 주세요.", report: "rep_0123456789ab" }]);
    v1.unmount();

    const s2 = new Writing();
    const v2 = await ask(s2);
    s2.send(card("배포 점검", "순서를"));
    await pass();
    s2.send(f("tool.failed", { call_id: "call-1", tool_name: "report", step: "other", preview: "" }));
    await pass();
    expect(cards(v2.container)).toEqual([]);
    v2.unmount();

    const sFirst = new Writing();
    const vFirst = await ask(sFirst);
    sFirst.send(card("배포 점검", "순서를"));
    await pass();
    vFirst.unmount();

    class Reloaded extends SyntheticSource {
      stored = false;
      override async agentTalkHistory(agent: string) {
        const res = await super.agentTalkHistory(agent);
        if (res.kind !== "data") return res;
        const msgs: AgentTalkHistory["messages"] = [{ id: "u-report", role: "user", content: `${APP_FIRST_LINE}\n정리해 주세요`, timestamp: session.ts - 1, state: "running" }];
        if (this.stored) msgs.push({ id: "a-report", role: "assistant", content: "순서를 골라 주세요.", timestamp: session.ts + 1, ref: { kind: "report", id: "rep_0123456789ab" } });
        res.data.messages = msgs;
        res.data.reply = [{ id: "a-words", content: "보고서를 쓸게요." }];
        return res;
      }
    }
    const rel = new Reloaded();
    setWide(true);
    window.history.replaceState(null, "", "/app/#/talk/ag-1");
    const vRel = render(<App store={new Store(rel)} />);
    await pass(500);
    await pass();
    expect(cards(vRel.container)).toEqual([{ title: "배포 점검", line: "순서를", report: null }]);
    const words = within(vRel.getByTestId("agent-talk")).getByText("보고서를 쓸게요.");
    expect(words.compareDocumentPosition(vRel.getByTestId("report-draft")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    rel.stored = true;
    await pass();
    expect(cards(vRel.container)).toEqual([{ title: "보고서", line: "순서를 골라 주세요.", report: "rep_0123456789ab" }]);
  });
});

describe("report body, images, lightbox, blocks and chat markdown", () => {
  const ID = "rep_5e1f0a7c2b90";
  const loaded = async (pos: number): Promise<ReportImage> => ({ ok: true, url: `/test-images/${pos}.svg`, release() {} });
  const body = (text: string, loadImage: (pos: number, signal: AbortSignal) => Promise<ReportImage> = loaded) => render(<ReportBody reportId={ID} body={text} loadImage={loadImage} />);
  const TABLE = ["| 기기 | 사용 | 남음 |", "| --- | ---: | ---: |", "| 가-1 | 412 | 88 |", "| 가-2 | 1,230 | 270 |"];

  test("headings, right-aligned number tables, ownImage filtering, gallery lightbox and image lifecycle", async () => {
    const v1 = body(["# 점검한 것", "", "가상 백업 [안내](https://example.invalid/guide)대로", "## 결과", "### 자세히", "- 하나", "- 둘", "> 인용", "```", "restore --dry-run", "```", "| 백업 | 크기 |", "| --- | --- |", "| A | 1,240 GB |"].join("\n"));
    expect(v1.container.querySelector("h2")?.textContent).toBe("점검한 것");
    expect(v1.container.querySelector("h3")?.textContent).toBe("결과");
    expect(v1.container.querySelector("h4")?.textContent).toBe("자세히");
    expect([...v1.container.querySelectorAll("li")].map((li) => li.textContent)).toEqual(["하나", "둘"]);
    expect(v1.container.querySelector("blockquote")?.textContent).toBe("인용");
    expect(v1.getByRole("link", { name: "안내" }).getAttribute("href")).toBe("https://example.invalid/guide");
    expect(v1.container.querySelector("pre code")?.textContent).toBe("restore --dry-run");
    v1.unmount();

    const vTbl = body(["| 묶음 | 추가 줄 | 비율 | 검토 |", "| --- | --- | --- | --- |", "| 가상 1 | 1,200 | 7% | 통과 |"].join("\n"));
    const table = within(vTbl.getByRole("table"));
    expect(table.getAllByRole("columnheader").map((c) => c.classList.contains("is-number"))).toEqual([false, true, true, false]);
    const cells = table.getAllByRole("cell");
    expect(cells.map((c) => c.classList.contains("is-number"))).toEqual([false, true, true, false]);
    expect(cells.map((c) => c.getAttribute("data-label"))).toEqual(["묶음", "추가 줄", "비율", "검토"]);
    vTbl.unmount();

    expect([ownImage(ID, "images/2"), ownImage(ID, `/reports/${ID}/images/0`), ownImage(ID, "/reports/rep_000000000000/images/0"), ownImage(ID, "https://x/a.png"), ownImage(ID, "file:///etc/passwd"), ownImage(ID, "data:image/png;base64,A"), ownImage(ID, "../images/1")]).toEqual([2, 0, null, null, null, null, null]);
    const loadImg = vi.fn(loaded);
    const vOut = body(["![밖](https://example.invalid/a.png) ![다른](/reports/rep_000000000000/images/0)", "", '![화면](images/1 "첫 화면")'].join("\n"), loadImg);
    await waitFor(() => expect(vOut.container.querySelectorAll("img")).toHaveLength(1));
    expect(loadImg.mock.calls.map(([p]) => p)).toEqual([1]);
    expect(vOut.getAllByTestId("report-image-outside")).toHaveLength(2);

    const vGal = body(['![가](images/0 "첫째")', "", '![나](images/1 "둘째") ![다](images/2 "셋째")'].join("\n"));
    await waitFor(() => expect(vGal.container.querySelectorAll("img")).toHaveLength(3));
    expect(vGal.container.querySelector(".report-gallery")?.querySelectorAll("img")).toHaveLength(2);
    fireEvent.click(vGal.getByRole("button", { name: "그림 크게 보기: 둘째" }));
    expect(vGal.container.querySelector(".report-body [data-testid=report-lightbox]")).toBeNull();
    const box = within(vGal.getByTestId("report-lightbox"));
    expect(box.getByTestId("report-lightbox-count").textContent).toBe("2 / 3");
    fireEvent.click(box.getByRole("button", { name: "다음 그림" }));
    expect(box.getByTestId("report-lightbox-count").textContent).toBe("3 / 3");
    expect((box.getByRole("button", { name: "다음 그림" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(box.getByRole("img").getAttribute("src")).toBe("/test-images/0.svg");
    fireEvent.keyDown(window, { key: "Escape" });
    expect(vGal.queryByTestId("report-lightbox")).toBeNull();
    vGal.unmount();

    const rels: number[] = [];
    let ansLate: (img: ReportImage) => void = () => {};
    const lateP = new Promise<ReportImage>((r) => (ansLate = r));
    const vFail = body(['![가](images/0 "첫째")', "", '![나](images/1 "둘째")', "", '![다](images/2 "셋째")'].join("\n"), (pos) => (pos === 2 ? lateP : pos === 1 ? Promise.resolve({ ok: false, status: 401 }) : Promise.resolve({ ok: true, url: `/test-images/${pos}.svg`, release: () => rels.push(pos) })));
    await waitFor(() => expect(vFail.container.querySelectorAll("img")).toHaveLength(1));
    expect(vFail.getByTestId("report-image-failed").textContent).toBe("[그림: 둘째] 그림을 불러오지 못함");
    expect(vFail.getByTestId("report-image-loading")).toBeTruthy();
    vFail.unmount();
    await waitFor(() => expect(rels).toEqual([0]));
    ansLate({ ok: true, url: "/test-images/2.svg", release: () => rels.push(2) });
    await waitFor(() => expect(rels).toEqual([0, 2]));

    const nested = ['![밖](images/0 "본문")', "", "````lina:fold 접힌 부분", '![접힘](images/1 "접힌 곳")', "````", "", "```lina:callout note 상자", '![상자](images/2 "상자 안")', "```", "", "| 이름 | 화면 |", "| --- | --- |", '| 가 | ![칸](images/3 "칸 안") |'].join("\n");
    const vNested = body(nested);
    await waitFor(() => expect(vNested.container.querySelectorAll("img")).toHaveLength(4));
    expect([vNested.container.querySelector("details.report-fold img")?.getAttribute("src"), vNested.container.querySelector(".report-callout img")?.getAttribute("src"), vNested.container.querySelector(".report-table td img")?.getAttribute("src")]).toEqual(["/test-images/1.svg", "/test-images/2.svg", "/test-images/3.svg"]);
    fireEvent.click(vNested.getByRole("button", { name: "그림 크게 보기: 상자 안" }));
    expect(vNested.getByTestId("report-lightbox-count").textContent).toBe("3 / 4");
    fireEvent.click(within(vNested.getByTestId("report-lightbox")).getByRole("button", { name: "다음 그림" }));
    expect(document.querySelector("[data-testid=report-lightbox] img")?.getAttribute("src")).toBe("/test-images/3.svg");
    vNested.unmount();

    const releasedNested: string[] = [];
    const loadNested = (revision: string) => async (position: number): Promise<ReportImage> => ({ ok: true, url: `/${revision}/${position}.svg`, release: () => releasedNested.push(`${revision}/${position}`) });
    const vRevNested = render(<ReportBody reportId={ID} body={nested} revision="a" loadImage={loadNested("a")} />);
    await waitFor(() => expect(vRevNested.container.querySelectorAll("img")).toHaveLength(4));
    vRevNested.rerender(<ReportBody reportId={ID} body={nested} revision="b" loadImage={loadNested("b")} />);
    await waitFor(() => expect([...vRevNested.container.querySelectorAll("img")].map((image) => image.getAttribute("src"))).toEqual(["/b/0.svg", "/b/1.svg", "/b/2.svg", "/b/3.svg"]));
    expect(releasedNested.sort()).toEqual(["a/0", "a/1", "a/2", "a/3"]);
    vRevNested.unmount();
    await waitFor(() => expect(releasedNested).toHaveLength(8));

    const near = "![](!)" + " ![](!)".repeat(50_000);
    expect(imagesOnly('![가](images/0 "첫째")  ![나](images/1)')).toEqual([{ alt: "가", src: "images/0", title: "첫째" }, { alt: "나", src: "images/1", title: null }]);
    expect(imagesOnly("![가](images/0) 그리고")).toBeNull();
    expect(imagesOnly("   ")).toBeNull();
    expect(imagesOnly(`${near} x`)).toBeNull();
    expect(imagesOnly(near)).toHaveLength(50_001);
  });

  test("lightbox stability across revisions, out-of-order arrivals and error closing", async () => {
    const released: string[] = [];
    const answers = new Map<string, (img: ReportImage) => void>();
    const loadRev = (rev: string) => (pos: number) => new Promise<ReportImage>((r) => answers.set(`${rev}:${pos}`, r));
    const giveRev = (rev: string) => answers.get(`${rev}:0`)?.({ ok: true, url: `/r/${rev}.svg`, release: () => released.push(rev) });
    const vRev = render(<ReportBody reportId={ID} body='![가](images/0 "첫째")' revision="a" loadImage={loadRev("a")} />);
    giveRev("a");
    await waitFor(() => expect(vRev.container.querySelector("img")?.getAttribute("src")).toBe("/r/a.svg"));
    vRev.rerender(<ReportBody reportId={ID} body='![가](images/0 "첫째")' revision="b" loadImage={loadRev("b")} />);
    await waitFor(() => expect(answers.has("b:0")).toBe(true));
    vRev.rerender(<ReportBody reportId={ID} body='![가](images/0 "첫째")' revision="c" loadImage={loadRev("c")} />);
    await waitFor(() => expect(answers.has("c:0")).toBe(true));
    expect(vRev.container.querySelector("img")?.getAttribute("src")).toBe("/r/a.svg");
    giveRev("b");
    await waitFor(() => expect(released).toEqual(["b"]));
    giveRev("c");
    await waitFor(() => expect(vRev.container.querySelector("img")?.getAttribute("src")).toBe("/r/c.svg"));
    expect(released).toEqual(["b", "a"]);
    vRev.unmount();
    await waitFor(() => expect(released).toEqual(["b", "a", "c"]));

    const defAnswers = new Map<number, (img: ReportImage) => void>();
    const defLoad = (p: number) => new Promise<ReportImage>((r) => defAnswers.set(p, r));
    const defGive = (p: number) => defAnswers.get(p)?.({ ok: true, url: `/test-images/${p}.svg`, release() {} });
    const vPlace = body(['![가](images/0 "첫째")', "", '![나](images/1 "둘째")', "", '![다](images/2 "셋째")'].join("\n"), defLoad);
    await waitFor(() => expect(defAnswers.size).toBe(3));
    defGive(1);
    defGive(2);
    await waitFor(() => expect(vPlace.container.querySelectorAll("img")).toHaveLength(2));
    fireEvent.click(vPlace.getByRole("button", { name: "그림 크게 보기: 셋째" }));
    expect([document.querySelector("[data-testid=report-lightbox] .report-lightbox-caption")?.textContent, document.querySelector("[data-testid=report-lightbox-count]")?.textContent]).toEqual(["셋째", "2 / 2"]);
    defGive(0);
    await waitFor(() => expect(vPlace.container.querySelectorAll(".report-body img")).toHaveLength(3));
    expect(document.querySelector("[data-testid=report-lightbox-count]")?.textContent).toBe("3 / 3");
    vPlace.unmount();

    const make = (rev: string) => async (pos: number): Promise<ReportImage> => ({ ok: true, url: `/${rev}/${pos}.svg`, release() {} });
    const dupText = ['![가](images/0 "앞의 같은 그림")', "", '![나](images/1 "가운데")', "", '![다](images/0 "뒤의 같은 그림")'].join("\n");
    const vDup = render(<ReportBody reportId={ID} body={dupText} revision="a" loadImage={make("a")} />);
    await waitFor(() => expect(vDup.container.querySelectorAll(".report-body img")).toHaveLength(3));
    fireEvent.click(vDup.getByRole("button", { name: "그림 크게 보기: 뒤의 같은 그림" }));
    vDup.rerender(<ReportBody reportId={ID} body={dupText} revision="b" loadImage={make("b")} />);
    await waitFor(() => expect(document.querySelector("[data-testid=report-lightbox] img")?.getAttribute("src")).toBe("/b/0.svg"));
    expect(document.querySelector("[data-testid=report-lightbox] .report-lightbox-caption")?.textContent).toBe("뒤의 같은 그림");
    vDup.unmount();

    const vErr = render(<ReportBody reportId={ID} body={'![가](images/0 "첫째")\n\n![나](images/1 "둘째")'} revision="a" loadImage={loaded} />);
    await waitFor(() => expect(vErr.container.querySelectorAll(".report-body img")).toHaveLength(2));
    fireEvent.click(vErr.getByRole("button", { name: "그림 크게 보기: 둘째" }));
    vErr.rerender(<ReportBody reportId={ID} body={'![가](images/0 "첫째")\n\n![나](images/1 "둘째")'} revision="b" loadImage={async (p) => (p === 1 ? { ok: false, status: 404 } : loaded(p))} />);
    await waitFor(() => expect(vErr.getByTestId("report-image-failed")).toBeTruthy());
    expect(document.querySelector("[data-testid=report-lightbox]")).toBeNull();
  });

  test("ArrowRight opens a middle image that arrives after the large view is open", async () => {
    const answers = new Map<number, (img: ReportImage) => void>();
    const load = (position: number) => new Promise<ReportImage>((resolve) => answers.set(position, resolve));
    const give = (position: number) => answers.get(position)?.({ ok: true, url: `/test-images/${position}.svg`, release() {} });
    const view = body(['![가](images/0 "첫째")', "", '![나](images/1 "둘째")', "", '![다](images/2 "셋째")'].join("\n"), load);
    await waitFor(() => expect(answers.size).toBe(3));
    give(0);
    give(2);
    await waitFor(() => expect(view.container.querySelectorAll(".report-body img")).toHaveLength(2));
    fireEvent.click(view.getByRole("button", { name: "그림 크게 보기: 첫째" }));
    give(1);
    await waitFor(() => expect(view.container.querySelectorAll(".report-body img")).toHaveLength(3));
    const caption = () => document.querySelector("[data-testid=report-lightbox] .report-lightbox-caption")?.textContent;
    fireEvent.keyDown(window, { key: "ArrowRight" });
    expect(caption()).toBe("둘째");
    fireEvent.keyDown(window, { key: "ArrowLeft" });
    expect(caption()).toBe("첫째");
    fireEvent.click(within(view.getByTestId("report-lightbox")).getByRole("button", { name: "다음 그림" }));
    expect(caption()).toBe("둘째");
    view.unmount();
  });

  test("charts, broken blocks, fold+callout, Mermaid strict config and diagram zoom", async () => {
    expect(parseBlock("lina:chart bar 디스크 사용", TABLE)).toEqual({ kind: "chart", data: { kind: "bar", title: "디스크 사용", labels: ["가-1", "가-2"], series: [{ name: "사용", values: [412, 1230] }, { name: "남음", values: [88, 270] }] } });
    expect(parseBlock("lina:chart", ["type: line", "title: 추이", ...TABLE])).toMatchObject({ kind: "chart", data: { kind: "line", title: "추이" } });
    expect(parseBlock("lina:chart share", ["| 종류 | 건수 |", "| --- | --- |", "| 가 | 18 |", "| 나 | 9 |"])).toMatchObject({ data: { kind: "donut" } });
    expect(parseBlock("lina:chart bar", ["| 기기 | 사용 |", "| --- | --- |", "| 가 | 많음 |"])).toEqual({ kind: "broken", name: "차트", error: '숫자가 아닌 칸 "많음"' });
    expect(parseBlock("lina:chart", ["표 없음"])).toEqual({ kind: "broken", name: "차트", error: "표가 없음" });
    expect(parseBlock("lina:chart bar", ["| a | b | c | d | e | f |", "|---|---|---|---|---|---|", "| x | 1 | 2 | 3 | 4 | 5 |"])).toMatchObject({ kind: "broken", error: "계열이 5개: 4개까지 그림" });
    expect(parseBlock("lina:chart", ["type: pyramid", ...TABLE])).toMatchObject({ kind: "broken", error: '모르는 차트 종류 "pyramid"' });
    expect(parseBlock("ts", ["const a = 1;"])).toBeNull();
    expect(parseBlock("lina:map", ["x"])).toMatchObject({ kind: "broken", error: "모르는 블록 lina:map" });
    expect(parseBlock("mermaid", ["  "])).toMatchObject({ kind: "broken", error: "내용이 없음" });
    expect(parseBlock("lina:fold", ["본문"])).toMatchObject({ kind: "broken", error: "제목이 없음" });
    expect(parseBlock("lina:callout shout", ["본문"])).toMatchObject({ kind: "broken", error: '모르는 상자 종류 "shout"' });

    const signed = ["| 항목 | 값 |", "| --- | ---: |", "| 가 | -10 |", "| 나 | 20 |"];
    for (const kind of ["share", "ratio", "donut", "pie"]) expect(parseBlock(`lina:chart ${kind}`, signed)).toEqual({ kind: "broken", name: "차트", error: '비율 차트에 음수 값 "-10"' });
    expect(parseBlock("lina:chart bar", signed)).toMatchObject({ kind: "chart", data: { kind: "bar", series: [{ values: [-10, 20] }] } });

    const vBlocks = body(["```lina:chart bar 사용", ...TABLE, "```", "", "```lina:chart 합계", "| 항목 | 값 |", "| --- | --- |", "| 변경 | 42 |", "```", "", "````lina:fold 확인 기록", "안의 문단", "", "```lina:callout decision 정할 것", "넣을지 정해 주세요.", "```", "````"].join("\n"));
    expect(vBlocks.container.querySelector('.chart[data-kind="bar"]')?.querySelectorAll("rect.chart-mark")).toHaveLength(4);
    expect(vBlocks.container.querySelector('.chart[data-kind="bar"] svg')?.getAttribute("aria-label")).toBe("사용: 막대 차트: 가-1 412/88, 가-2 1,230/270");
    const vRows = body(["```lina:chart bar 검토 시간", "| 묶음 | 시간 |", "| --- | --- |", "| 가 | 41 |", "| 나 | 20.5 |", "```", "", "```lina:chart bar 손익", "| 묶음 | 값 |", "| --- | --- |", "| 가 | -4 |", "| 나 | 2 |", "```"].join("\n"));
    const [rowChart, signedChart] = [...vRows.container.querySelectorAll('.chart[data-kind="bar"]')];
    expect([...rowChart.querySelectorAll("li")].map((li) => [li.textContent, li.querySelector<HTMLElement>(".chart-fill")!.style.width])).toEqual([["가41", "100%"], ["나20.5", "50%"]]);
    expect([rowChart.querySelector("svg"), signedChart.querySelectorAll("rect.chart-mark").length]).toEqual([null, 2]);
    vRows.unmount();
    expect(vBlocks.container.querySelector('.chart[data-kind="stat"] dt')?.textContent).toBe("변경");
    expect(vBlocks.container.querySelector('.chart[data-kind="stat"] dd')?.textContent).toBe("42");
    expect(vBlocks.container.querySelector("details.report-fold summary")?.textContent).toBe("확인 기록안에 결정 필요");
    vBlocks.unmount();

    const vBroken = body(["```lina:chart bar", "| 기기 | 사용 |", "| --- | --- |", "| 가 | 많음 |", "```", "", "뒤의 문단"].join("\n"));
    const broken = vBroken.getByTestId("report-block-broken");
    expect(broken.querySelector(".report-block-error")?.textContent).toBe('차트 블록을 그리지 못함: 숫자가 아닌 칸 "많음"');
    expect(broken.querySelector("pre")?.textContent).toBe("```lina:chart bar\n| 기기 | 사용 |\n| --- | --- |\n| 가 | 많음 |\n```");
    expect(vBroken.getByText("뒤의 문단")).toBeTruthy();
    vBroken.unmount();

    mermaid.render.mockResolvedValue({ svg: '<svg viewBox="4 4 1200 190"><g class="node"></g></svg>' });
    const room = { width: 0 };
    const observers: (() => void)[] = [];
    const widthDesc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
    Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get() { return (this as HTMLElement).classList.contains("report-diagram-box") ? room.width : 0; } });
    vi.stubGlobal("ResizeObserver", class { constructor(private readonly cb: () => void) { observers.push(() => this.cb()); } observe() {} disconnect() {} });
    try {
      room.width = 448;
      const vFit = body("```mermaid\nflowchart LR\n  A --> B\n```");
      await waitFor(() => expect(vFit.container.querySelector(".report-diagram-svg svg")).not.toBeNull());
      expect(mermaid.initialize.mock.calls[0][0]).toMatchObject({ startOnLoad: false, securityLevel: "strict", theme: "base" });
      expect(Object.keys(mermaid.initialize.mock.calls[0][0].themeVariables)).toEqual(expect.arrayContaining(["primaryColor", "primaryTextColor", "lineColor", "background"]));
      expect(mermaid.render.mock.calls[0][1]).toBe("flowchart LR\n  A --> B");
      fireEvent.click(vFit.getByRole("button", { name: "맞춤" }));
      expect(vFit.getByTestId("diagram-zoom").textContent).toBe("35%");
      expect((vFit.getByRole("button", { name: "축소" }) as HTMLButtonElement).disabled).toBe(true);
      fireEvent.click(vFit.getByRole("button", { name: "확대" }));
      expect(vFit.getByTestId("diagram-zoom").textContent).toBe("50%");
      vFit.unmount();

      room.width = 0;
      const vDia = body(["````lina:fold 흐름", "```mermaid", "flowchart LR", "  A --> B", "```", "````"].join("\n"));
      await waitFor(() => expect(vDia.container.querySelector(".report-diagram-svg svg")).not.toBeNull());
      room.width = 624;
      act(() => observers.forEach((n) => n()));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("75%");
      fireEvent.click(vDia.getByRole("button", { name: "맞춤" }));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("50%");
      room.width = 324;
      act(() => observers.forEach((n) => n()));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("25%");
      fireEvent.click(vDia.getByRole("button", { name: "확대" }));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("50%");
      room.width = 924;
      act(() => observers.forEach((n) => n()));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("50%");
      fireEvent.click(vDia.getByRole("button", { name: "맞춤" }));
      expect(vDia.getByTestId("diagram-zoom").textContent).toBe("75%");
      vDia.unmount();
    } finally {
      if (widthDesc) Object.defineProperty(HTMLElement.prototype, "clientWidth", widthDesc);
    }

    mermaid.render.mockRejectedValueOnce(new Error("Parse error on line 2:\n...A --> "));
    const vMermErr = body("```mermaid\nflowchart LR\n  A --> \n```");
    await waitFor(() => expect(vMermErr.queryByTestId("report-block-broken")).not.toBeNull());
    expect(vMermErr.getByTestId("report-block-broken").querySelector(".report-block-error")?.textContent).toBe("다이어그램 블록을 그리지 못함: Parse error on line 2:");
  });

  test("chat Markdown renders inline styles, code fences, task lists, safe links, streaming tokens and paragraph breaks", () => {
    const draw = (t: string) => render(<Markdown text={t} />).container.firstElementChild as HTMLElement;
    const inline = draw("이건 **굵게**, *기울게*, _밑줄 기울게_, `agents` 입니다");
    expect(inline.querySelector("strong")?.textContent).toBe("굵게");
    expect([...inline.querySelectorAll("em")].map((e) => e.textContent)).toEqual(["기울게", "밑줄 기울게"]);
    expect(draw("`**not bold**` and ``a ` b``").querySelector("strong")).toBeNull();
    expect(draw("snake_case_name stays").querySelector("em")).toBeNull();

    const fenced = draw("앞\n```ts\nconst a = 1;\n  **b**\n```\n뒤");
    expect(fenced.querySelector("pre")?.className).toBe("md-code");
    expect(fenced.querySelector("pre code")?.textContent).toBe("const a = 1;\n  **b**");
    expect(fenced.querySelector("[data-testid=code-block] .code-lang")?.textContent).toBe("ts");
    // A chat reply's code is a code block (src/kit/code-block.tsx) holding the same pre.
    expect([...draw("앞\n```ts\nconst a = 1;\n``` 같은 줄\n\n뒤").children].map((e) => e.className || e.tagName.toLowerCase())).toEqual(["p", "code-block", "p", "p"]);

    const list = draw("- 하나\n* 둘\n+ **셋**\n\n3. 셋째\n4) 넷째");
    expect([...list.querySelectorAll("ul > li")].map((li) => li.textContent)).toEqual(["하나", "둘", "셋"]);
    expect(list.querySelector("ul > li strong")?.textContent).toBe("셋");
    expect(list.querySelector("ol")?.getAttribute("start")).toBe("3");
    expect([...list.querySelectorAll("ol > li")].map((li) => li.textContent)).toEqual(["셋째", "넷째"]);
    const nested = draw("- 위\n  - 아래");
    expect([...nested.querySelectorAll("ul > li")].map((li) => li.textContent)).toEqual(["위", "아래"]);
    expect(nested.querySelectorAll("ul")).toHaveLength(1);
    const quote = draw("> 인용 **한 줄**\n> 둘째 줄\n\n본문");
    expect(quote.querySelector("blockquote")?.textContent).toBe("인용 한 줄둘째 줄");
    expect(quote.querySelector("blockquote")?.querySelectorAll("br")).toHaveLength(1);
    expect(quote.querySelector(":scope > p")?.textContent).toBe("본문");
    const heading = draw("## 요약\n내용");
    expect(heading.querySelector("h1, h2, h3, h4, h5, h6")).toBeNull();
    expect(heading.querySelector("p.md-heading > strong")?.textContent).toBe("요약");
    const mdTable = draw("| 이름 | 수 |\n| :--- | ---: |\n| 가 | 1 |\n| `나` | 22 |\n\n끝줄");
    expect(mdTable.querySelector(".md-table")?.firstElementChild?.tagName).toBe("TABLE");
    expect((mdTable.querySelector("tbody td:last-child") as HTMLElement).style.textAlign).toBe("right");
    expect(mdTable.querySelector("tbody td code")?.textContent).toBe("나");
    // A reply's table sets a column of numbers right without being told to, and leaves a column of words alone.
    const plainTable = draw("| 백업 | 크기 | 상태 |\n| --- | --- | --- |\n| 사진 | 412 GB | 정상 |\n| 문서 | 38 GB | 정상 |");
    expect([...plainTable.querySelectorAll("thead th")].map((th) => th.classList.contains("is-number"))).toEqual([false, true, false]);
    expect([...plainTable.querySelectorAll("tbody tr:first-child td")].map((td) => td.classList.contains("is-number"))).toEqual([false, true, false]);
    const checks = [...draw("- [ ] 하나\n- [x] **둘**").querySelectorAll("li > input")] as HTMLInputElement[];
    expect(checks.map((c) => [c.checked, c.disabled, c.getAttribute("aria-label")])).toEqual([[false, true, "완료 안 됨"], [true, true, "완료"]]);
    expect(plainLine("- [x] **정리한** 일")).toBe("정리한 일");

    const links = draw("[문서](https://example.com/a?b=1) [메일](mailto:owner) [옛](http://example.com)");
    const anchors = [...links.querySelectorAll("a")];
    expect(anchors.map((link) => link.getAttribute("href"))).toEqual(["https://example.com/a?b=1", "mailto:owner", "http://example.com"]);
    for (const link of anchors) {
      expect(link.getAttribute("target")).toBe("_blank");
      expect(link.getAttribute("rel")).toBe("noopener noreferrer");
    }
    expect(draw("[위키](https://en.wikipedia.org/wiki/Function_(mathematics))").querySelector("a")?.getAttribute("href")).toBe("https://en.wikipedia.org/wiki/Function_(mathematics)");
    const refused = draw("[x](javascript:alert(1)) [y](data:text/html,hi) [z](/relative)");
    expect(refused.querySelector("a")).toBeNull();
    expect(refused.textContent).toBe("[x](javascript:alert(1)) [y](data:text/html,hi) [z](/relative)");
    const raw = draw('<img src=x onerror="alert(1)"> <script>alert(2)</script> <b>b</b>\n\n<a href="javascript:alert(3)">a</a>');
    expect(raw.querySelector("img, script, b, a")).toBeNull();
    expect(raw.textContent).toContain('<img src=x onerror="alert(1)">');
    expect(raw.textContent).toContain("<b>b</b>");
    expect(draw("![그림](https://example.com/a.png) https://example.com ~~x~~").querySelector("img, a, s, del")).toBeNull();
    expect(draw("\\*별\\* 그대로").textContent).toBe("*별* 그대로");
    expect(draw("이건 **굵").querySelector("strong")).toBeNull();
    expect(draw("이건 **굵").textContent).toBe("이건 **굵");
    expect(draw("값은 `age").textContent).toBe("값은 `age");
    expect(draw("[문서](https://exa").querySelector("a")).toBeNull();
    expect(draw("코드\n```ts\nconst a = 1;").querySelector("pre code")?.textContent).toBe("const a = 1;");
    expect([plainLine("## 오늘 정리\n내용"), plainLine("> **배포**는 `금요일`"), plainLine("```sh\nnpm test\n```"), plainLine("- [문서](https://example.com)를 _먼저_ 봐요"), plainLine("1. 첫째 *할 일*"), plainLine("snake_case_name 그대로"), plainLine("")]).toEqual(["오늘 정리", "배포는 금요일", "npm test", "문서를 먼저 봐요", "첫째 할 일", "snake_case_name 그대로", ""]);
    expect(plainLine("[위키](https://en.wikipedia.org/wiki/Function_(mathematics)) 참고")).toBe("위키 참고");

    const style = document.createElement("style");
    style.textContent = readFileSync("web/src/app.css", "utf8");
    document.head.append(style);
    const root = render(<div class="talk-bubble"><Markdown text={"첫 줄\n둘째 줄\n\n새 문단"} /></div>).container.querySelector(".md") as HTMLElement;
    const [p1, p2] = root.querySelectorAll(":scope > p");
    expect(p1.querySelectorAll("br")).toHaveLength(1);
    expect(Number.parseFloat(getComputedStyle(p2).marginTop)).toBeGreaterThan(0);
    style.remove();
  });
});
