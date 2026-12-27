import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { render as renderPreact } from "preact";
import { useEffect, useState } from "preact/hooks";
import { afterEach, describe, expect, test, vi } from "vitest";
import { sentMessageId, talkText, type AgentTalkEvent, type RouteName, type Routes } from "../../client/src/api/client";
import { App } from "./app";
import { BACKOFF_MAX_MS, LIVE_SETTLE_MS } from "../../client/src/data/live";
import type { ReadResult, Source } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { runnerName, runnerTable } from "../../client/src/model/settings";
import { currentSettings } from "./data/synthetic-settings";
import { AGENT_REPLY_DELTAS, APP_FIRST_LINE, SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";
import { navigate } from "./router";
import { FAKE_TIMERS, setWide } from "./test/helpers";
import { APP_VERSION } from "./version";
import { BANNED_WORDS } from "../../client/src/words";

const SCREENS = ["#/", "#/goals/G2", "#/goals/G4", "#/items/T2", "#/items/T3", "#/talk", "#/talk/ag-1"] as const;
const SETTINGS_SCREENS = ["#/settings", ...["alerts", "agents", "agent/ag-1", "default-runner", "accounts", "usage", "connections", "devices", "history", "advanced", "runner/claude", "runner/codex", "runner/codex/effort"].map((page) => `#/settings/${page}`)];
const REPLY = AGENT_REPLY_DELTAS.join("");

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function open(hash: string, options: { wide: boolean; source?: Source }) {
  setWide(options.wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const source = options.source ?? new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  if (/^#\/(goals|items|cards)\//.test(hash)) {
    await waitFor(() => expect(view.container.querySelector("article.detail")).not.toBeNull());
    await waitFor(() => expect(view.container.querySelector("[data-testid=detail-loading]")).toBeNull());
  }
  return view;
}

test("the desktop goal column stays visible across reloads and preserves group folds", async () => {
  const key = "lina-app:goal-list";
  localStorage.setItem(key, JSON.stringify({ pinned: false, hidden: true, folded: ["ag-1"] }));
  try {
    const v = await open("#/talk/ag-1", { wide: true });
    expect(v.getByTestId("sidebar").querySelector(".nav-talk-head, .nav-agents")).toBeNull();
    expect(v.getByLabelText("Pesk 펼치기")).toBeTruthy();
    expect(v.queryByLabelText(/^(목표 고정|고정 해제|목표 닫기|목표 열기)$/)).toBeNull();
    fireEvent.click(v.getByLabelText("Mirel 대화"));
    await waitFor(() => expect(location.hash).toBe("#/talk/ag-2"));
    expect(v.getByTestId("goal-list")).toBeTruthy();
    expect(v.queryByLabelText("메뉴 접기")).toBeNull();
    v.unmount();
    const folded = await open("#/threads", { wide: true });
    expect(folded.getByTestId("goal-list")).toBeTruthy();
    expect(folded.getByLabelText("Pesk 펼치기")).toBeTruthy();
    expect(folded.getByTestId("rail")).toBeTruthy();
  } finally {
    localStorage.removeItem(key);
  }
});

test("the desktop rail remembers hiding and reopening the goal list across reloads", async () => {
  const load = () => open("#/talk/ag-1", { wide: true });
  try {
    const initial = await load();
    fireEvent.click(initial.getByLabelText("Pesk 접기"));
    fireEvent.click(initial.getByTestId("toggle-goals"));
    expect(initial.queryByTestId("goal-list")).toBeNull();
    initial.unmount();

    const hidden = await load();
    expect(hidden.queryByTestId("goal-list")).toBeNull();
    fireEvent.click(hidden.getByTestId("toggle-goals"));
    hidden.unmount();

    const reopened = await load();
    expect(reopened.getByLabelText("Pesk 펼치기")).toBeTruthy();
  } finally {
    localStorage.removeItem("lina-app:goal-list");
  }
});

test("Home keeps personal tasks accessible without a count when nothing needs attention", async () => {
  const source = new SyntheticSource();
  source.scene.rows.length = 0;
  const view = await open("#/talk", { wide: false, source });
  expect(view.queryByTestId("todos-dot")).toBeNull();
  const row = view.getByTestId("home-todos");
  expect(row.textContent).toBe("내 할 일");
  fireEvent.click(row);
  await view.findByTestId("todo-quick-add");
});

test("Home keeps the chat link for an agent with no goals and a separate personal task row", async () => {
  for (const wide of [true, false]) {
    const source = new SyntheticSource();
    source.scene.agents.agents.push({ id: "empty", name: "Empty", specialty: "", color: null, model: null, reasoning_effort: null });
    const v = await open(wide ? "#/talk/ag-1" : "#/threads", { wide, source });
    let list = within(v.getByTestId("goal-list"));
    expect(list.getByLabelText("전체 에이전트").getAttribute("aria-pressed")).toBe("true");
    expect(list.getByLabelText("Empty 대화").querySelector("small")?.textContent).toBe("0");
    fireEvent.click(list.getByLabelText("Empty 목표만 보기"));
    expect(list.queryByRole("radiogroup")).toBeNull();
    fireEvent.click(list.getByTestId("home-todos"));
    await v.findByTestId("todo-quick-add");
    if (!wide) {
      expect(v.queryByTestId("goal-list")).toBeNull();
      fireEvent.click(v.getByTestId("nav-home"));
      await v.findByTestId("goal-list");
    }
    list = within(v.getByTestId("goal-list"));
    expect(list.getAllByRole("link").map(a => a.getAttribute("href"))).toEqual(["#/todos", "#/talk/empty"]);
    fireEvent.click(list.getByLabelText("Empty 필터 해제"));
    await waitFor(() => expect(v.getByLabelText("전체 에이전트").getAttribute("aria-pressed")).toBe("true"));
    v.unmount();
  }
});

function screenText(root: Element): string {
  const ver = root.querySelector("[data-testid=version]");
  const texts: string[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let n = walker.nextNode(); n; n = walker.nextNode()) if (!ver?.contains(n)) texts.push(n.textContent ?? "");
  const labels = [...root.querySelectorAll("[aria-label]")].filter((e) => !ver?.contains(e)).map((e) => e.getAttribute("aria-label"));
  return [...texts, ...labels].join("\n");
}

const STATE_LINE = new RegExp(`^(?:(?:${["결정 필요", "승인 필요", "다른 일 대기", "대기열", "머신 없음", "검증 중", "검증 안 됨"].join("|")}|(?:${["예정", "진행 중", "대기", "중단됨", "완료"].join("|")})(?: · (?:${["결정 필요", "피드백", "검증 중", "보류", "진행 대기", "응답 없음", "실패", "결과 누락", "결정 필요", "승인 필요", "다른 일 대기"].join("|")}))?)(?: · [가-힣 ]+)*(?: · 지남)?|지남)$`);
const LATIN_WORDS = ["LINA", "CPU", "Claude", "ChatGPT", "Gemini", "Grok", "Cursor"];
const ALLOWED_LATIN = ["LINA", "CPU", "GPU", "GB", "CLI", "Claude", "ChatGPT", "Gemini", "Grok", "Cursor"];
const DENIED = [/\d+\s*(?:분|시간|일)째/, /끝남|끝난 것|작업 마침|소식이 끊김|오래됨|검토 반려/, /설정 r\d+/, /\bOCX\b/, /\b(?:omo|claude|codex|dsh|quick|docs)\b/, /\b(?:machine|files|laptop|phone)-[a-z]\b/, /\b(?:owner|local)\b/, /(?:^|\n)카드(?: · |\n|$)/, /(?:^|\n| )나 확인 필요/];

describe.each([["1280", true], ["390", false]])("at %s", (_width, wide) => {
  test.each(SCREENS)("%s shows only state/reason words and no ids, paths, tool names or banned words", async (hash) => {
    const view = await open(hash, { wide });
    for (const el of view.container.querySelectorAll("[data-testid=state]")) expect(el.textContent ?? "").toMatch(STATE_LINE);
    const text = screenText(view.container);
    expect(text).not.toMatch(/\b(?:planned|in_progress|waiting|stopped|done|unresponsive|no_response|blocked_by_item|result_missing|review|decision|feedback|hold|failed|rejected|cancelled|gate|budget)\b/);
    expect(text).not.toMatch(/\b[GT]\d+\b/);
    expect(text).not.toMatch(/\bt_\w+|\bOT-\w+|\b(?:ag|kg|k|acct|check)-\w+|\br\d+\b/);
    expect(text).not.toMatch(/#\d+/);
    expect(text).not.toMatch(/(?:^|[\s(])\/[\w.-]+\/[\w./-]*/);
    expect(text).not.toMatch(/\b[0-9a-f]{7,40}\b/);
    expect(text).not.toMatch(/\b(?:ulw|research|mass|omo|claude|quick-issue|kanban|worker|session)\b/i);
    expect(text).not.toMatch(/\b\d+\s*(?:h|m|s|min)\b|\d+시간(?![째 전후])/);
    for (const word of BANNED_WORDS) expect(text).not.toContain(word);
    const scene = new SyntheticSource().scene;
    const latinData = new Set([...scene.agents.agents.map((a) => a.name), ...scene.settings.models.map((m) => m.id)].flatMap((s) => s.match(/[A-Za-z]{2,}/g) ?? []));
    expect((text.match(/[A-Za-z]{2,}/g) ?? []).filter((w) => !latinData.has(w) && !LATIN_WORDS.includes(w))).toEqual([]);
  });
});

describe("in the default scene", () => {
  const scene = new SyntheticSource().scene, rev = scene.settings.revisions.at(-1);
  const device = Object.keys(rev?.devices?.nodes ?? {})[0];
  const routes = [...SCREENS, "#/goals/G5", ...SETTINGS_SCREENS, `#/settings/device/${encodeURIComponent(device)}`];
  const latinData = new Set([...scene.agents.agents.map((a) => a.name), ...scene.settings.models.map((m) => m.id), "UTC", ...Object.values(rev?.worker?.runners ?? {}).flatMap((r) => [r.model ?? "", r.fallback_model ?? ""].map((v) => v.split("/").at(-1)?.split(":")[0] ?? ""))].flatMap((n) => n.match(/[A-Za-z]{2,}/g) ?? []));

  // Settings name a runner by its tool, or by its key where the tool is unknown. Any other internal name still fails.
  const settings = currentSettings(scene.settings), tools = runnerTable(settings).map(([key]) => runnerName(key, settings)).sort((a, b) => b.length - a.length);

  test.each(routes.flatMap((r) => [[r, true] as const, [r, false] as const]))("%s (wide %s) reads only table words and no internal name", async (hash, wide) => {
    const view = await open(hash, { wide, source: new SyntheticSource({ now: Math.floor(Date.now() / 1000) }) });
    if (hash.startsWith("#/settings")) await waitFor(() => expect(view.container.querySelector("[data-testid=screen-settings], [data-testid=setting-page], [data-testid=device-page]")).not.toBeNull());
    await waitFor(() => expect(view.container.textContent).not.toContain("불러오는 중"));
    const shown = screenText(view.container), text = hash.startsWith("#/settings") ? tools.reduce((rest, tool) => rest.replaceAll(tool, ""), shown) : shown;
    expect(text, "an address with no screen").not.toContain("찾을 수 없음");
    expect(DENIED.filter((p) => p.test(text)).map((p) => `${p} → ${text.match(p)?.[0]}`)).toEqual([]);
    expect(BANNED_WORDS.filter((w) => text.includes(w))).toEqual([]);
    expect([...new Set((text.match(/[A-Za-z]{2,}/g) ?? []).filter((w) => !latinData.has(w) && !ALLOWED_LATIN.includes(w)))]).toEqual([]);
  });
});

describe("freshness, navigation, split view & retired addresses", () => {
  test("unreachable core shows 연결 끊김; down stream shows 갱신 지연 after settle until reconnect", async () => {
    class Offline extends SyntheticSource {
      override async read<N extends RouteName>(_n: N): Promise<ReadResult<Routes[N]>> { return { kind: "failed", offline: true, at: Date.now() / 1000 }; }
    }
    const vOff = render(<App store={new Store(new Offline())} />);
    await waitFor(() => expect(vOff.getByTestId("freshness-line").textContent).toBe("연결 끊김"));
    vOff.unmount();

    vi.useFakeTimers(FAKE_TIMERS);
    const s = new SyntheticSource();
    const v = await open("#/inbox", { wide: true, source: s });
    s.setStreamDown(true);
    await act(async () => s.dropStreams());
    expect(v.getByTestId("freshness-line").textContent).toBe("");
    await act(async () => { await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS); });
    expect(v.getByTestId("freshness-line").textContent).toBe("갱신 지연");
    await act(async () => { await vi.advanceTimersByTimeAsync(BACKOFF_MAX_MS * 2); });
    expect(v.getByTestId("freshness-line").textContent).toBe("갱신 지연");
    s.setStreamDown(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(BACKOFF_MAX_MS); });
    expect(v.getByTestId("freshness-line").textContent).toBe("");
  });

  test("phone to-dos tab, folded wide split view, and retired addresses across widths", async () => {
    const vPhone = await open("#/todos", { wide: false });
    expect([vPhone.getByTestId("screen-title").textContent, vPhone.queryByTestId("back"), vPhone.getByTestId("nav-todos").getAttribute("aria-current")]).toEqual(["내 할 일", null, "page"]);
    expect(vPhone.getByTestId("screen-todos")).toBeTruthy();
    vPhone.unmount();

    const vWide = await open("#/todos", { wide: true });
    expect(vWide.getByTestId("panes").classList.contains("is-folded")).toBe(true);
    expect(vWide.queryByTestId("detail-pane")).toBeNull();
    vWide.unmount();

    for (const wide of [true, false]) {
      for (const h of ["#/inbox", "#/today", "#/due", "#/goals", "#/done", "#/done?agent=ag-1", "#/running", "#/home"]) {
        const v = await open(h, { wide });
        expect(v.getByTestId("screen-todos")).toBeTruthy();
        v.unmount();
      }
      const vAg = await open("#/agents/ag-1", { wide });
      expect(vAg.getByTestId("agent-talk")).toBeTruthy();
      expect(vAg.getByTestId("screen-title").textContent).toBe(new SyntheticSource().scene.agents.agents[0].name);
      vAg.unmount();
      const vSt = await open("#/status", { wide });
      await waitFor(() => expect(vSt.container.querySelector("[data-testid=screen-settings]")).not.toBeNull());
      vSt.unmount();
      for (const h of ["#/cards/k-101", "#/group/k-101?agent=ag-1"]) {
        const vD = await open(h, { wide });
        await waitFor(() => expect(vD.container.querySelector("article.detail")).not.toBeNull());
        vD.unmount();
      }
    }
  });
});

describe("agent talk", () => {
  const parts = (v: ReturnType<typeof render>) => {
    const box = within(v.getByTestId("agent-talk"));
    return { box, field: box.getByRole("textbox", { name: "메시지" }) as HTMLInputElement, send: box.getByRole("button", { name: "보내기" }) as HTMLButtonElement };
  };
  const mineOf = (box: ReturnType<typeof within>) => box.getAllByTestId("talk-mine").map((e: HTMLElement) => e.textContent);
  const tick = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const enter = (field: HTMLInputElement, msg: string) => { field.value = msg; fireEvent.input(field); fireEvent.keyDown(field, { key: "Enter" }); };
  const otherSend = async (source: SyntheticSource, msg = "배포 순서는 정해졌어요?") => {
    const turn = await new SyntheticSource({ scene: source.scene }).agentTalk("ag-1", { parts: [{ type: "text", text: msg }], after_this: false });
    if (!turn.ok) throw new Error("refused");
    const frames = (async () => { for await (const _ of turn.events); })();
    await tick(5_000);
    await frames;
  };
  async function leaveAndReturn(v: ReturnType<typeof render>, msg: string) {
    const first = v.getByTestId("agent-talk-name").textContent;
    enter(parts(v).field, msg);
    await tick(TALK_FRAME_MS);
    fireEvent.click(v.getByTestId("goal-talk-1").querySelector("a")!);
    await tick(200);
    expect(v.getByTestId("agent-talk-name").textContent).not.toBe(first);
    fireEvent.click(v.getByTestId("goal-talk-0").querySelector("a")!);
    await tick(0);
    expect(v.getByTestId("agent-talk-name").textContent).toBe(first);
    return within(v.getByTestId("agent-talk"));
  }

  test("basic talk streaming, no-turn phone view, empty side-card, settings version & no-sidebar version", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const src = new SyntheticSource();
    const v = await open("#/talk/ag-1", { wide: true, source: src });
    const { box, field, send } = parts(v);
    await tick(0);
    expect(v.getByTestId("agent-talk-name").textContent).toBe(src.scene.agents.agents[0].name);
    expect(mineOf(box)).toEqual(["어디까지 왔어요?"]);
    expect(box.getAllByTestId("talk-reply")).toHaveLength(1);
    expect([v.queryByTestId("card-pane"), v.queryByTestId("agent-card")]).toEqual([null, null]);
    enter(field, "오늘 어디까지 했어요?");
    await tick(TALK_FRAME_MS * 4);
    expect([mineOf(box).at(-1), Boolean(box.getByTestId("talk-live")), send.disabled]).toEqual(["오늘 어디까지 했어요?", true, true]);
    await tick(TALK_FRAME_MS * 10);
    expect([box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent, box.queryByTestId("talk-live")]).toEqual([REPLY, null]);
    expect(src.agentTalks.get("ag-1")?.map((m) => m.role)).toEqual(["user", "assistant", "user", "assistant"]);
    expect(src.agentTalks.get("ag-1")?.[2].content).toBe("[LINA app]\n오늘 어디까지 했어요?");
    v.unmount();
    vi.useRealTimers();

    const v2 = await open("#/talk/ag-2", { wide: false });
    await waitFor(() => expect(v2.queryByTestId("talk-loading")).toBeNull());
    expect([v2.queryByTestId("no-turns"), v2.queryByTestId("back"), v2.queryByTestId("agent-card")]).toEqual([null, null, null]);
    expect([v2.container.textContent?.includes("아직 나눈 대화 없음"), v2.container.textContent?.includes("에이전트 · 목표")]).toEqual([false, false]);
    expect(v2.getByRole("button", { name: "뒤로" })).toBeTruthy();
    expect(v2.getAllByTestId("screen-title").map((t) => t.textContent)).toEqual([v2.getByTestId("agent-talk-name").textContent]);
    v2.unmount();

    const vWide2 = await open("#/talk/ag-2", { wide: true });
    expect([vWide2.queryByTestId("agent-card"), vWide2.queryByTestId("agent-card-counts"), vWide2.queryByTestId("card-pane")]).toEqual([null, null, null]);
    expect(vWide2.getByTestId("agent-talk")).toBeTruthy();
    vWide2.unmount();

    const vCore = await open("#/settings/advanced", {
      wide: true,
      source: new (class extends SyntheticSource {
        override async read<N extends RouteName>(n: N, id?: string): Promise<ReadResult<Routes[N]>> {
          const r = await super.read(n, id);
          return n === "status" && r.kind === "data" ? { ...r, data: { ...r.data, core_version: "0.0.1-dev.4310+abc1234567" } as Routes[N] } : r;
        }
      })({ now: Math.floor(Date.now() / 1000) }),
    });
    await waitFor(() => expect(vCore.getByTestId("version-core").textContent).toContain("0.0.1-dev.4310+abc1234567"));
    expect(vCore.getByTestId("version-app").textContent).toContain(APP_VERSION);
    vCore.unmount();

    for (const h of ["#/inbox", "#/talk", "#/status"]) {
      const vb = await open(h, { wide: true });
      expect(vb.getByTestId("sidebar").textContent).not.toContain(APP_VERSION);
      expect(screenText(vb.container)).not.toContain(APP_VERSION);
      vb.unmount();
    }
  });

  test("goal side-panel (wide aside & phone page), previews, [LINA app] blank line & nav-talk shape", async () => {
    const vW = await open("#/talk/ag-1", { wide: true });
    expect(vW.queryByTestId("side-panel")).toBeNull();
    const title = vW.getByTestId("screen-title").textContent, thread = vW.getByTestId("agent-talk");
    act(() => navigate({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" } }));
    await waitFor(() => expect(vW.getByTestId("side-panel").querySelector("article.detail")).not.toBeNull());
    expect([window.location.hash, vW.getByTestId("side-panel").getAttribute("data-form"), vW.getByTestId("screen-title").textContent]).toEqual(["#/talk/ag-1/items/G1", "aside", title]);
    expect([vW.container.querySelector("[data-testid=screen-goals]"), within(vW.getByTestId("side-panel")).queryByTestId("frame-close")]).toEqual([null, null]);
    expect(vW.getByTestId("agent-talk")).toBe(thread);
    expect(vW.getByTestId("side-panel").querySelector(".detail-title")?.textContent).toBe("릴리스 노트 정리");
    fireEvent.click(vW.getByTestId("side-close"));
    await waitFor(() => expect(vW.queryByTestId("side-panel")).toBeNull());
    expect([window.location.hash, vW.getByTestId("agent-talk")]).toEqual(["#/talk/ag-1", thread]);
    vW.unmount();

    const vP = await open("#/talk/ag-1", { wide: false });
    act(() => navigate({ name: "talk", id: "ag-1", side: { kind: "item", id: "G1" } }));
    await waitFor(() => expect(vP.container.querySelector("article.detail")).not.toBeNull());
    const sheet = vP.getByTestId("side-panel");
    expect([window.location.hash, sheet.getAttribute("data-form"), sheet.getAttribute("data-height"), vP.container.querySelector(".detail-scrim")]).toEqual(["#/talk/ag-1/items/G1", "page", null, null]);
    expect(within(sheet).getByTestId("screen-goal")).toBeTruthy();
    fireEvent.click(vP.getByTestId("side-close"));
    await waitFor(() => expect(vP.queryByTestId("side-panel")).toBeNull());
    expect(window.location.hash).toBe("#/talk/ag-1");
    vP.unmount();

    class Multiline extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const r = await super.agentTalkHistory(agent);
        if (r.kind !== "data") return r;
        const msgs = agent === "ag-3" ? [{ id: "ag3-user", role: "user" as const, content: "[LINA app] web\n배포 전에 확인\n둘째 줄", timestamp: 1 }] : r.data.messages.map((m) => (m.role === "user" ? { ...m, content: m.content.replace(/^\[LINA app\]\n/, "[LINA app]\n\n") } : m));
        return { ...r, data: { ...r.data, messages: msgs } };
      }
    }
    for (const wide of [true, false]) {
      const vm = await open(wide ? "#/talk/ag-1" : "#/talk", { wide, source: new Multiline() });
      const preview = (i: number) => vm.getByTestId(`goal-talk-${i}`).querySelector("[data-testid=talk-preview]");
      await waitFor(() => expect(preview(0)?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
      expect([preview(1), preview(2)]).toEqual([null, null]);
      vm.unmount();
      const vc = await open("#/talk/ag-1", { wide, source: new Multiline() });
      await waitFor(() => expect(vc.getAllByTestId("talk-mine")).toHaveLength(1));
      expect(vc.getByTestId("talk-mine").textContent).toBe("어디까지 왔어요?");
      vc.unmount();
    }

    const shape = (root: Element, group = false) => {
      expect(root.querySelectorAll("[data-testid=talk-stopped], .count.is-stopped-count")).toHaveLength(0);
      expect(root.querySelector("[data-testid=talk-name-line]")?.textContent).not.toMatch(/진행 중 \d|중단됨 \d/);
      const name = root.querySelector("[data-testid=talk-name-line] .one-line")?.textContent;
      expect([root.querySelector("a")?.getAttribute("aria-label"), root.querySelectorAll("[data-testid=talk-running], [data-testid=talk-wait]").length]).toEqual([group ? `${name} 대화` : name, 1]);
      return name;
    };
    const w = await open("#/talk", { wide: true });
    const sidebar = [0, 1, 2].map((i) => shape(w.getByTestId(`goal-talk-${i}`), true));
    expect(sidebar.filter(Boolean)).toHaveLength(3);
    w.unmount();
    const ph = await open("#/talk", { wide: false });
    expect([0, 1, 2].map((i) => shape(ph.getByTestId(`goal-talk-${i}`), true))).toEqual(sidebar);
  });

  test("slow initial history, duplicate sends & other-device merges (#154, #155, #205, #209)", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    let relSlow = () => {};
    const gSlow = new Promise<void>((r) => (relSlow = r));
    const sSlow = new SyntheticSource();
    const realHist = sSlow.agentTalkHistory.bind(sSlow);
    sSlow.agentTalkHistory = async (a) => { await gSlow; return realHist(a); };
    const v1 = await open("#/talk/ag-2", { wide: true, source: sSlow });
    enter(parts(v1).field, "오늘 어디까지 했어요?");
    await tick(TALK_FRAME_MS * 12);
    relSlow();
    await tick(TALK_FRAME_MS * 12);
    expect(mineOf(parts(v1).box)).toEqual(["오늘 어디까지 했어요?"]);
    expect(parts(v1).box.getAllByTestId("talk-reply").map((e) => e.querySelector(".talk-bubble")?.textContent)).toEqual([REPLY]);
    v1.unmount();

    const s2 = new SyntheticSource();
    const v2 = await open("#/talk/ag-1", { wide: true, source: s2 });
    await tick(0);
    await otherSend(s2);
    expect(mineOf(parts(v2).box)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
    expect(parts(v2).box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent).toBe(REPLY);
    expect(v2.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent).toBe(REPLY);
    enter(parts(v2).field, "오늘 어디까지 했어요?");
    await tick(5_000);
    expect([mineOf(parts(v2).box), parts(v2).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?", "배포 순서는 정해졌어요?", "오늘 어디까지 했어요?"], 3]);
    v2.unmount();

    const s3 = new SyntheticSource(), r3 = s3.agentTalkHistory.bind(s3), rels: (() => void)[] = [];
    let held3 = true;
    s3.agentTalkHistory = async (a) => { const snap = await r3(a); if (held3) await new Promise<void>((r) => rels.push(r)); return snap; };
    const v3 = await open("#/talk/ag-1", { wide: true, source: s3 });
    await tick(0);
    await otherSend(s3);
    held3 = false; rels.forEach((f) => f());
    await tick(6_000);
    expect(mineOf(parts(v3).box)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
    v3.unmount();

    for (const holdHist of [false, true]) {
      let ref = () => {}, lnd = () => {}, held = false;
      const pRef = new Promise<void>((r) => (ref = r)), pLnd = new Promise<void>((r) => (lnd = r));
      const sx = new SyntheticSource(), rx = sx.agentTalkHistory.bind(sx);
      sx.agentTalk = async () => { await pRef; return { ok: false as const, status: 503, code: null }; };
      if (holdHist) sx.agentTalkHistory = async (a) => { if (held) await pLnd; return rx(a); };
      const vx = await open("#/talk/ag-1", { wide: true, source: sx });
      await tick(0);
      if (holdHist) {
        held = true;
        await otherSend(sx);
        enter(parts(vx).field, "곧 거절될 말");
        await tick(0);
        lnd();
        await tick(1_000);
      } else {
        enter(parts(vx).field, "곧 거절될 말");
        await tick(0);
        await otherSend(sx);
      }
      ref();
      await tick(6_000);
      expect(mineOf(parts(vx).box)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
      vx.unmount();
    }

    let lnd5 = () => {}, held5 = false, landed5 = false;
    const pLnd5 = new Promise<void>((r) => (lnd5 = r)), s5 = new SyntheticSource(), r5 = s5.agentTalkHistory.bind(s5);
    s5.agentTalkHistory = async (a) => { const snap = await r5(a); if (held5) await pLnd5; else if (landed5) await new Promise<never>(() => undefined); return snap; };
    const v5 = await open("#/talk/ag-1", { wide: true, source: s5 });
    await tick(0); held5 = true; await otherSend(s5);
    (s5 as unknown as { talked: () => void }).talked = () => undefined;
    enter(parts(v5).field, "끝까지 가는 말"); await tick(10_000);
    held5 = false; landed5 = true; lnd5(); await tick(0);
    expect(mineOf(parts(v5).box)).toContain("끝까지 가는 말");
    v5.unmount();

    const sCut = new SyntheticSource();
    sCut.agentTalk = async () => ({ ok: true as const, events: (async function* () { yield { event: "assistant.delta", data: { delta: "반쯤 쓴 답" } } as AgentTalkEvent; throw new Error("stream cut"); })() });
    const vCut = await open("#/talk/ag-1", { wide: true, source: sCut });
    await tick(0); enter(parts(vCut).field, "끊길 말"); await tick(TALK_FRAME_MS * 10);
    const bubbles = () => parts(vCut).box.getAllByTestId("talk-reply").map((e) => e.querySelector(".talk-bubble")?.textContent);
    expect([mineOf(parts(vCut).box), bubbles().at(-1)]).toEqual([["어디까지 왔어요?", "끊길 말"], "반쯤 쓴 답"]);
    await otherSend(sCut, "다른 기기에서 보낸 말");
    const mineCut = mineOf(parts(vCut).box);
    expect([mineCut.includes("다른 기기에서 보낸 말"), mineCut.filter((l: string | null) => l === "끊길 말").length, bubbles().includes("반쯤 쓴 답")]).toEqual([true, 1, true]);
  });

  test("switching windows mid-turn, overlap completion, duplicate texts, refusals, broken reply & missing agent", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const s1 = new SyntheticSource();
    const v1 = await open("#/talk/ag-1", { wide: true, source: s1 });
    await tick(0);
    const b1 = await leaveAndReturn(v1, "오늘 어디까지 했어요?");
    expect([mineOf(b1), Boolean(b1.getByTestId("talk-live")), parts(v1).send.disabled]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], true, true]);
    await tick(TALK_FRAME_MS * 10);
    expect([mineOf(b1), b1.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent, b1.queryByTestId("talk-live")]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], REPLY, null]);
    expect(s1.agentTalks.get("ag-1")?.map((m) => m.role)).toEqual(["user", "assistant", "user", "assistant"]);
    fireEvent.click(v1.getByTestId("goal-talk-1").querySelector("a")!); await tick(0);
    fireEvent.click(v1.getByTestId("goal-talk-0").querySelector("a")!); await tick(0);
    expect([mineOf(parts(v1).box), parts(v1).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], 2]);
    v1.unmount();

    for (const order of ["after", "before"] as const) {
      let rel = () => {}, sent = false;
      const gate = new Promise<void>((r) => (rel = r)), so = new SyntheticSource(), ro = so.agentTalkHistory.bind(so), to = so.agentTalk.bind(so);
      so.agentTalk = async (...args) => { if (args[0] === "ag-1") sent = true; return to(...args); };
      so.agentTalkHistory = async (a) => {
        const res = await ro(a);
        if (a !== "ag-1" || !sent || res.kind !== "data") return res;
        if (order === "after") { await gate; return ro(a); }
        if (res.data.messages.some((m) => m.content === "[LINA app]\n오늘 어디까지 했어요?")) return res;
        return { ...res, data: { ...res.data, messages: [...res.data.messages, { id: "overlap-user", role: "user" as const, content: "[LINA app]\n오늘 어디까지 했어요?", timestamp: null }, { id: "overlap-reply", role: "assistant" as const, content: REPLY, timestamp: null }] } };
      };
      const vo = await open("#/talk/ag-1", { wide: true, source: so });
      await tick(0);
      const bo = await leaveAndReturn(vo, "오늘 어디까지 했어요?");
      await tick(TALK_FRAME_MS * 12);
      rel();
      await tick(0);
      expect([mineOf(bo), bo.getAllByTestId("talk-reply").length, bo.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], 2, REPLY]);
      vo.unmount();
    }

    const vDup = await open("#/talk/ag-1", { wide: true, source: new SyntheticSource() });
    await tick(0);
    for (let n = 0; n < 2; n++) { enter(parts(vDup).field, "오늘 어디까지 했어요?"); await tick(TALK_FRAME_MS * 12); }
    expect([mineOf(parts(vDup).box), parts(vDup).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?", "오늘 어디까지 했어요?"], 3]);
    vDup.unmount();

    let ref = () => {}, posts = 0;
    const gRef = new Promise<void>((r) => (ref = r)), sRef = new SyntheticSource();
    sRef.agentTalk = async () => { posts += 1; await gRef; return { ok: false as const, status: 503, code: null }; };
    const vRef = await open("#/talk/ag-1", { wide: true, source: sRef });
    await tick(0);
    const bRef = await leaveAndReturn(vRef, "오늘 어디까지 했어요?");
    expect(parts(vRef).send.disabled).toBe(true);
    enter(parts(vRef).field, "또 보냅니다"); await tick(0);
    expect(posts).toBe(1);
    ref(); await tick(0);
    expect(vRef.getByTestId("agent-talk").textContent).toContain("에이전트 연결 안 됨");
    expect([mineOf(bRef), parts(vRef).send.disabled]).toEqual([["어디까지 왔어요?"], false]);
    vRef.unmount();

    const sBrk = new SyntheticSource(), tBrk = sBrk.agentTalk.bind(sBrk);
    sBrk.agentTalk = async (a, b, sig) => {
      const r = await tBrk(a, b, sig);
      if (!r.ok) return r;
      const evs = r.events;
      return { ok: true as const, events: (async function* () { let c = 0; for await (const ev of evs) { if (++c > 4) throw new Error("stream cut"); yield ev; } })() };
    };
    const vBrk = await open("#/talk/ag-1", { wide: true, source: sBrk });
    await tick(0);
    const bBrk = await leaveAndReturn(vBrk, "오늘 어디까지 했어요?");
    await tick(TALK_FRAME_MS * 10);
    expect([mineOf(bBrk), bBrk.queryByTestId("talk-live"), bBrk.getByTestId("write-error").textContent]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], null, "답을 받지 못함"]);
    vBrk.unmount();
    vi.useRealTimers();

    const vBusy = await open("#/talk/ag-1", { wide: true, source: new SyntheticSource({ talk: "busy" }) });
    enter(parts(vBusy).field, "오늘 어디까지 했어요?");
    await waitFor(() => expect(parts(vBusy).box.getByTestId("write-error").textContent).toBe("에이전트가 바쁨"));
    expect(parts(vBusy).field.value).toBe("오늘 어디까지 했어요?");
    vBusy.unmount();

    for (const wide of [true, false]) {
      const vm = await open("#/talk/ag-zz9", { wide });
      const missing = await waitFor(() => vm.getByTestId("talk-missing"));
      expect(missing.textContent).toContain("찾을 수 없는 대화");
      expect(within(missing).getByRole("link", { name: "대화" }).getAttribute("href")).toBe("#/talk");
      expect([vm.queryByRole("textbox", { name: "메시지" }), vm.queryByRole("button", { name: "보내기" })]).toEqual([null, null]);
      expect(screenText(vm.container)).not.toContain("ag-zz9");
      vm.unmount();
    }
  });

  test("the doing line names the sending and the answering and is a plain button again after", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    let ans = () => {};
    const gAns = new Promise<void>((r) => (ans = r)), sH = new SyntheticSource(), tH = sH.agentTalk.bind(sH);
    sH.agentTalk = async (a, b, sig) => { await gAns; return tH(a, b, sig); };
    const vH = await open("#/talk/ag-1", { wide: true, source: sH });
    const status = () => vH.getByTestId("goal-talk-0").querySelector(".goal-agent-state")?.textContent;
    const { box, field, send } = parts(vH), line = () => box.queryByTestId("doing-line");
    expect([field.tagName, send.textContent, send.disabled, line()?.tagName]).toEqual(["TEXTAREA", "", true, "BUTTON"]);
    field.value = "가짜 질문 하나";
    fireEvent.input(field);
    await waitFor(() => expect(send.disabled).toBe(false));
    fireEvent.click(send);
    await waitFor(() => expect(box.getAllByTestId("talk-mine").at(-1)?.dataset.state).toBe("sending"));
    expect([send.disabled, line()?.textContent]).toEqual([true, "보내는 중"]);
    expect(status()).toBe("진행 중");
    ans();
    await waitFor(() => expect(box.getAllByTestId("talk-live")).toHaveLength(1));
    expect([send.disabled, line()?.textContent]).toEqual([true, "답하는 중"]);
    expect(status()).toBe("답하는 중");
    expect(vH.getByTestId("agent-talk").querySelector(".agent-talk-turns")?.textContent).not.toContain("답하는 중");
    await tick(TALK_FRAME_MS * 20);
    await waitFor(() => expect(box.queryAllByTestId("talk-live")).toHaveLength(0), { timeout: 5000 });
    expect([line()?.tagName, line()?.textContent]).toEqual(["BUTTON", "릴리스 노트 정리"]);
    expect(status()).toBe("진행 중");
    vH.unmount();
  });

  test("a refused message gives the goal list its last line back without another history read", async () => {
    let refP = () => {}, readingP = true;
    const readsP: Promise<unknown>[] = [];
    const gP = new Promise<void>((r) => (refP = r)), sP = new SyntheticSource(), rP = sP.agentTalkHistory.bind(sP);
    sP.agentTalk = async () => { await gP; return { ok: false as const, status: 503, code: null }; };
    sP.agentTalkHistory = (a) => { const read = readingP ? rP(a) : new Promise<never>(() => undefined); if (readingP) readsP.push(read); return read; };
    const vP = await open("#/talk/ag-1", { wide: true, source: sP });
    const prevP = () => vP.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    const before = "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.";
    await waitFor(() => expect(prevP()).toBe(before));
    // A read still open here could bring the old line back in the rollback's place.
    await act(async () => { await Promise.all(readsP); });
    readingP = false;
    fieldValueClick(vP, "오늘 어디까지 했어요?");
    await waitFor(() => expect(prevP()).toBe("오늘 어디까지 했어요?"));
    refP();
    await waitFor(() => expect(parts(vP).box.getByTestId("write-error")).toBeTruthy());
    expect(prevP()).toBe(before);
    vP.unmount();
  });

  test("a first history read that answers late does not replace the sent message in the goal list", async () => {
    let relL = () => {}, cutL = () => {}, lateL: Promise<unknown> | undefined;
    const sL = new SyntheticSource(), rL = sL.agentTalkHistory.bind(sL);
    sL.agentTalk = async () => ({ ok: true as const, events: (async function* () { await new Promise<void>((r) => (cutL = r)); throw new Error("stream cut"); })() });
    const gL = new Promise<void>((r) => (relL = r));
    sL.agentTalkHistory = (a) => { if (a !== "ag-1" || lateL) return rL(a); const read = rL(a).then(async (r) => { await gL; return r; }); lateL = read; return read; };
    const vL = await open("#/talk/ag-1", { wide: true, source: sL });
    const prevL = () => vL.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    await waitFor(() => expect(parts(vL).send).toBeTruthy());
    fieldValueClick(vL, "오늘 어디까지 했어요?");
    await waitFor(() => expect(prevL()).toBe("오늘 어디까지 했어요?"));
    relL();
    // The app took this promise first, so it has dealt with the late answer once the promise ends here.
    await act(async () => { await lateL; });
    cutL();
    await waitFor(() => expect(prevL()).toBe("오늘 어디까지 했어요?"));
    vL.unmount();
  });

  test("an unreachable agent keeps the message sending until the answer, then gives its text back", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sU = new SyntheticSource(), rU = sU.agentTalkHistory.bind(sU);
    let postsU = 0;
    sU.agentTalkHistory = async (a) => { await new Promise((r) => setTimeout(r, 30_000)); return a === "ag-1" ? { kind: "failed" as const, offline: false, at: Date.now() / 1000 } : rU(a); };
    sU.agentTalk = async () => { postsU += 1; await new Promise((r) => setTimeout(r, 60_000)); return { ok: false as const, status: 503, code: "gateway_unreachable" }; };
    const vU = await open("#/talk/ag-1", { wide: true, source: sU });
    await tick(0);
    expect(parts(vU).box.getByTestId("talk-loading").textContent).toBe("불러오는 중");
    enter(parts(vU).field, "지금 상태 알려 주세요");
    await tick(0);
    expect([mineOf(parts(vU).box), parts(vU).box.getByTestId("talk-mine").dataset.state, parts(vU).field.value, postsU]).toEqual([["지금 상태 알려 주세요"], "sending", "", 1]);
    await tick(30_000);
    expect([parts(vU).box.queryByTestId("talk-loading"), parts(vU).box.getByTestId("talk-mine").dataset.state]).toEqual([null, "sending"]);
    await tick(35_000);
    expect([parts(vU).box.getByTestId("write-error").textContent, parts(vU).box.queryAllByTestId("talk-mine").length, parts(vU).field.value]).toEqual(["에이전트 연결 안 됨", 0, "지금 상태 알려 주세요"]);
    vU.unmount();
  });

  test("a slow history does not repeat a message answered meanwhile", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sH1 = new SyntheticSource(), rH1 = sH1.agentTalkHistory.bind(sH1);
    sH1.agentTalkHistory = async (a) => { await new Promise((r) => setTimeout(r, 30_000)); return rH1(a); };
    const vH1 = await open("#/talk/ag-1", { wide: true, source: sH1 });
    await tick(0); enter(parts(vH1).field, "오늘 어디까지 했어요?"); await tick(TALK_FRAME_MS * 10);
    expect(mineOf(parts(vH1).box)).toEqual(["오늘 어디까지 했어요?"]);
    await tick(30_000);
    expect([mineOf(parts(vH1).box), parts(vH1).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?", "오늘 어디까지 했어요?"], 2]);
    vH1.unmount();
  });

  test("a refused message with the words of an older one leaves only the older one of a slow history", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sH2 = new SyntheticSource(), rH2 = sH2.agentTalkHistory.bind(sH2);
    sH2.agentTalkHistory = async (a) => { await new Promise((r) => setTimeout(r, 30_000)); return rH2(a); };
    sH2.agentTalk = async () => { await new Promise((r) => setTimeout(r, 40_000)); return { ok: false as const, status: 503, code: "gateway_unreachable" }; };
    const vH2 = await open("#/talk/ag-1", { wide: true, source: sH2 });
    await tick(0); enter(parts(vH2).field, "어디까지 왔어요?"); await tick(30_000);
    expect(mineOf(parts(vH2).box)).toEqual(["어디까지 왔어요?", "어디까지 왔어요?"]);
    await tick(15_000);
    expect([mineOf(parts(vH2).box), parts(vH2).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?"], 1]);
    vH2.unmount();
  });

  test("a repeated message is shown once beside a slow history stamped by another clock", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sSnap = new SyntheticSource(), rSnap = sSnap.agentTalkHistory.bind(sSnap), tSnap = sSnap.agentTalk.bind(sSnap);
    let took: string | null = null, tookId: string | undefined;
    (sSnap as unknown as { talked: () => void }).talked = () => undefined;
    sSnap.agentTalk = async (a, b, sig) => { const r = await tSnap(a, b, sig); if (r.ok) { took = talkText(b); tookId = b.id; } return r; };
    sSnap.agentTalkHistory = async (a) => {
      const r = await rSnap(a);
      if (r.kind === "data") {
        const now = Date.now() / 1000;
        r.data.messages.forEach((m, i) => (m.timestamp = now - 60 + i));
        if (took) r.data.messages.push({ id: tookId ? sentMessageId(a, tookId) : `user-${a}-${now}`, role: "user", content: `${APP_FIRST_LINE}\n${took}`, timestamp: now });
      }
      await new Promise((res) => setTimeout(res, 30_000));
      return r;
    };
    const vSnap = await open("#/talk/ag-1", { wide: true, source: sSnap });
    await tick(0); enter(parts(vSnap).field, "어디까지 왔어요?"); await tick(TALK_FRAME_MS * 20); await tick(60_000);
    expect([mineOf(parts(vSnap).box), parts(vSnap).box.getAllByTestId("talk-reply").length]).toEqual([["어디까지 왔어요?", "어디까지 왔어요?"], 2]);
  });

  function fieldValueClick(v: ReturnType<typeof render>, msg: string) {
    const { field, send } = parts(v);
    field.value = msg;
    fireEvent.input(field);
    fireEvent.click(send);
  }
});

describe("task detail line, stopped reasons & test environment teardown", () => {
  test("open/planned task line & stopped task result / reasonless state", async () => {
    for (const [id, state] of [["k-102", "running"], ["T11", "stuck"]] as const) {
      for (const hash of [`#/items/${id}`, `#/todos?detail=${id}`]) {
        const src = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
        const t = src.scene.rows.find((r) => r.id === id);
        if (t?.kind !== "task" || t.state !== state) throw new Error(`${id} not ${state}`);
        t.line = "가짜 목록 셋을 차례로 맞추는 중";
        const v = await open(hash, { wide: true, source: src });
        const d = await waitFor(() => v.getByTestId("screen-item"), { timeout: 5_000 });
        await waitFor(() => expect(within(d).getByTestId("task-line").textContent, hash).toBe("가짜 목록 셋을 차례로 맞추는 중"));
        v.unmount();
      }
    }
    const sPlan = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const tPlan = sPlan.scene.rows.find((r) => r.id === "k-106");
    if (tPlan?.kind !== "task" || tPlan.state !== "not_started") throw new Error("k-106 not planned");
    tPlan.line = "가짜 목록 셋을 차례로 맞추는 중";
    const vPlan = await open("#/items/k-106", { wide: true, source: sPlan });
    const dPlan = await waitFor(() => vPlan.getByTestId("screen-item"), { timeout: 5_000 });
    await waitFor(() => expect(within(dPlan).getByTestId("state")).toBeTruthy());
    expect(within(dPlan).queryByTestId("task-line")).toBeNull();
    vPlan.unmount();

    const vStop = await open("#/items/k-103", { wide: true });
    expect([vStop.getByTestId("screen-item").querySelector("[data-testid=state]")?.textContent, vStop.getByTestId("stop-reason").textContent]).toEqual(["중단됨", "응답이 없어 중단됨"]);
    vStop.unmount();

    const sRun = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), tRun = sRun.scene.rows.find((r) => r.id === "k-103");
    if (tRun?.kind !== "task") throw new Error("no k-103");
    tRun.detail = [];
    tRun.task.runs[2].line = "응답 없음";
    const vRun = await open("#/items/k-103", { wide: true, source: sRun });
    expect(vRun.getByTestId("stop-reason").textContent).toBe("응답 없음");
    vRun.unmount();

    const reasonless = () => {
      const s = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), t = s.scene.rows.find((r) => r.id === "k-103");
      if (t?.kind !== "task") throw new Error("no k-103");
      t.detail = []; t.line = "";
      for (const r of t.task.runs) r.line = null;
      return s;
    };
    const vR1 = await open("#/items/k-103", { wide: true, source: reasonless() });
    expect(vR1.getByTestId("screen-item").querySelector("[data-testid=state]")?.textContent).toBe("중단됨");
    expect(vR1.queryByTestId("stop-reason")).toBeNull();
    expect(vR1.container.textContent).not.toContain("이유 없음");
    vR1.unmount();

    const vR2 = await open("#/goals/G2", { wide: true, source: reasonless() });
    await waitFor(() => expect(vR2.container.querySelector('[data-testid=row] a[href="#/items/k-103"]')).not.toBeNull());
    expect(vR2.container.querySelector('[data-testid=row] a[href="#/items/k-103"] [data-testid=state]')?.textContent).toBe("중단됨");
    expect(vR2.container.textContent).not.toContain("이유 없음");
  });

  test("an effect left pending when the environment is torn down does not throw", async () => {
    const container = document.createElement("div");
    document.body.append(container);
    function Pending() { const [ran, setRan] = useState(false); useEffect(() => setRan(true), []); return <span>{ran ? "ran" : "pending"}</span>; }
    renderPreact(<Pending />, container);
    const { flushAfterPaint } = (await import("./test-setup")) as { flushAfterPaint?: () => Promise<void> };
    await flushAfterPaint?.();
    const cancelAnimationFrame = globalThis.cancelAnimationFrame;
    delete (globalThis as { cancelAnimationFrame?: typeof globalThis.cancelAnimationFrame }).cancelAnimationFrame;
    let text: string | null;
    try {
      await new Promise((r) => setTimeout(r, 60));
      text = container.textContent;
    } finally {
      globalThis.cancelAnimationFrame = cancelAnimationFrame;
      renderPreact(null, container);
      container.remove();
    }
    expect(text).toBe("ran");
    expect(flushAfterPaint).toBeTypeOf("function");
  });
});
