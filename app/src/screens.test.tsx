import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { render as renderPreact } from "preact";
import { useEffect, useState } from "preact/hooks";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { AgentTalkEvent, RouteName } from "./api/client";
import { App } from "./app";
import { AGENT_REPLY_DELTAS, APP_FIRST_LINE, STREAM_TICK_MS, SyntheticSource, TALK_FRAME_MS, TALK_REPLY_DELTAS } from "./data/synthetic-source";
import type { ReadResult, Source } from "./data/source";
import { BACKOFF_MAX_MS, LIVE_SETTLE_MS } from "./data/live";
import { Store } from "./data/store";
import { SCENE_COUNTS } from "./fixtures/synthetic";
import { containsText } from "./text-match";
import { TOAST_MS } from "./ui/actions";
import { APP_VERSION } from "./version";
import { BANNED_WORDS } from "./words";

/**
 * Where a frame shows its open decision (lina-app#161): the head's second line when it reads the decision row's two lines,
 * else the decision box. Null while no decision box stands.
 */
function decisionShown(root: Element): string | null {
  const box = root.querySelector("[data-testid=decision]");
  return box ? `${root.querySelector("[data-testid=head-line]")?.textContent ?? ""} ${box.textContent ?? ""}` : null;
}

const SCREENS = [
  "#/",
  "#/inbox",
  "#/running",
  "#/due",
  "#/done",
  "#/agents/ag-1",
  "#/agents/ag-2",
  "#/agents/ag-3",
  "#/goals",
  "#/goals/G2",
  "#/goals/G4",
  "#/items/T2",
  "#/items/T3",
  "#/cards/k-101",
  "#/cards/k-103",
  "#/status",
  "#/today",
  "#/talk",
  "#/talk/ag-1",
] as const;

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, options: { wide: boolean; source?: Source }) {
  setWide(options.wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const source = options.source ?? new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  if (/^#\/(goals|items|cards)\//.test(hash)) {
    await waitFor(() => expect(view.container.querySelector("article.detail")).not.toBeNull());
    // A card opens on its list row and fills in when its detail answers.
    await waitFor(() => expect(view.container.querySelector("[data-testid=detail-loading]")).toBeNull());
  }
  return view;
}

function screenText(root: Element): string {
  const version = root.querySelector("[data-testid=version]");
  const texts: string[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!version?.contains(node)) texts.push(node.textContent ?? "");
  }
  const labels = [...root.querySelectorAll("[aria-label]")].map((element) => element.getAttribute("aria-label"));
  return [...texts, ...labels].join("\n");
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// The shared term table, written out here so a change to src/words.ts cannot widen it unnoticed.
const STATES = ["예정", "진행 중", "대기", "중단됨", "완료"];
const REASONS = ["결정 필요", "피드백", "검토 필요", "보류", "진행 대기", "응답 없음", "실패", "결과 누락"];
// A wait's word stands for 대기 on a waiting record, and follows another state's word (lina-app#174).
const WAITS = ["결정 대기", "피드백 대기", "다른 일 대기"];
// Latin words the term table allows on screen: the app name, CPU and the services' display names.
const LATIN_WORDS = ["LINA", "CPU", "Claude", "ChatGPT", "Gemini", "Grok", "Cursor"];
// A goal or to-do past its due date says 지남 after its state's words, or alone instead of 예정 (lina-app#221, #225).
// A stopped or waiting row may add the core's own Korean line after its words (a task's `detail`).
const STATE_LINE = new RegExp(`^(?:(?:${WAITS.join("|")}|(?:${STATES.join("|")})(?: · (?:${[...REASONS, ...WAITS].join("|")}))?)(?: · [가-힣 ]+)*(?: · 지남)?|지남)$`);

describe.each([
  ["1280", true],
  ["390", false],
])("at %s", (_width, wide) => {
  test.each(SCREENS)("%s shows only the five states and their reason words", async (hash) => {
    const view = await open(hash, { wide });
    const labels = [...view.container.querySelectorAll("[data-testid=state]")].map((element) => element.textContent ?? "");
    for (const label of labels) expect(label).toMatch(STATE_LINE);
    expect(screenText(view.container)).not.toMatch(/\b(?:planned|in_progress|waiting|stopped|done|unresponsive|no_response|blocked_by_item|result_missing|review|decision|feedback|hold|failed|rejected|cancelled|gate|budget)\b/);
  });

  test.each(SCREENS)("%s shows no ids, paths, numbers of record, tool names or banned words", async (hash) => {
    const view = await open(hash, { wide });
    const text = screenText(view.container);
    expect(text).not.toMatch(/\b[GT]\d+\b/);
    expect(text).not.toMatch(/\bt_\w+|\bOT-\w+|\b(?:ag|kg|k|acct|check)-\w+|\br\d+\b/);
    expect(text).not.toMatch(/#\d+/);
    expect(text).not.toMatch(/(?:^|[\s(])\/[\w.-]+\/[\w./-]*/);
    expect(text).not.toMatch(/\b[0-9a-f]{7,40}\b/);
    expect(text).not.toMatch(/\b(?:ulw|research|mass|omo|quick-issue|lina-worker|kanban|worker|session)\b/i);
    expect(text).not.toMatch(/\b\d+\s*(?:h|m|s|min)\b|\d+시간(?![째 전후])/);
    for (const word of BANNED_WORDS) expect(text).not.toContain(word);
    const scene = new SyntheticSource().scene;
    // Data the screen shows may be Latin: the agents' invented names, the model ids a run used (named as 설정 names
    // them) and the model and machine names usage lists.
    const names = new Set([...scene.agents.agents.map((agent) => agent.name), ...scene.settings.models.map((model) => model.id)]);
    const latinData = new Set([...names].flatMap((name) => name.match(/[A-Za-z]{2,}/g) ?? []));
    const latin = (text.match(/[A-Za-z]{2,}/g) ?? []).filter((word) => !latinData.has(word) && !LATIN_WORDS.includes(word));
    expect(latin).toEqual([]);
  });
});

// lina-app#125: every route, in the default scene and in `&runs=ended`, read as a person reads it. No phrase the owner's
// table rules out, no internal name (a runner, a rule, a machine id, the proxy, a revision, the owner's id), and no
// Latin word but the allowed ones and the names the data gives (agents, models, usage rows).
const SETTINGS_SCREENS = ["#/settings", "#/settings/default-runner", "#/settings/fallback", "#/settings/runner/omo", "#/settings/runner/codex", "#/settings/runner/codex/model", "#/settings/rule-new", "#/settings/models", "#/settings/history"];
const DENIED = [
  /\d+\s*(?:분|시간|일)째/,
  /끝남|끝난 것|작업 마침|소식이 끊김|오래됨|검토 반려/,
  /설정 r\d+/,
  /\bOCX\b/,
  /\b(?:omo|codex|dsh|quick|docs)\b/,
  /\b(?:machine|files|laptop|phone)-[a-z]\b/,
  /\b(?:owner|local)\b/,
  /(?:^|\n)카드(?: · |\n|$)/,
  /(?:^|\n| )나 확인 필요/,
];
const ALLOWED_LATIN = ["LINA", "CPU", "CLI", "Claude", "ChatGPT", "Gemini", "Grok", "Cursor"];

describe("in the default scene", () => {
  const scene = new SyntheticSource().scene;
  const settings = scene.settings.revisions.at(-1);
  const device = Object.keys(settings?.devices?.workers ?? {})[0];
  const routes = [...SCREENS, "#/goals/G5", ...SETTINGS_SCREENS, `#/settings/device/${encodeURIComponent(device)}`];
  const dataNames = [
    ...scene.agents.agents.map((agent) => agent.name),
    ...scene.settings.models.map((model) => model.id),
    ...scene.devices.machines.map((machine) => machine.name),
    ...Object.values(settings?.worker?.runners ?? {}).flatMap((runner) => [runner.model ?? "", runner.fallback_model ?? ""].map((value) => value.split("/").at(-1)?.split(":")[0] ?? "")),
  ];
  const latinData = new Set(dataNames.flatMap((name) => name.match(/[A-Za-z]{2,}/g) ?? []));

  test.each(routes.flatMap((route) => [[route, true] as const, [route, false] as const]))("%s (wide %s) reads only table words and no internal name", async (hash, wide) => {
    const view = await open(hash, { wide, source: new SyntheticSource({ now: Math.floor(Date.now() / 1000) }) });
    if (hash.startsWith("#/settings")) await waitFor(() => expect(view.container.querySelector("[data-testid=screen-settings], [data-testid=setting-page]")).not.toBeNull());
    await waitFor(() => expect(view.container.textContent).not.toContain("불러오는 중"));
    const text = screenText(view.container);
    expect(DENIED.filter((pattern) => pattern.test(text)).map((pattern) => `${pattern} → ${text.match(pattern)?.[0]}`)).toEqual([]);
    expect(BANNED_WORDS.filter((word) => text.includes(word))).toEqual([]);
    const latin = (text.match(/[A-Za-z]{2,}/g) ?? []).filter((word) => !latinData.has(word) && !ALLOWED_LATIN.includes(word));
    expect([...new Set(latin)]).toEqual([]);
  });
});

function count(element: Element | null): number {
  return Number(element?.textContent ?? "0");
}

function stoppedRows(root: Element | null): number {
  return root ? root.querySelectorAll("[data-testid=row].is-stopped").length : 0;
}


function rowsIn(root: Element | null): number {
  return root ? root.querySelectorAll("[data-testid=row]").length : 0;
}

describe("machines, quota and checks", () => {

  test("a refused restart shows the core's line on the row", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    source.restartDevice = async () => ({ ok: false as const, status: 502, detail: "the node refused" });
    const view = await open("#/status", { wide: true, source });
    const machine = source.scene.devices.machines[0];
    fireEvent.click(view.getByRole("button", { name: `${machine.name} 서비스 다시 시작` }));
    fireEvent.click(view.getByRole("button", { name: "작업 실행기" }));
    fireEvent.click(view.getByRole("button", { name: "다시 시작" }));
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe("기기가 거절함"));
    expect(view.queryByRole("dialog")).toBeNull();
  });

  test("the third panel keeps failing and stale checks open and folds the passing ones", async () => {
    const view = await open("#/status", { wide: true });
    const list = view.getByRole("list", { name: "점검" });
    const rows = [...list.querySelectorAll(".status-check-row")];
    expect(rows.map((row) => row.querySelector(".row-body")?.getAttribute("aria-label"))).toEqual(["백업 회선 · 응답 없음 · 실패 · 12분 전", "대기 봇 · 연결 끊김 · 갱신 지연 · 3시간 전"]);
    expect(rows.map((row) => row.querySelector(".check-state")?.textContent)).toEqual(["실패", "갱신 지연"]);
    expect(rows.map((row) => row.className)).toEqual(["row status-check-row is-failing", "row status-check-row is-stale"]);
    // `check-row` is the to-do row with a check box: it indents past the box and lets the title size the row, so a
    // 점검 row must not carry it (the trail would no longer sit at the row's right edge).
    for (const row of rows) expect(row.classList.contains("check-row")).toBe(false);
    const fold = list.querySelectorAll(".status-check-fold");
    expect(fold).toHaveLength(1);
    expect(fold[0].textContent).toBe("정상 3");
    expect(view.queryByTestId("checks-empty")).toBeNull();
  });
});

describe("every count equals the length of the list it labels", () => {
  test("sidebar rows and their screens", async () => {
    const pairs: [string, string][] = [
      ["nav-inbox", "#/inbox"],
      ["nav-running", "#/running"],
      ["nav-due", "#/due"],
      ["nav-done", "#/done"],
      ["nav-goals", "#/goals"],
    ];
    for (const [nav, hash] of pairs) {
      const view = await open(hash, { wide: true });
      const shown = count(view.getByTestId(nav).querySelector("[data-testid=nav-count]"));
      const red = count(view.getByTestId(nav).querySelector("[data-testid=nav-stopped]"));
      // The home lists the running cards and the stopped ones in their own lists; waiting and finished cards follow.
      const list = nav === "nav-running" ? view.container.querySelector('.list-pane [aria-label="진행 중인 작업"]') : view.container.querySelector(".list-pane .list");
      const stopped = nav === "nav-running" ? view.container.querySelector('.list-pane [aria-label="중단됨"]') : list;
      expect(shown).toBeGreaterThan(0);
      expect(red).toBe(stoppedRows(stopped));
      expect(rowsIn(list) - stoppedRows(list)).toBe(shown);
      view.unmount();
    }
  });

  test("agent rows count their running cards, hidden at 0", async () => {
    for (const index of [0, 1, 2]) {
      const view = await open(`#/agents/ag-${index + 1}`, { wide: true });
      const nav = view.getByTestId(`nav-agent-${index}`);
      const running = view.queryByTestId("section-running");
      expect(rowsIn(running) - stoppedRows(running)).toBe(count(nav.querySelector("[data-testid=nav-count]")));
      expect(stoppedRows(running)).toBe(count(nav.querySelector("[data-testid=nav-stopped]")));
      for (const id of ["running", "review", "goals"]) {
        const head = view.getByTestId(`agent-count-${id}`);
        const section = view.queryByTestId(`section-${id}`);
        expect(rowsIn(section) - stoppedRows(section)).toBe(count(head.querySelector(".count")));
        expect(stoppedRows(section)).toBe(count(head.querySelector("[data-testid=stopped-count]")));
      }
      view.unmount();
    }
  });

  test("group headers count their rows", async () => {
    for (const hash of ["#/inbox", "#/due", "#/agents/ag-2"]) {
      const view = await open(hash, { wide: true });
      const sections = view.container.querySelectorAll(".list-pane [data-testid^=section-]");
      expect(sections.length).toBeGreaterThan(0);
      for (const section of sections) {
        const head = section.querySelector("[data-testid=count]");
        if (!head) continue;
        expect(rowsIn(section) - stoppedRows(section)).toBe(count(head));
        expect(stoppedRows(section)).toBe(count(section.querySelector("[data-testid=stopped-count]")));
      }
      view.unmount();
    }
  });
});

/** The synthetic scene with some reads failing; its writes are the synthetic source's own. */
class FailingSource extends SyntheticSource {
  constructor(
    private readonly failing: (name: RouteName) => "offline" | "failed" | null,
    options: ConstructorParameters<typeof SyntheticSource>[0] = {},
  ) {
    super(options);
  }
  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<import("./api/client").Routes[N]>> {
    const failure = this.failing(name);
    if (failure) return { kind: "failed", offline: failure === "offline", at: Date.now() / 1000 };
    return super.read(name, id);
  }
}

describe("freshness", () => {
  beforeEach(() => setWide(true));

  test("an unreachable core reads 연결 끊김", async () => {
    setWide(true);
    window.history.replaceState(null, "", "/app/#/inbox");
    const view = render(<App store={new Store(new FailingSource(() => "offline"))} />);
    await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe("연결 끊김"));
  });

  test("with the stream open the line shows no word (lina-app#187); down past the settle time, it reads 갱신 지연 until a reconnect", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const view = await open("#/inbox", { wide: true, source });
      source.setStreamDown(true);
      await act(async () => source.dropStreams());
      // The word holds for the settle time, so a drop mended sooner never shows (lina-app#150).
      expect(view.getByTestId("freshness-line").textContent).toBe("");
      await act(async () => {
        await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS);
      });
      expect(view.getByTestId("freshness-line").textContent).toBe("갱신 지연");
      await act(async () => {
        await vi.advanceTimersByTimeAsync(BACKOFF_MAX_MS * 2);
      });
      expect(view.getByTestId("freshness-line").textContent).toBe("갱신 지연");
      source.setStreamDown(false);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(BACKOFF_MAX_MS);
      });
      expect(view.getByTestId("freshness-line").textContent).toBe("");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("phone navigation", () => {
  test("a row pushes the next screen and back names the screen it returns to; a detail rises as a sheet over its list", async () => {
    const view = await open("#/", { wide: false });
    fireEvent.click(view.getByRole("button", { name: "메뉴" }));
    expect(within(view.getByTestId("sidebar")).getByText("수신함")).toBeTruthy();
    fireEvent.click(view.getByTestId("nav-running").querySelector("a") as HTMLElement);
    await waitFor(() => expect(view.getByTestId("screen-title").textContent).toBe("작업"));
    expect(window.location.hash).toBe("#/running");
    expect(view.getByTestId("back").textContent).toBe("작업");
    const row = view.getByTestId("screen-running").querySelector("[data-testid=row] a") as HTMLElement;
    fireEvent.click(row);
    await waitFor(() => expect(view.container.querySelector("[data-testid=detail-frame] :is([data-testid=screen-card], [data-testid=screen-run])")).not.toBeNull());
    // The list it came from stays under the sheet with its own title and back (lina-app#142).
    expect(view.getByTestId("detail-frame").getAttribute("data-frame")).toBe("sheet");
    expect(view.getByTestId("screen-title").textContent).toBe("작업");
    // While the sheet is open, back reads the screen it returns to: the list under it, by the one name 작업 (lina-app#148).
    expect(view.getByTestId("back").textContent).toBe("작업");
    expect((window.history.state as { stack: string[] }).stack).toEqual(["#/", "#/running", window.location.hash]);
    await act(async () => {
      window.history.back();
      await new Promise((resolve) => window.addEventListener("popstate", resolve, { once: true }));
    });
    await waitFor(() => expect(view.queryByTestId("detail-frame")).toBeNull());
    expect(view.getByTestId("screen-title").textContent).toBe("작업");
  });
});

describe("wide split view", () => {
  test.each(["#/inbox", "#/running", "#/due", "#/done", "#/goals"])("%s with nothing selected folds the detail pane", async (hash) => {
    const view = await open(hash, { wide: true });
    expect(view.getByTestId("panes").classList.contains("is-folded")).toBe(true);
    expect(view.queryByTestId("detail-pane")).toBeNull();
  });

  test("opening a row brings the detail pane back", async () => {
    const view = await open("#/running", { wide: true });
    fireEvent.click(view.getByTestId("screen-running").querySelector("[data-testid=row] a") as HTMLElement);
    await waitFor(() => expect(view.getByTestId("detail-pane")).toBeTruthy());
    expect(view.getByTestId("panes").classList.contains("is-folded")).toBe(false);
  });
});

describe("counts", () => {
  test("the sidebar, section headings and the agent head draw counts with one component", async () => {
    const view = await open("#/agents/ag-2", { wide: true });
    const counts = [...view.container.querySelectorAll("[data-testid=nav-count], [data-testid=nav-stopped], [data-testid=count], [data-testid=stopped-count], .agent-counts .count")];
    expect(counts.length).toBeGreaterThan(0);
    // 진행 중인 작업 says its stopped cards in words (lina-app#156); every other number is the one component.
    for (const element of counts) expect(element.closest(".count-pair") ?? element.closest("[data-testid=nav-stopped-mark]")?.closest("[data-testid=nav-running]") ?? null).not.toBeNull();
    expect(view.getByTestId("agent-counts").querySelectorAll(".count-pair .is-stopped-count")).toHaveLength(1);
  });
});

/** The synthetic source with every write recorded; `refuse` makes chosen writes answer 409. */
class SpySource extends SyntheticSource {
  calls: string[] = [];
  refuse = new Set<string>();
  override async answer(...args: Parameters<SyntheticSource["answer"]>) {
    this.calls.push(`answer ${JSON.stringify(args)}`);
    if (this.refuse.has("answer")) return { ok: false as const, status: 409, detail: "refused" };
    return super.answer(...args);
  }
  override async addItem(...args: Parameters<SyntheticSource["addItem"]>) {
    this.calls.push(`addItem ${JSON.stringify(args)}`);
    if (this.refuse.has("addItem")) return { ok: false as const, status: 409, detail: "refused" };
    return super.addItem(...args);
  }
}

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };

/** A 결정 필요 row in 수신함: a link that opens its record in the detail frame (lina-app#142). */
function decisionButton(view: ReturnType<typeof render>, text: string): HTMLElement {
  return view.getByRole("link", { name: containsText(text) });
}

describe("answers", () => {
  test("a choice hides the row at once and is sent only when the toast ends", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SpySource();
      const view = await open("#/inbox", { wide: true, source });
      const row = decisionButton(view, "배포를 금요일 오후에 할지 결정 필요");
      fireEvent.click(row);
      // The decision opens in the frame at once, with its answers there.
      await waitFor(() => expect(decisionShown(view.getByTestId("detail-frame"))).toContain("배포를 금요일 오후에 할지 결정 필요"));
      await waitFor(() => expect(view.getByRole("button", { name: "금요일 오후 · 추천" })).toBeTruthy());
      expect(view.getByRole("button", { name: "월요일 오전" })).toBeTruthy();
      fireEvent.click(view.getByRole("button", { name: "금요일 오후 · 추천" }));
      expect(view.getByTestId("toast").textContent).toBe("답함되돌리기");
      expect(view.queryByRole("link", { name: /배포를 금요일/ })).toBeNull();
      expect(view.getByTestId("detail-frame").querySelector("[data-testid=decision]")).toBeNull();
      await act(async () => {
        vi.advanceTimersByTime(TOAST_MS - 100);
      });
      expect(source.calls).toEqual([]);
      await act(async () => {
        vi.advanceTimersByTime(100);
      });
      await waitFor(() => expect(source.calls).toEqual(['answer ["T2",{"option":"금요일 오후"}]']));
      expect(view.queryByTestId("toast")).toBeNull();
      expect(view.queryByRole("link", { name: /배포를 금요일/ })).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  test("되돌리기 in the toast brings the row back and sends nothing", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SpySource();
      const view = await open("#/inbox", { wide: true, source });
      fireEvent.click(decisionButton(view, "자주 쓰는 검색어 열 개"));
      const field = (await waitFor(() => view.getByRole("textbox", { name: "답 달기" }))) as HTMLInputElement;
      field.value = "결제, 환불, 배송";
      fireEvent.input(field);
      fireEvent.submit(field.form as HTMLFormElement);
      expect(view.queryByRole("link", { name: /자주 쓰는 검색어/ })).toBeNull();
      fireEvent.click(view.getByRole("button", { name: "되돌리기" }));
      expect(view.getByRole("link", { name: /자주 쓰는 검색어/ })).toBeTruthy();
      expect(decisionShown(view.getByTestId("detail-frame"))).toContain("자주 쓰는 검색어");
      await act(async () => {
        vi.advanceTimersByTime(TOAST_MS * 2);
      });
      expect(source.calls).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a card question is answered on the work card route; a refused answer returns with its line", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SpySource();
      const view = await open("#/inbox", { wide: true, source });
      fireEvent.click(decisionButton(view, "카드 번호를 앞 여섯 자리까지"));
      const field = (await waitFor(() => view.getByRole("textbox", { name: "답 달기" }))) as HTMLInputElement;
      field.value = "네";
      fireEvent.input(field);
      fireEvent.submit(field.form as HTMLFormElement);
      await act(async () => {
        vi.advanceTimersByTime(TOAST_MS);
      });
      await waitFor(() => expect(source.calls).toEqual(['answer ["k-102-ask",{"text":"네"}]']));
      await waitFor(() => expect(view.queryByRole("link", { name: /카드 번호를/ })).toBeNull());

      source.refuse.add("answer");
      fireEvent.click(decisionButton(view, "복구 연습에 쓸 두 시간"));
      await waitFor(() => expect(decisionShown(view.getByTestId("detail-frame"))).toContain("복구 연습에 쓸 두 시간"));
      const act2 = view.getByRole("textbox", { name: "답 달기" }) as HTMLInputElement;
      act2.value = "목요일 오후";
      fireEvent.input(act2);
      fireEvent.submit(act2.form as HTMLFormElement);
      await act(async () => {
        vi.advanceTimersByTime(TOAST_MS);
      });
      await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe("열린 결정 없음"));
      expect((view.getByRole("textbox", { name: "답 달기" }) as HTMLInputElement).value).toBe("목요일 오후");
    } finally {
      vi.useRealTimers();
    }
  });
});



describe("lists while a write is in flight", () => {

  test("with no running card the 진행 중 group is its head alone, 0: the stopped one is under 중단됨 with one number", async () => {
    const view = await open("#/running", { wide: true, source: new SyntheticSource({ noRunning: true }) });
    expect(view.queryByText("없음")).toBeNull();
    // Something is stopped, so 진행 중 0 says the tab is alive (lina-app#148); it has no rows.
    expect(view.getByTestId("head-active").textContent).toBe("진행 중0");
    expect(view.getByTestId("section-active").querySelectorAll("[data-testid=row]")).toHaveLength(0);
    expect(view.queryByRole("list", { name: "진행 중인 작업" })).toBeNull();
    const head = view.getByTestId("head-stopped");
    expect(head.querySelector("span")?.textContent).toBe("중단됨");
    expect(head.querySelector("[data-testid=count]")).toBeNull();
    expect(head.querySelector("[data-testid=stopped-count]")?.textContent).toBe("2");
    const rows = view.getByRole("list", { name: "중단됨" }).querySelectorAll("[data-testid=row]");
    expect(rows).toHaveLength(2);
    expect(rows[0].classList.contains("is-stopped")).toBe(true);
    expect(view.getByTestId("nav-running").querySelector("[data-testid=nav-stopped]")?.textContent).toBe("2");
  });
});

describe("tabs", () => {
  test("대화 · 작업 · 상태 sit at the top on both widths; each opens its own screens and sidebar", async () => {
    for (const wide of [true, false]) {
      for (const [hash, tab] of [["#/talk", "talk"], ["#/", "work"], ["#/status", "status"]] as const) {
        const view = await open(hash, { wide });
        const tabs = view.getByTestId("tabs");
        expect([...tabs.querySelectorAll("a")].map((link) => [link.textContent, link.getAttribute("href")])).toEqual([
          ["대화", "#/talk"],
          ["작업", "#/"],
          ["상태", "#/status"],
        ]);
        expect(tabs.querySelector("[aria-current=page]")?.getAttribute("data-testid")).toBe(`tab-${tab}`);
        if (!wide) expect(view.queryByTestId("back")).toBeNull();
        if (tab === "talk") expect(view.container.querySelectorAll(wide ? "[data-testid^=nav-talk-]" : "[data-testid^=talk-agent-]")).toHaveLength(3);
        if (tab === "work") {
          // On a phone the first screen is the lines; the menu opens from the header (lina-app#124).
          if (!wide) fireEvent.click(view.getByRole("button", { name: "메뉴" }));
          const rows = [...view.getByTestId("sidebar").querySelectorAll("li[data-testid^=nav-]")].map((row) => row.getAttribute("data-testid"));
          expect(rows.slice(0, 5)).toEqual(["nav-today", "nav-inbox", "nav-running", "nav-due", "nav-done"]);
          expect(rows).not.toContain("nav-status");
        }
        if (tab === "status") {
          expect(view.getByTestId("screen-status")).toBeTruthy();
          expect(view.getByTestId("nav-settings")).toBeTruthy();
        }
        view.unmount();
      }
    }
  });

  test("choosing a tab opens its first screen", async () => {
    const view = await open("#/inbox", { wide: true });
    fireEvent.click(view.getByTestId("tab-talk"));
    await waitFor(() => expect(view.getByTestId("pick-agent")).toBeTruthy());
    expect(window.location.hash).toBe("#/talk");
    fireEvent.click(view.getByTestId("tab-status"));
    await waitFor(() => expect(view.getByTestId("screen-status")).toBeTruthy());
    expect(window.location.hash).toBe("#/status");
  });

  test("오늘 under 작업 reads the counts of the lists it links to", async () => {
    const view = await open("#/today", { wide: true });
    const screen = view.getByTestId("screen-today");
    expect(within(screen).getByTestId("today-decide").querySelector("a")?.getAttribute("href")).toBe("#/inbox");
    expect(within(screen).getByTestId("today-running").textContent).toBe(`진행 중 ${count(view.getByTestId("nav-running").querySelector("[data-testid=nav-count]"))} · 중단됨 ${count(view.getByTestId("nav-running").querySelector("[data-testid=nav-stopped]"))}`);
    expect(within(screen).getByTestId("today-decide").textContent).toMatch(/^결정 필요 [1-9]/);
  });
});

describe("agent talk", () => {
  function parts(view: ReturnType<typeof render>) {
    const box = within(view.getByTestId("agent-talk"));
    return { box, field: box.getByRole("textbox", { name: "메시지" }) as HTMLInputElement, send: box.getByRole("button", { name: "보내기" }) as HTMLButtonElement };
  }

  test("choosing an agent shows its earlier turns in the middle and its goals on the right; a sent message streams the reply and is kept", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const view = await open("#/talk/ag-1", { wide: true, source });
      const { box, field, send } = parts(view);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(view.getByTestId("agent-talk-name").textContent).toBe(source.scene.agents.agents[0].name);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(1);
      const card = view.getByTestId("card-pane");
      const goals = [...card.querySelectorAll("[data-testid=section-goals] [data-testid=row] .title")].map((title) => title.textContent);
      expect(goals).toContain("릴리스 노트 정리");
      expect(goals).not.toContain("결제 화면 개편");
      field.value = "오늘 어디까지 했어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 4);
      });
      expect(box.getAllByTestId("talk-mine").at(-1)?.textContent).toBe("오늘 어디까지 했어요?");
      expect(box.getByTestId("talk-live")).toBeTruthy();
      expect(send.disabled).toBe(true);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      expect(box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent).toBe(AGENT_REPLY_DELTAS.join(""));
      expect(box.queryByTestId("talk-live")).toBeNull();
      expect(source.agentTalks.get("ag-1")?.map((message) => message.role)).toEqual(["user", "assistant", "user", "assistant"]);
      expect(source.agentTalks.get("ag-1")?.[2].content).toBe("[LINA app]\n오늘 어디까지 했어요?");
    } finally {
      vi.useRealTimers();
    }
  });

  test("on a phone the card sits folded above a window with no turns yet, and opens to the goals", async () => {
    const view = await open("#/talk/ag-2", { wide: false });
    await waitFor(() => expect(view.getByTestId("no-turns").textContent).toBe("아직 나눈 대화 없음"));
    expect(view.getByTestId("back").getAttribute("aria-label")).toBe("대화");
    // The phone's window has a screen title like every other screen: the agent's name, in the bar (lina-app#191).
    expect(view.getAllByTestId("screen-title").map((title) => title.textContent)).toEqual([view.getByTestId("agent-talk-name").textContent]);
    const card = view.getByTestId("agent-card");
    expect(card.querySelector("[data-testid=section-goals]")).toBeNull();
    fireEvent.click(within(card).getByRole("button"));
    await waitFor(() => expect(card.querySelector("[data-testid=section-goals]")).not.toBeNull());
    expect([...card.querySelectorAll("[data-testid=section-goals] [data-testid=row] .title")].map((title) => title.textContent)).toContain("결제 화면 개편");
  });

  test("a goal chosen on the card opens in the one detail frame in the right column under 대화, beside the window, and back returns to the card (lina-app#142, #143)", async () => {
    const view = await open("#/talk", { wide: true });
    fireEvent.click(view.getByTestId("nav-talk-0").querySelector("a") as HTMLElement);
    await waitFor(() => expect(view.getByTestId("card-pane")).toBeTruthy());
    const title = view.getByTestId("screen-title").textContent;
    fireEvent.click(view.getByTestId("card-pane").querySelector("[data-testid=section-goals] [data-testid=row] a") as HTMLElement);
    await waitFor(() => expect(view.getByTestId("card-pane").querySelector("article.detail")).not.toBeNull());
    expect(window.location.hash).toBe("#/talk/ag-1?goal=G1");
    // The same frame every detail opens in (lina-app#142); the header and the window stay.
    expect(view.getByTestId("card-pane").querySelector("[data-testid=detail-frame]")?.getAttribute("data-frame")).toBe("panel");
    expect(view.container.querySelector("[data-testid=screen-goals]")).toBeNull();
    expect(view.getByTestId("screen-title").textContent).toBe(title);
    expect(view.getByTestId("tabs").querySelector("[aria-current=page]")?.getAttribute("data-testid")).toBe("tab-talk");
    expect(view.getByTestId("agent-talk")).toBeTruthy();
    expect(view.getByTestId("card-pane").querySelector(".detail-title")?.textContent).toBe("릴리스 노트 정리");
    const back = within(view.getByTestId("card-pane")).getByTestId("back");
    expect(back.textContent).toBe("에이전트");
    fireEvent.click(back);
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1"));
    await waitFor(() => expect(view.getByTestId("agent-card")).toBeTruthy());
  });

  test("on a phone a goal chosen on the folded card opens one step deeper under 대화, and back reads the agent (lina-app#143)", async () => {
    const source = new SyntheticSource();
    const view = await open("#/talk/ag-1", { wide: false, source });
    const card = view.getByTestId("agent-card");
    fireEvent.click(within(card).getByRole("button"));
    await waitFor(() => expect(card.querySelector("[data-testid=section-goals]")).not.toBeNull());
    fireEvent.click(card.querySelector("[data-testid=section-goals] [data-testid=row] a") as HTMLElement);
    await waitFor(() => expect(view.container.querySelector("article.detail")).not.toBeNull());
    expect(window.location.hash).toBe("#/talk/ag-1?goal=G1");
    expect(view.getByTestId("back").textContent).toBe(source.scene.agents.agents[0].name);
    expect(view.queryByTestId("agent-talk")).toBeNull();
    // It rises as the phone's one detail frame, over the card it was chosen on (lina-app#142).
    expect(view.getByTestId("detail-frame").getAttribute("data-frame")).toBe("sheet");
    expect(within(view.getByTestId("detail-frame")).getByTestId("screen-goal")).toBeTruthy();
    fireEvent.click(view.getByTestId("back"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1"));
    await waitFor(() => expect(view.getByTestId("agent-talk")).toBeTruthy());
  });

  test("each agent row shows the first line of the agent's last message, or one plain line when there is none (lina-app#143, #190)", async () => {
    // ag-3 holds the owner's message alone: the agent has said nothing yet (lina-app#190).
    class Multiline extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const result = await super.agentTalkHistory(agent);
        if (agent !== "ag-3" || result.kind !== "data") return result;
        return { ...result, data: { ...result.data, messages: [{ id: "ag3-user", role: "user" as const, content: "[LINA app] web\n배포 전에 확인\n둘째 줄", timestamp: 1 }] } };
      }
    }
    for (const wide of [true, false]) {
      const view = await open("#/talk", { wide, source: new Multiline() });
      const row = (index: number) => view.getByTestId(wide ? `nav-talk-${index}` : `talk-agent-${index}`);
      await waitFor(() => expect(row(0).querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
      await waitFor(() => expect(row(1).querySelector("[data-testid=talk-preview]")?.textContent).toBe("아직 나눈 대화 없음"));
      await waitFor(() => expect(row(2).querySelector("[data-testid=talk-preview]")?.textContent).toBe("아직 나눈 대화 없음"));
      view.unmount();
    }
  });

  test("the owner's message reads from its first line: the core's blank line after [LINA app] draws no empty line (lina-app#150)", async () => {
    class CoreShaped extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const result = await super.agentTalkHistory(agent);
        if (result.kind !== "data") return result;
        // The core writes the owner's turn as "[LINA app]\n\n<message>" (hermes_cli/lina_talk.py).
        return { ...result, data: { ...result.data, messages: result.data.messages.map((message) => (message.role === "user" ? { ...message, content: message.content.replace(/^\[LINA app\]\n/, "[LINA app]\n\n") } : message)) } };
      }
    }
    for (const wide of [true, false]) {
      const view = await open("#/talk/ag-1", { wide, source: new CoreShaped() });
      await waitFor(() => expect(view.getAllByTestId("talk-mine")).toHaveLength(1));
      expect(view.getByTestId("talk-mine").textContent).toBe("어디까지 왔어요?");
      view.unmount();
    }
  });

  test("each agent row says its stopped count in words, the same on a phone as in the wide sidebar, and its name says what is seen (lina-app#143, #207)", async () => {
    // A lone red number beside `아직 나눈 대화 없음` read as unread messages (lina-app#207): the row writes `중단됨 n`.
    const marker = (root: Element) => [...root.querySelectorAll("[data-testid=talk-stopped]")].map((mark) => mark.textContent);
    const named = (root: Element) => {
      expect(root.querySelectorAll(".count.is-stopped-count")).toHaveLength(0);
      for (const mark of marker(root)) expect(root.querySelector("a")?.getAttribute("aria-label")).toContain(mark);
    };
    const wide = await open("#/talk", { wide: true });
    const sidebar = [0, 1, 2].map((index) => marker(wide.getByTestId(`nav-talk-${index}`)));
    expect(sidebar.flat()).toContain("중단됨 2");
    for (const index of [0, 1, 2]) named(wide.getByTestId(`nav-talk-${index}`));
    wide.unmount();
    const phone = await open("#/talk", { wide: false });
    expect([0, 1, 2].map((index) => marker(phone.getByTestId(`talk-agent-${index}`)))).toEqual(sidebar);
    for (const index of [0, 1, 2]) named(phone.getByTestId(`talk-agent-${index}`));
  });

  test("no sidebar shows the build string, under any tab (lina-app#207)", async () => {
    for (const hash of ["#/inbox", "#/talk", "#/status"]) {
      const view = await open(hash, { wide: true });
      expect(view.getByTestId("sidebar").textContent).not.toContain(APP_VERSION);
      expect(view.container.textContent).not.toContain(APP_VERSION);
      view.unmount();
    }
  });

  test("every number on the agent's card has its word, and red marks only 중단됨 (lina-app#143)", async () => {
    const view = await open("#/talk/ag-2", { wide: true });
    const counts = view.getByTestId("agent-card-counts");
    expect(counts.textContent).toBe("진행 중 1 · 중단됨 2 · 검토 필요 1 · 목표 2");
    // No number stands alone: each one follows its word inside the same part.
    for (const part of counts.querySelectorAll("[data-testid=agent-count]")) expect(part.textContent).toMatch(/^[가-힣 ]+ \d+$/);
    expect([...counts.querySelectorAll(".is-red")].map((red) => red.textContent)).toEqual(["중단됨 2"]);
  });

  test("a message sent before the earlier turns arrive shows once, even when they already hold it", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      let release = () => {};
      const gate = new Promise<void>((resolve) => (release = resolve));
      class SlowHistory extends SyntheticSource {
        override async agentTalkHistory(agent: string) {
          await gate;
          return super.agentTalkHistory(agent);
        }
      }
      const source = new SlowHistory();
      const view = await open("#/talk/ag-2", { wide: true, source });
      const { box, field } = parts(view);
      field.value = "오늘 어디까지 했어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 12);
      });
      release();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 12);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["오늘 어디까지 했어요?"]);
      expect(box.getAllByTestId("talk-reply").map((line) => line.querySelector(".talk-bubble")?.textContent)).toEqual([AGENT_REPLY_DELTAS.join("")]);
    } finally {
      vi.useRealTimers();
    }
  });

  async function leaveAndReturn(view: ReturnType<typeof render>, message: string) {
    const { field } = parts(view);
    const first = view.getByTestId("agent-talk-name").textContent;
    field.value = message;
    fireEvent.input(field);
    fireEvent.keyDown(field, { key: "Enter" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(TALK_FRAME_MS);
    });
    fireEvent.click(view.getByTestId("nav-talk-1").querySelector("a") as HTMLElement);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(view.getByTestId("agent-talk-name").textContent).not.toBe(first);
    fireEvent.click(view.getByTestId("nav-talk-0").querySelector("a") as HTMLElement);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(view.getByTestId("agent-talk-name").textContent).toBe(first);
    return within(view.getByTestId("agent-talk"));
  }

  test("a message another device sends to the agent shows in this window and on its row within 5 s, without a reload (lina-app#205)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box } = parts(view);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?"]);
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
      expect(box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent).toBe(AGENT_REPLY_DELTAS.join(""));
      expect(view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent).toBe(AGENT_REPLY_DELTAS.join(""));
      // This page's own turn after it is drawn once, its kept copy read back in place.
      const { field } = parts(view);
      field.value = "오늘 어디까지 했어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?", "오늘 어디까지 했어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(3);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a message another device sends while the first history read is out shows once that read has landed (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const real = source.agentTalkHistory.bind(source);
      const releases: (() => void)[] = [];
      let held = true;
      // The first read takes its snapshot now and answers late: what another device adds meanwhile is not in it.
      source.agentTalkHistory = async (agent) => {
        const snapshot = await real(agent);
        if (held) await new Promise<void>((resolve) => releases.push(resolve));
        return snapshot;
      };
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      held = false;
      await act(async () => {
        for (const release of releases) release();
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1_000);
      });
      const { box } = parts(view);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a message another device sends while this window's own send is out shows once that send is refused (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      let refuse: () => void = () => undefined;
      const gate = new Promise<void>((resolve) => (refuse = resolve));
      class Refusing extends SyntheticSource {
        override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
          await gate;
          return { ok: false as const, status: 503, code: null };
        }
      }
      const source = new Refusing();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { field } = parts(view);
      field.value = "곧 거절될 말";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      // The refused turn brings no event of its own: the change that came meanwhile is read when the send ends.
      refuse();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1_000);
      });
      const { box } = parts(view);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a read another device's message started is not lost when this window sends meanwhile and that send is refused (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      let refuse: () => void = () => undefined;
      const refusal = new Promise<void>((resolve) => (refuse = resolve));
      let land: () => void = () => undefined;
      const landing = new Promise<void>((resolve) => (land = resolve));
      let held = false;
      class Slow extends SyntheticSource {
        override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
          await refusal;
          return { ok: false as const, status: 503, code: null };
        }
        override async agentTalkHistory(agent: string) {
          if (held) await landing;
          return super.agentTalkHistory(agent);
        }
      }
      const source = new Slow();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      held = true;
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      // The read the change started is out; this window sends before it lands.
      const { field } = parts(view);
      field.value = "곧 거절될 말";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      land();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1_000);
      });
      refuse();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1_000);
      });
      const { box } = parts(view);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "배포 순서는 정해졌어요?"]);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a turn this window sent and finished while a change read was out is kept when that older read lands (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      let land: () => void = () => undefined;
      const landing = new Promise<void>((resolve) => (land = resolve));
      let held = false;
      let landed = false;
      class Slow extends SyntheticSource {
        override async agentTalkHistory(agent: string) {
          // The snapshot is taken now; it reaches the window later.
          const snapshot = await super.agentTalkHistory(agent);
          if (held) await landing;
          // Reads that begin after the older one has landed never answer: only the older snapshot is looked at.
          else if (landed) await new Promise<never>(() => undefined);
          return snapshot;
        }
      }
      const source = new Slow();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      held = true;
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      // The read the change started is out; this window sends and the reply completes before it lands.
      // The completion event of this window's own turn never reaches it (the change socket is down), so no newer read starts.
      (source as unknown as { talked: () => void }).talked = () => undefined;
      const { field } = parts(view);
      field.value = "끝까지 가는 말";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000);
      });
      held = false;
      landed = true;
      land();
      // Looked at the moment the older read has landed, before any later read can bring the turn back.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box } = parts(view);
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toContain("끝까지 가는 말");
    } finally {
      vi.useRealTimers();
    }
  });

  test("a turn whose reply broke off before the core kept it stays whole, message and reply, when another device's turn makes the window read again (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      class Breaks extends SyntheticSource {
        // The reply starts, then the stream is cut: the core keeps nothing of this turn.
        override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
          async function* events(): AsyncGenerator<AgentTalkEvent> {
            yield { event: "assistant.delta", data: { delta: "반쯤 쓴 답" } } as AgentTalkEvent;
            throw new Error("stream cut");
          }
          return { ok: true as const, events: events() };
        }
      }
      const source = new Breaks();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { field } = parts(view);
      field.value = "끊길 말";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      const bubbles = () => parts(view).box.getAllByTestId("talk-reply").map((line) => line.querySelector(".talk-bubble")?.textContent);
      expect(parts(view).box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "끊길 말"]);
      expect(bubbles().at(-1)).toBe("반쯤 쓴 답");
      // Another device adds a turn; the window reads the history again, which holds none of the cut turn.
      const otherDevice = new SyntheticSource({ scene: source.scene });
      const turn = await otherDevice.agentTalk("ag-1", { message: "다른 기기에서 보낸 말", after_this: false, images: [] });
      if (!turn.ok) throw new Error("the turn was refused");
      const frames = (async () => {
        for await (const _ of turn.events);
      })();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await frames;
      const { box } = parts(view);
      const mine = box.getAllByTestId("talk-mine").map((line) => line.textContent);
      expect(mine).toContain("다른 기기에서 보낸 말");
      expect(mine.filter((line) => line === "끊길 말")).toHaveLength(1);
      expect(bubbles()).toContain("반쯤 쓴 답");
    } finally {
      vi.useRealTimers();
    }
  });

  test("a message sent just before choosing another agent stays in its window, and the reply joins it there", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const box = await leaveAndReturn(view, "오늘 어디까지 했어요?");
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
      expect(box.getByTestId("talk-live")).toBeTruthy();
      expect(parts(view).send.disabled).toBe(true);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
      expect(box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent).toBe(AGENT_REPLY_DELTAS.join(""));
      expect(box.queryByTestId("talk-live")).toBeNull();
      expect(source.agentTalks.get("ag-1")?.map((message) => message.role)).toEqual(["user", "assistant", "user", "assistant"]);
      // Once the reply is kept, opening the window again reads it back once.
      fireEvent.click(view.getByTestId("nav-talk-1").querySelector("a") as HTMLElement);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      fireEvent.click(view.getByTestId("nav-talk-0").querySelector("a") as HTMLElement);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const again = within(view.getByTestId("agent-talk"));
      expect(again.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
      expect(again.getAllByTestId("talk-reply")).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test("reopening a chat while its reply completes shows each exchange once, whichever of the history read and the completion comes first", async () => {
    const reply = AGENT_REPLY_DELTAS.join("");
    for (const order of ["history after the completion", "history holds the whole turn before the completion"] as const) {
      vi.useFakeTimers(TIMERS);
      try {
        let release: () => void = () => undefined;
        const gate = new Promise<void>((resolve) => (release = resolve));
        class Overlap extends SyntheticSource {
          sent = false;
          override async agentTalk(...args: Parameters<SyntheticSource["agentTalk"]>) {
            if (args[0] === "ag-1") this.sent = true;
            return await super.agentTalk(...args);
          }
          override async agentTalkHistory(agent: string) {
            const result = await super.agentTalkHistory(agent);
            // A read that began before the turn went out cannot hold it: only the reads after are held back or hold it.
            if (agent !== "ag-1" || !this.sent || result.kind !== "data") return result;
            if (order === "history after the completion") {
              await gate;
              return await super.agentTalkHistory(agent);
            }
            // Once the reply is kept the history holds the turn already: a later read (the stream's talk event) gets it once.
            if (result.data.messages.some((message) => message.content === "[LINA app]\n오늘 어디까지 했어요?")) return result;
            const messages = [...result.data.messages, { id: "overlap-user", role: "user" as const, content: "[LINA app]\n오늘 어디까지 했어요?", timestamp: null }, { id: "overlap-reply", role: "assistant" as const, content: reply, timestamp: null }];
            return { ...result, data: { ...result.data, messages } };
          }
        }
        const view = await open("#/talk/ag-1", { wide: true, source: new Overlap() });
        await act(async () => {
          await vi.advanceTimersByTimeAsync(0);
        });
        const box = await leaveAndReturn(view, "오늘 어디까지 했어요?");
        await act(async () => {
          await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 12);
        });
        release();
        await act(async () => {
          await vi.advanceTimersByTimeAsync(0);
        });
        expect(box.getAllByTestId("talk-mine").map((line) => line.textContent), order).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
        expect(box.getAllByTestId("talk-reply"), order).toHaveLength(2);
        expect(box.getAllByTestId("talk-reply").at(-1)?.querySelector(".talk-bubble")?.textContent, order).toBe(reply);
        view.unmount();
      } finally {
        vi.useRealTimers();
      }
    }
  });

  test("the same message sent twice with the same reply is two exchanges, each shown once", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const view = await open("#/talk/ag-1", { wide: true, source: new SyntheticSource() });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { field } = parts(view);
      for (let n = 0; n < 2; n++) {
        field.value = "오늘 어디까지 했어요?";
        fireEvent.input(field);
        fireEvent.keyDown(field, { key: "Enter" });
        await act(async () => {
          await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 12);
        });
      }
      const box = within(view.getByTestId("agent-talk"));
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?", "오늘 어디까지 했어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(3);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a turn the core has not accepted yet blocks a second send from a reopened chat, and its refusal shows there", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      let refuse: () => void = () => undefined;
      const gate = new Promise<void>((resolve) => (refuse = resolve));
      let posts = 0;
      class Refusing extends SyntheticSource {
        override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
          posts += 1;
          await gate;
          return { ok: false as const, status: 503, code: null };
        }
      }
      const view = await open("#/talk/ag-1", { wide: true, source: new Refusing() });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const box = await leaveAndReturn(view, "오늘 어디까지 했어요?");
      expect(parts(view).send.disabled).toBe(true);
      const { field } = parts(view);
      field.value = "또 보냅니다";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(posts).toBe(1);
      refuse();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(view.getByTestId("agent-talk").textContent).toContain("에이전트 연결 안 됨");
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?"]);
      // Nothing is going any more: the second message typed meanwhile can be sent.
      expect(parts(view).send.disabled).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a reply that breaks off while the owner is in another window shows as not received when they come back", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      class BreaksOff extends SyntheticSource {
        override async agentTalk(agent: string, body: { message: string; after_this: boolean; images: string[] }, signal?: AbortSignal) {
          const result = await super.agentTalk(agent, body, signal);
          if (!result.ok) return result;
          const events = result.events;
          async function* broken() {
            let count = 0;
            for await (const event of events) {
              if (++count > 4) throw new Error("stream cut");
              yield event;
            }
          }
          return { ok: true as const, events: broken() };
        }
      }
      const view = await open("#/talk/ag-1", { wide: true, source: new BreaksOff() });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const box = await leaveAndReturn(view, "오늘 어디까지 했어요?");
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
      expect(box.queryByTestId("talk-live")).toBeNull();
      expect(box.getByTestId("write-error").textContent).toBe("답을 받지 못함");
    } finally {
      vi.useRealTimers();
    }
  });

  test("a refused turn shows one line and keeps the message in the field", async () => {
    const view = await open("#/talk/ag-1", { wide: true, source: new SyntheticSource({ talk: "busy" }) });
    const { field, send } = parts(view);
    field.value = "오늘 어디까지 했어요?";
    fireEvent.input(field);
    fireEvent.click(send);
    await waitFor(() => expect(within(view.getByTestId("agent-talk")).getByTestId("write-error").textContent).toBe("에이전트가 바쁨"));
    expect(field.value).toBe("오늘 어디까지 했어요?");
  });

  // lina-app#200 item 1: a disabled 보내기 says why in the words 댓글 and 답 use, one line in the field's bar.
  test("보내기 in the agent's window is a dim icon while it is off; a word beside it says why while the turn goes out and the reply comes in, and none on an empty field (lina-app#187, #200)", async () => {
    let answer: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => (answer = resolve));
    class Held extends SyntheticSource {
      override async agentTalk(agent: string, body: { message: string; after_this: boolean; images: string[] }, signal?: AbortSignal) {
        await gate;
        return super.agentTalk(agent, body, signal);
      }
    }
    const view = await open("#/talk/ag-1", { wide: true, source: new Held() });
    const { box, field, send } = parts(view);
    const why = () => box.queryByTestId("send-why")?.textContent ?? null;
    expect(field.tagName).toBe("TEXTAREA");
    expect(send.textContent).toBe("");
    expect(send.disabled).toBe(true);
    expect(why()).toBeNull();
    field.value = "가짜 질문 하나";
    fireEvent.input(field);
    await waitFor(() => expect(send.disabled).toBe(false));
    expect(why()).toBeNull();
    fireEvent.click(send);
    await waitFor(() => expect(box.getAllByTestId("talk-mine").at(-1)?.dataset.state).toBe("sending"));
    expect(send.disabled).toBe(true);
    expect(why()).toBe("보내는 중");
    answer();
    await waitFor(() => expect(box.getAllByTestId("talk-live")).toHaveLength(1));
    expect(send.disabled).toBe(true);
    expect(why()).toBe("답하는 중");
    // The reason sits in the field's bar, never in the turns.
    expect(view.getByTestId("agent-talk").querySelector(".agent-talk-turns")?.textContent).not.toContain("답하는 중");
    await waitFor(() => expect(box.queryAllByTestId("talk-live")).toHaveLength(0), { timeout: 5000 });
    expect(why()).toBeNull();
  });

  test("a refused turn puts the agent row's preview back to what it showed before the send (lina-app#143)", async () => {
    let refuse: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => (refuse = resolve));
    // Once the rows have read their history, no later read answers: only the refusal itself can put the preview back.
    let reading = true;
    class Refusing extends SyntheticSource {
      override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
        await gate;
        return { ok: false as const, status: 503, code: null };
      }
      override async agentTalkHistory(agent: string) {
        return reading ? super.agentTalkHistory(agent) : new Promise<never>(() => undefined);
      }
    }
    const view = await open("#/talk/ag-1", { wide: true, source: new Refusing() });
    const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    const before = "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.";
    await waitFor(() => expect(preview()).toBe(before));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    reading = false;
    const { field, send } = parts(view);
    field.value = "오늘 어디까지 했어요?";
    fireEvent.input(field);
    fireEvent.click(send);
    await waitFor(() => expect(preview()).toBe("답하는 중"));
    refuse();
    await waitFor(() => expect(within(view.getByTestId("agent-talk")).getByTestId("write-error")).toBeTruthy());
    expect(preview()).toBe(before);
  });
  test("a preview read that began before a send does not overwrite the sent message when it answers late (lina-app#143)", async () => {
    let release: () => void = () => undefined;
    const late = new Promise<void>((resolve) => (release = resolve));
    let cut: () => void = () => undefined;
    const broken = new Promise<void>((resolve) => (cut = resolve));
    let reads = 0;
    class Slow extends SyntheticSource {
      // The reply breaks off: the owner's message is then the row's last line (lina-app#190).
      override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
        async function* events(): AsyncGenerator<never> {
          await broken;
          throw new Error("stream cut");
        }
        return { ok: true as const, events: events() };
      }
      override async agentTalkHistory(agent: string) {
        const result = await super.agentTalkHistory(agent);
        // The agent list asks first; its answer is the snapshot from before the send.
        if (agent === "ag-1" && (reads += 1) === 1) await late;
        return result;
      }
    }
    const view = await open("#/talk/ag-1", { wide: true, source: new Slow() });
    const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    const { field, send } = parts(view);
    await waitFor(() => expect(send).toBeTruthy());
    field.value = "오늘 어디까지 했어요?";
    fireEvent.input(field);
    fireEvent.click(send);
    await waitFor(() => expect(preview()).toBe("답하는 중"));
    release();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100));
    });
    cut();
    await waitFor(() => expect(preview()).toBe("오늘 어디까지 했어요?"));
  });

  /** A gateway that does not answer, as the core met it: the history read gives up after 30 s, a send after 60 s (lina-app#154). */
  class Unreachable extends SyntheticSource {
    posts = 0;
    override async agentTalkHistory(agent: string) {
      await new Promise((resolve) => setTimeout(resolve, 30_000));
      return agent === "ag-1" ? { kind: "failed" as const, offline: false, at: Date.now() / 1000 } : super.agentTalkHistory(agent);
    }
    override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
      this.posts += 1;
      await new Promise((resolve) => setTimeout(resolve, 60_000));
      return { ok: false as const, status: 503, code: "gateway_unreachable" };
    }
  }

  test("a send shows at once, drawn as going, while the history read waits on the gateway, is not held behind it, and its refusal shows when it comes with the text back in the field (lina-app#154)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new Unreachable();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box, field } = parts(view);
      expect(box.getByTestId("talk-loading").textContent).toBe("불러오는 중");
      field.value = "지금 상태 알려 주세요";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["지금 상태 알려 주세요"]);
      expect(box.getByTestId("talk-mine").dataset.state).toBe("sending");
      expect(field.value).toBe("");
      expect(source.posts).toBe(1);
      // The history read gives up first; the turn still shows as going.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(box.queryByTestId("talk-loading")).toBeNull();
      expect(box.getByTestId("talk-mine").dataset.state).toBe("sending");
      // The send's answer comes 60 s after it went out; its reason shows within 5 s of it.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000 + 5_000);
      });
      expect(box.getByTestId("write-error").textContent).toBe("에이전트 연결 안 됨");
      expect(box.queryAllByTestId("talk-mine")).toHaveLength(0);
      expect(field.value).toBe("지금 상태 알려 주세요");
    } finally {
      vi.useRealTimers();
    }
  });

  test("a turn sent while the history read is out shows once when the read lands holding it (lina-app#154)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      class SlowHistory extends SyntheticSource {
        override async agentTalkHistory(agent: string) {
          await new Promise((resolve) => setTimeout(resolve, 30_000));
          return super.agentTalkHistory(agent);
        }
      }
      const source = new SlowHistory();
      const view = await open("#/talk/ag-1", { wide: true, source });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box, field } = parts(view);
      field.value = "오늘 어디까지 했어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["오늘 어디까지 했어요?"]);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a message sent before the history lands, equal to the last earlier one, keeps that exchange whether or not the send is refused (lina-app#155)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      class SlowThenRefused extends SyntheticSource {
        override async agentTalkHistory(agent: string) {
          await new Promise((resolve) => setTimeout(resolve, 30_000));
          return super.agentTalkHistory(agent);
        }
        override async agentTalk(_agent: string, _body: { message: string; after_this: boolean }, _signal?: AbortSignal) {
          await new Promise((resolve) => setTimeout(resolve, 40_000));
          return { ok: false as const, status: 503, code: "gateway_unreachable" };
        }
      }
      const view = await open("#/talk/ag-1", { wide: true, source: new SlowThenRefused() });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box, field } = parts(view);
      field.value = "어디까지 왔어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      // The history landed first: the earlier exchange is its own, not this send.
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "어디까지 왔어요?"]);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000 + 5_000);
      });
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  test("a message equal to a recent earlier one, sent before the first history lands, is not taken for it, whatever its time says (lina-app#209)", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      class SnapshotThenSlow extends SyntheticSource {
        private took: string | null = null;
        constructor() {
          super();
          // No `talk` event after the turn: only the reads decide what the window holds.
          (this as unknown as { talked: () => void }).talked = () => undefined;
        }
        // The core keeps the owner's message when it takes the turn, and answers from the moment the read began; the
        // gateway holds the answer back (lina-app#154). The earlier exchange is a minute old, within any clock skew of the send.
        override async agentTalk(agent: string, body: { message: string; after_this: boolean; images: string[] }, signal?: AbortSignal) {
          const result = await super.agentTalk(agent, body, signal);
          if (result.ok) this.took = body.message;
          return result;
        }
        override async agentTalkHistory(agent: string) {
          const result = await super.agentTalkHistory(agent);
          if (result.kind === "data") {
            const now = Date.now() / 1000;
            result.data.messages.forEach((message, index) => (message.timestamp = now - 60 + index));
            if (this.took) result.data.messages.push({ id: `user-${agent}-${now}`, role: "user", content: `${APP_FIRST_LINE}\n${this.took}`, timestamp: now });
          }
          await new Promise((resolve) => setTimeout(resolve, 30_000));
          return result;
        }
      }
      const view = await open("#/talk/ag-1", { wide: true, source: new SnapshotThenSlow() });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      const { box, field } = parts(view);
      field.value = "어디까지 왔어요?";
      fireEvent.input(field);
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000);
      });
      // The earlier exchange and this one, each with its reply: the history that began before the send held only the earlier.
      expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "어디까지 왔어요?"]);
      expect(box.getAllByTestId("talk-reply")).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test.each([true, false])("an agent id no agent has reads 찾을 수 없는 대화 with a way back, no field and no raw id (wide %s, lina-app#154)", async (wide) => {
    const view = await open("#/talk/ag-zz9", { wide });
    const missing = await waitFor(() => view.getByTestId("talk-missing"));
    expect(missing.textContent).toContain("찾을 수 없는 대화");
    expect(within(missing).getByRole("link", { name: "대화" }).getAttribute("href")).toBe("#/talk");
    expect(view.queryByRole("textbox", { name: "메시지" })).toBeNull();
    expect(view.queryByRole("button", { name: "보내기" })).toBeNull();
    expect(screenText(view.container)).not.toContain("ag-zz9");
  });
});

describe("talk", () => {
  function talkParts(view: ReturnType<typeof render>) {
    const box = within(view.getByTestId("talk"));
    return { box, field: box.getByRole("textbox", { name: "메시지" }) as HTMLInputElement, send: box.getByRole("button", { name: "보내기" }) as HTMLButtonElement };
  }

  function type(field: HTMLInputElement, text: string) {
    field.value = text;
    fireEvent.input(field);
  }

  test("보내기 under a to-do's 대화 is a dim icon while it is off, and says why in 댓글's words (lina-app#187, #200; lina-app#158)", async () => {
    let answer: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => (answer = resolve));
    class Held extends SyntheticSource {
      override async talk(id: string, body: { message: string; after_this: boolean; images: string[] }, signal?: AbortSignal) {
        await gate;
        return super.talk(id, body, signal);
      }
    }
    const view = await open("#/items/T3", { wide: true, source: new Held() });
    const { box, field, send } = talkParts(view);
    const why = () => box.queryByTestId("send-why")?.textContent ?? null;
    expect(field.tagName).toBe("TEXTAREA");
    expect(send.disabled).toBe(true);
    // An empty field says nothing in the chat (the owner took 글 입력 대기 out); 댓글 keeps its own line.
    expect(why()).toBeNull();
    type(field, "가짜 질문 하나");
    await waitFor(() => expect(send.disabled).toBe(false));
    expect(why()).toBeNull();
    fireEvent.click(send);
    await waitFor(() => expect(send.disabled).toBe(true));
    expect(why()).toBe("보내는 중");
    answer();
    await waitFor(() => expect(box.getByTestId("talk-live")).toBeTruthy());
    expect(why()).toBe("답하는 중");
  });

  // lina-app#32: the field cleared when the reply began, so what the owner typed while the request was out was lost.
  // Only the sent message leaves the field.
  test.each([
    ["replaced", "가짜 다음 질문", "가짜 다음 질문"],
    ["added to", "가짜 첫 질문\n가짜 덧붙인 줄", "가짜 덧붙인 줄"],
  ])("text the owner %s while a to-do's talk request is held stays in the field once the reply starts (lina-app#32)", async (_how, typed, kept) => {
    let answer: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => (answer = resolve));
    class Held extends SyntheticSource {
      override async talk(id: string, body: { message: string; after_this: boolean; images: string[] }, signal?: AbortSignal) {
        await gate;
        return super.talk(id, body, signal);
      }
    }
    const view = await open("#/items/T3", { wide: true, source: new Held() });
    const { box, field, send } = talkParts(view);
    type(field, "가짜 첫 질문");
    await waitFor(() => expect(send.disabled).toBe(false));
    fireEvent.click(send);
    await waitFor(() => expect(send.disabled).toBe(true));
    type(field, typed);
    answer();
    await waitFor(() => expect(box.getByTestId("talk-live")).toBeTruthy());
    expect(box.getByTestId("talk-mine").textContent).toBe("가짜 첫 질문");
    expect(field.value).toBe(kept);
  });

  test("대화 stands last in a to-do's detail; Enter sends, the reply streams with a live mark, then one line says the agent keeps it", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const source = new SyntheticSource();
      const agent = source.scene.agents.agents.find((person) => person.id === source.scene.rows.find((row) => row.id === "T3")?.owner)?.name;
      const view = await open("#/items/T3", { wide: true, source });
      const heads = [...view.container.querySelectorAll(".detail .box-head")].map((head) => head.textContent);
      expect(heads.slice(-1)).toEqual(["대화"]);
      const { box, field, send } = talkParts(view);
      expect(send.disabled).toBe(true);
      type(field, "입력 폼 간격 봐 주세요");
      fireEvent.keyDown(field, { key: "Enter" });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(box.getByTestId("talk-mine").textContent).toBe("입력 폼 간격 봐 주세요");
      expect(field.value).toBe("");
      expect(send.disabled).toBe(true);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 5);
      });
      const reply = box.getByTestId("talk-reply");
      expect(reply.querySelector(".talk-bubble")?.textContent).toBe(`${TALK_REPLY_DELTAS[0]}${TALK_REPLY_DELTAS[1]}`);
      expect(box.getByTestId("talk-live")).toBeTruthy();
      expect(reply.closest("[data-testid=talk-group]")?.querySelector(".mark")?.textContent).toBe(Array.from(agent ?? "")[0]);
      expect(box.queryByTestId("talk-carried")).toBeNull();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 10);
      });
      expect(reply.querySelector(".talk-bubble")?.textContent).toBe(TALK_REPLY_DELTAS.join(""));
      expect(box.queryByTestId("talk-live")).toBeNull();
      expect(box.getAllByTestId("talk-carried").map((line) => line.textContent)).toEqual([`${agent} 대화에 남음`]);
      expect(view.queryByTestId("write-error")).toBeNull();
      type(field, "고마워요");
      fireEvent.click(send);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(box.queryByTestId("talk-carried")).toBeNull();
      expect(box.getAllByTestId("talk-mine")).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test("an Enter that ends a Hangul composition does not send", async () => {
    const source = new SyntheticSource();
    const talk = vi.spyOn(source, "talk");
    const view = await open("#/items/T3", { wide: true, source });
    const { field } = talkParts(view);
    fireEvent.compositionStart(field);
    field.value = "안녕";
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229, isComposing: true });
    fireEvent.compositionEnd(field, { data: "안녕" });
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 });
    expect(talk).not.toHaveBeenCalled();
    expect(field.value).toBe("안녕");
    fireEvent.keyDown(field, { key: "Enter" });
    expect(talk).toHaveBeenCalledWith("T3", { message: "안녕", after_this: false, images: [] }, expect.any(AbortSignal));
  });

  test.each([
    ["busy", "에이전트가 바쁨"],
    ["down", "에이전트 연결 안 됨"],
    ["none", "맡은 에이전트 없음"],
  ] as const)("a %s refusal shows one line and keeps the message in the field", async (talk, line) => {
    const view = await open("#/goals/G2", { wide: true, source: new SyntheticSource({ talk }) });
    const { box, field, send } = talkParts(view);
    type(field, "오늘 어디까지 했어요?");
    fireEvent.click(send);
    await waitFor(() => expect(box.getByTestId("write-error").textContent).toBe(line));
    expect(field.value).toBe("오늘 어디까지 했어요?");
    expect(send.disabled).toBe(false);
    expect(box.queryByTestId("talk-mine")).toBeNull();
  });
});

describe("live updates", () => {
  test("a write on another device shows here within 2 s; a resync, a drop and a reconnect keep the open row and the screen", async () => {
    vi.useFakeTimers(TIMERS);
    try {
      const core = new SyntheticSource();
      const view = await open("#/inbox", { wide: true, source: core });
      const screen = view.getByTestId("screen-inbox");
      const row = decisionButton(view, "배포를 금요일 오후에 할지 결정 필요");
      fireEvent.click(row);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      // The decision is open in the frame and its row is the selected one.
      expect(row.getAttribute("aria-current")).toBe("page");
      expect(view.getByTestId("detail-frame").querySelector("[data-testid=screen-card]")).not.toBeNull();
      const read = vi.spyOn(core, "read");

      const otherDevice = new Store(new SyntheticSource({ scene: core.scene }));
      expect(await otherDevice.write((source) => source.answer("G3-ask", { text: "네" }))).toMatchObject({ ok: true });
      expect(view.getByRole("link", { name: /복구 연습에 쓸 두 시간/ })).toBeTruthy();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2_000);
      });
      expect(view.queryByRole("link", { name: /복구 연습에 쓸 두 시간/ })).toBeNull();
      expect(view.getByTestId("nav-inbox").textContent).toContain(String(SCENE_COUNTS.waits - 1));
      // Only the routes an answer touches were read, not every snapshot.
      expect([...new Set(read.mock.calls.map(([name, id]) => (id ? `${name}:${id}` : name)))].sort()).toEqual(["items", "items:final:50"]);
      read.mockRestore();

      core.resyncStreams();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(STREAM_TICK_MS);
      });
      await act(async () => core.dropStreams());
      // The reconnect mends the drop within the settle time: the line never leaves the open stream's empty state (lina-app#150).
      expect(view.getByTestId("freshness-line").textContent).toBe("");
      await otherDevice.write((source) => source.answer("T12", { text: "네" }));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(BACKOFF_MAX_MS);
      });
      expect(core.stream.at(-1)).toMatchObject({ first: "missed", missed: 1, open: true });
      await waitFor(() => expect(view.getByTestId("nav-inbox").textContent).toContain(String(SCENE_COUNTS.waits - 2)));
      expect(view.getByTestId("freshness-line").textContent).toBe("");

      expect(view.getByTestId("screen-inbox")).toBe(screen);
      expect(decisionButton(view, "배포를 금요일 오후에 할지 결정 필요")).toBe(row);
      expect(row.getAttribute("aria-current")).toBe("page");
      expect(decisionShown(view.getByTestId("detail-frame"))).toContain("배포를 금요일 오후에 할지 결정 필요");
      expect(core.stream.filter((connection) => connection.open)).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });
});


describe("work cards", () => {
  beforeEach(() => setWide(true));

  test("a finished worker run is no row in 완료; three rounds of one card stay one card", async () => {
    const view = await open("#/done", { wide: true });
    expect(view.getByTestId("screen-done").querySelectorAll('a[href^="#/runs/"]')).toHaveLength(0);
    view.unmount();
    const home = await open("#/running", { wide: true });
    expect(within(home.getByTestId("screen-running")).getAllByRole("link", { name: /릴리스 노트 정리/ })).toHaveLength(1);
    expect(home.container.querySelectorAll('a[href="#/runs/r9"], a[href="#/runs/r10"]')).toHaveLength(0);
  });
});

describe("work cards, round 4", () => {
  beforeEach(() => setWide(true));

  test("an agent's latest activity reads the same on its screen and on its 완료", async () => {
    const agentScreen = await open("#/agents/ag-2", { wide: true });
    const onAgent = agentScreen.getByTestId("agent-latest").textContent;
    agentScreen.unmount();
    const done = await open("#/done?agent=ag-2", { wide: true });
    expect(onAgent).toMatch(/^최근 활동 /);
    expect(done.getByTestId("done-latest").textContent).toBe(onAgent);
  });
});

describe("work cards, round 5", () => {
  beforeEach(() => setWide(true));

  test("the running group and the stopped group under it each have their heading and their own rows' number (lina-app#152)", async () => {
    const view = await open("#/running", { wide: true });
    const head = view.getByTestId("head-active");
    expect(head.querySelector("span")?.textContent).toBe("진행 중");
    expect(count(head.querySelector("[data-testid=count]"))).toBe(SCENE_COUNTS.running);
    expect(head.querySelector("[data-testid=stopped-count]")).toBeNull();
    const section = view.getByTestId("section-active");
    expect(rowsIn(section)).toBe(SCENE_COUNTS.running);
    expect(stoppedRows(section)).toBe(0);
    expect(within(section).getByRole("list").getAttribute("aria-label")).toBe("진행 중인 작업");
    const stopped = view.getByTestId("section-stopped");
    expect(view.getByTestId("head-stopped").textContent).toBe(`중단됨${SCENE_COUNTS.stopped}`);
    expect(stoppedRows(stopped)).toBe(SCENE_COUNTS.stopped);
    expect(section.compareDocumentPosition(stopped) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});

describe("work cards, round 6", () => {
  beforeEach(() => setWide(true));

  test("an agent's 완료 · 오늘 line opens 완료 filtered to that agent", async () => {
    const view = await open("#/agents/ag-1", { wide: true });
    expect(view.getByTestId("done-today").querySelector("a")?.getAttribute("href")).toBe("#/done?agent=ag-1");
  });
});

describe("#13 audit, round 7", () => {
  beforeEach(() => setWide(true));

  test("a card's detail head names the goal it serves beside its state and reason", async () => {
    const view = await open("#/cards/k-103", { wide: true });
    // Its goal's title is a 완료 line on the work tab, so its row leads with its own name and the head reads it, the goal
    // the line under it (lina-app#153, #242).
    expect(view.container.querySelector(".detail-head .detail-title")?.textContent).toBe("결제: 오류 문구 바꾸기");
    expect(view.getByTestId("card-goal").textContent).toContain("결제 화면 개편");
    expect(view.container.querySelector(".detail-head [data-testid=state]")?.textContent).toBe("중단됨 · 이유 없음 · 응답이 없어 멈췄어요");
  });
});

describe("the work tab's first screen (lina-app#124)", () => {
  test("at 390 the first screen is the lines: the first running row reads without a tap, and the menu opens from the header", async () => {
    const view = await open("#/", { wide: false });
    const running = within(view.getByTestId("screen-running")).getByRole("list", { name: "진행 중인 작업" });
    expect(running.querySelector("[data-testid=row] .title")?.textContent).toBeTruthy();
    expect(view.queryByTestId("sidebar")).toBeNull();
    fireEvent.click(view.getByRole("button", { name: "메뉴" }));
    const menu = view.getByRole("dialog", { name: "메뉴" });
    for (const id of ["nav-today", "nav-inbox", "nav-due", "nav-done", "nav-goals"]) expect(within(menu).getByTestId(id)).toBeTruthy();
    expect(within(menu).getByRole("list", { name: "에이전트" })).toBeTruthy();
    fireEvent.click(within(menu).getByTestId("nav-done").querySelector("a") as HTMLElement);
    await waitFor(() => expect(view.getByTestId("screen-title").textContent).toBe("완료"));
    expect(view.queryByRole("dialog", { name: "메뉴" })).toBeNull();
    expect(view.getByTestId("back").textContent).toBe("작업");
  });

  describe.each([
    ["1280", true],
    ["390", false],
  ])("at %s", (_width, wide) => {

    test("할 일 추가 in the 내 할 일 head opens one line and a date in place; saving lists the to-do there at once (lina-app#95)", async () => {
      const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
      const view = await open("#/", { wide, source });
      const mine = view.getByTestId("home-mine");
      expect(within(mine).queryByRole("textbox", { name: "할 일" })).toBeNull();
      fireEvent.click(within(mine).getByRole("button", { name: "할 일 추가" }));
      const field = within(mine).getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
      const date = within(mine).getByLabelText("마감일") as HTMLInputElement;
      expect(date.type).toBe("date");
      expect(document.activeElement).toBe(field);
      const save = within(mine).getByRole("button", { name: "저장" }) as HTMLButtonElement;
      expect(save.disabled).toBe(true);
      field.value = "영수증 정리";
      fireEvent.input(field);
      date.value = "2026-12-01";
      fireEvent.input(date);
      expect(save.disabled).toBe(false);
      fireEvent.click(save);
      await waitFor(() => expect(within(view.getByRole("list", { name: "내 할 일" })).getByRole("link", { name: containsText("영수증 정리") })).toBeTruthy());
      // The row is open on the home, so it can draw from the record's read before the add's toast (lina-app#152).
      await waitFor(() => expect(view.getByTestId("toast").textContent).toBe("할 일 추가함"));
      expect(within(mine).queryByRole("textbox", { name: "할 일" })).toBeNull();
      expect(count(within(mine).getByTestId("head-mine").querySelector("[data-testid=count]"))).toBe(3);
      expect(source.scene.rows.find((row) => row.title === "영수증 정리")).toMatchObject({ kind: "wait", due: "2026-12-01", on_person: true, goal_id: null, owner: source.scene.agents.agents[0].id });
    });

    test("a home with no work still offers 할 일 추가, so the first to-do can be written (lina-app#95)", async () => {
      const { scene } = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
      const empty = new SyntheticSource({
        scene: { ...scene, rows: [] },
      });
      Element.prototype.scrollIntoView = () => {}; // jsdom has none; the field scrolls itself into view on focus
      const view = await open("#/", { wide, source: empty });
      const mine = view.getByTestId("home-mine");
      expect(view.container.querySelector("p.empty")).not.toBeNull();
      fireEvent.click(within(mine).getByRole("button", { name: "할 일 추가" }));
      expect(within(mine).getByRole("textbox", { name: "할 일" })).toBeTruthy();
    });

    test("a refused to-do's line does not wait on the home for the next visit (lina-app#154)", async () => {
      class Refusing extends SyntheticSource {
        override async addItem() {
          return { ok: false as const, status: 400, detail: "text must be 1-25 characters after trimming" };
        }
      }
      Element.prototype.scrollIntoView = () => {}; // jsdom has none; the field scrolls itself into view on focus
      const view = await open("#/", { wide, source: new Refusing({ now: Math.floor(Date.now() / 1000) }) });
      fireEvent.click(within(view.getByTestId("home-mine")).getByRole("button", { name: "할 일 추가" }));
      const field = within(view.getByTestId("home-mine")).getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
      field.value = "영수증 정리";
      fireEvent.input(field);
      fireEvent.click(within(view.getByTestId("home-mine")).getByRole("button", { name: "저장" }));
      await waitFor(() => expect(within(view.getByTestId("home-mine")).getByTestId("write-error")).toBeTruthy());
      // Away to a card's page and back, the way the owner leaves the home and returns to it.
      fireEvent.click(view.getAllByRole("link").find((link) => /^#\/(cards|runs)\//.test(link.getAttribute("href") ?? "")) as HTMLElement);
      await waitFor(() => expect(window.location.hash).toMatch(/^#\/(cards|runs)\//));
      await act(async () => {
        window.history.back();
        await new Promise((resolve) => setTimeout(resolve, 100));
      });
      await waitFor(() => expect(window.location.hash).toBe("#/"));
      await waitFor(() => expect(view.getByTestId("home-mine")).toBeTruthy());
      expect(view.queryByTestId("write-error")).toBeNull();
    });

    test("a refused to-do keeps its text and shows one neutral line, never the core's own words (lina-app#95, #154)", async () => {
      class Refusing extends SyntheticSource {
        override async addItem() {
          return { ok: false as const, status: 409, detail: "기록이 읽기 전용이다" };
        }
      }
      const view = await open("#/", { wide, source: new Refusing({ now: Math.floor(Date.now() / 1000) }) });
      const mine = view.getByTestId("home-mine");
      fireEvent.click(within(mine).getByRole("button", { name: "할 일 추가" }));
      const field = within(mine).getByRole("textbox", { name: "할 일" }) as HTMLInputElement;
      field.value = "영수증 정리";
      fireEvent.input(field);
      fireEvent.click(within(mine).getByRole("button", { name: "저장" }));
      await waitFor(() => expect(within(mine).getByTestId("write-error").textContent).toBe("저장하지 못함 · 다시 시도"));
      expect((within(mine).getByRole("textbox", { name: "할 일" }) as HTMLInputElement).value).toBe("영수증 정리");
      expect(view.queryByTestId("toast")).toBeNull();
      expect(count(within(mine).getByTestId("head-mine").querySelector("[data-testid=count]"))).toBe(2);
    });

  });
});

describe("test environment teardown", () => {
  test("an effect left pending when the environment is torn down does not throw", async () => {
    const container = document.createElement("div");
    document.body.append(container);

    function Pending() {
      const [ran, setRan] = useState(false);
      useEffect(() => setRan(true), []);
      return <span>{ran ? "ran" : "pending"}</span>;
    }

    // testing-library's render runs inside act, which flushes effects and their
    // after-paint flush. Rendering with preact directly leaves the effect in
    // preact's after-paint queue, as a test that ends mid-update does.
    renderPreact(<Pending />, container);

    // The same flush src/test-setup.ts runs before a file's environment goes.
    // The setup before this fix had no such step, so the effect is still
    // pending below and its fallback timer throws once the globals are gone.
    const { flushAfterPaint } = (await import("./test-setup")) as {
      flushAfterPaint?: () => Promise<void>;
    };
    await flushAfterPaint?.();

    // vitest's jsdom teardown deletes the window globals. A preact fallback
    // timer still pending then calls cancelAnimationFrame and throws, which
    // vitest reports as an unhandled error and fails the run for.
    const cancelAnimationFrame = globalThis.cancelAnimationFrame;
    delete (globalThis as { cancelAnimationFrame?: typeof globalThis.cancelAnimationFrame }).cancelAnimationFrame;
    let text: string | null;
    try {
      await new Promise((resolve) => setTimeout(resolve, 60));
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
