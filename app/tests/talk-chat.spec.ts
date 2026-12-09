import { writeFileSync } from "node:fs";
import { expect, test, type Locator, type Page, type WebSocketRoute } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#187: the agent's window read through the core's client API (not `?source=synthetic`), the way the live hub
// answers: a long reply with a code block and a table drawn as markdown and never as HTML, a reply that comes in while
// the owner reads up, a refused send and a lost connection.
test.use({ serviceWorkers: "block" });
/** Noon UTC, the fixed clock of the test that reads 어제 and 오늘: those days hold whenever the run starts. */
const NOON = Date.UTC(2026, 10, 10, 12);
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"]];

const LONG_REPLY = [
  "## 오늘 정리",
  "",
  "**배포**는 금요일 오후, 순서는 아래와 같아요. `agents` 목록은 그대로 둬요.",
  "",
  "1. 변경 목록 모으기",
  "2. 검토 받기",
  "- [문서](https://example.com/docs)는 새 탭에서 열려요",
  "- [x](javascript:alert(1)) 는 링크가 아니에요",
  "- [ ] 배포 공지 쓰기",
  "- [x] 변경 목록 확인",
  "",
  '<img src=x onerror="window.__xss = 1"> 는 글자로만 보여요.',
  "",
  "```sh",
  "npm run build && node .agents/skills/verify-lina-app/scripts/verify.mjs drive --all --with-a-very-long-flag-name-that-does-not-fit",
  "```",
  "",
  "| 단계 | 담당 | 예상 시간 | 상태 | 메모 |",
  "| --- | --- | ---: | --- | --- |",
  "| 변경 목록 | 에이전트 | 10분 | 진행 중 | 지난주 목록과 맞춰 봄 |",
  "| 검토 | 사람 | 30분 | 대기 | 금요일 오전까지 |",
  "",
  "> 배포 뒤에는 상태 탭을 확인해 주세요.",
].join("\n");

interface Core {
  socket: () => WebSocketRoute | null;
  /** Lets the held send answer with the reply. */
  answer: () => void;
  refuse: boolean;
  /** The agent's conversation as the core keeps it; a turn `send` answers adds to it as the core would. */
  history: { id?: string; role: string; content: string; timestamp: number }[];
  /** Answers a send in place of the held reply: the frames of the turn. */
  send: ((message: string, ts: number) => [string, unknown][]) | null;
  /** The history reads never answer, so only the turn's own frames move the window. */
  stall: boolean;
}

/** `ids`: the history and the send carry the core's message ids (lina#753), as a hub on the current core does. */
async function serveCore(page: Page, ids = false, at = Date.now()): Promise<Core> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  const now = Math.floor(at / 1000);
  const history = [
    { role: "user", content: "[LINA app]\n\n어디까지 왔어요?", timestamp: now - 86_400 },
    { role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: now - 86_400 + 40 },
    { role: "assistant", content: "배포 순서는 답을 기다려요.", timestamp: now - 86_400 + 60 },
    { role: "user", content: "[LINA app]\n\n오늘 할 일을 정리해 주세요", timestamp: now - 120 },
    { role: "assistant", content: LONG_REPLY, timestamp: now - 100 },
  ].map((message, index) => (ids ? { id: `m_h${index}`, ...message } : message));
  let release: () => void = () => undefined;
  let held = new Promise<void>((resolve) => (release = resolve));
  const core: Core = {
    socket: () => socket,
    answer: () => {
      release();
      held = new Promise<void>((resolve) => (release = resolve));
    },
    refuse: false,
    history,
    send: null,
    stall: false,
  };
  let socket: WebSocketRoute | null = null;
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    const path = `${url.pathname}${url.search}`;
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === agentTalkPath("ag-1") && route.request().method() === "POST") {
      if (core.refuse) return route.fulfill({ status: 429, json: { detail: "busy" } });
      const ts = Math.floor(Date.now() / 1000);
      if (core.send) {
        const frames = core.send((route.request().postDataJSON() as { message: string }).message, ts);
        return route.fulfill({ status: 200, headers: { "Content-Type": "text/event-stream" }, body: frames.map(([event, data]) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`).join("") });
      }
      await held;
      const frame = (seq: number) => ({ session_id: "app-ag-1", run_id: "run-1", seq, ts });
      const events = [
        ["talk.started", { agent: "ag-1", session_id: "app-ag-1" }],
        ["assistant.delta", { ...frame(1), message_id: "m1", delta: "네, **확인**했어요." }],
        ["assistant.completed", { ...frame(2), message_id: "m1", content: "네, **확인**했어요." }],
        ["done", frame(3)],
      ];
      return route.fulfill({ status: 200, headers: { "Content-Type": "text/event-stream" }, body: events.map(([event, data]) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`).join("") });
    }
    if (url.pathname === agentTalkPath("ag-1")) {
      if (core.stall) return;
      return route.fulfill({ json: { agent: "ag-1", session_id: "app-ag-1", messages: history } });
    }
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(path) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket(
    (url) => url.pathname === EVENTS_PATH,
    (route) => {
      socket = route;
      route.send(JSON.stringify({ cursor: "c1", events: [] }));
    },
  );
  return core;
}

function phoneWidth(page: Page): boolean {
  return (page.viewportSize()?.width ?? 0) < 900;
}

async function openWindow(page: Page, ids = false, at?: number): Promise<Core> {
  const core = await serveCore(page, ids, at);
  await page.goto("/app/#/talk/ag-1");
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  await expect(page.getByTestId("talk-reply")).toHaveCount(3);
  return core;
}

test("a long reply draws its markdown inside the bubble: the code block and the table scroll sideways inside it, never the page, and no HTML from it runs", async ({ page }, info) => {
  await page.clock.setFixedTime(NOON);
  await openWindow(page, false, NOON);
  const talk = page.getByTestId("agent-talk");
  const reply = talk.getByTestId("talk-reply").last();
  await expect(reply.locator("p.md-heading strong")).toHaveText("오늘 정리");
  await expect(reply.locator("strong").nth(1)).toHaveText("배포");
  await expect(reply.locator("ol > li")).toHaveText(["변경 목록 모으기", "검토 받기"]);
  expect(await reply.locator("ul, ol").evaluateAll((lists) => lists.map((list) => getComputedStyle(list).listStyleType))).toEqual(["decimal", "disc"]);
  const link = reply.getByRole("link", { name: "문서" });
  await expect(link).toHaveAttribute("href", "https://example.com/docs");
  await expect(link).toHaveAttribute("target", "_blank");
  await expect(link).toHaveAttribute("rel", "noopener noreferrer");
  await expect(reply.locator("a")).toHaveCount(1);
  await expect(talk.locator("img, script")).toHaveCount(0);
  expect(await page.evaluate(() => (window as { __xss?: number }).__xss)).toBeUndefined();
  await expect(reply).toContainText('<img src=x onerror="window.__xss = 1">');
  await expect(reply.locator("blockquote")).toHaveText("배포 뒤에는 상태 탭을 확인해 주세요.");
  // A task list item is a read-only check named for its state, not its box as written (lina-app#190).
  await expect(reply.getByRole("checkbox")).toHaveCount(2);
  const open = reply.getByRole("checkbox", { name: "완료 안 됨" });
  const done = reply.getByRole("checkbox", { name: "완료", exact: true });
  await expect(open).not.toBeChecked();
  await expect(open).toBeDisabled();
  await expect(done).toBeChecked();
  await expect(done).toBeDisabled();
  await expect(reply.locator("li.md-task")).toHaveText(["배포 공지 쓰기", "변경 목록 확인"]);
  await expect(reply).not.toContainText("[ ]");
  const boxes = await reply.evaluate((element) => {
    const bubble = element.querySelector(".talk-bubble")!.getBoundingClientRect();
    const sideways = (selector: string) => {
      const box = element.querySelector(selector) as HTMLElement;
      const rect = box.getBoundingClientRect();
      return { scrolls: box.scrollWidth > box.clientWidth, inside: rect.left >= bubble.left - 1 && rect.right <= bubble.right + 1, overflow: getComputedStyle(box).overflowX };
    };
    const column = element.closest(".talk")!.getBoundingClientRect();
    return { code: sideways(".md-code"), table: sideways(".md-table"), share: bubble.width / column.width, font: getComputedStyle(element.querySelector(".md-code")!).fontFamily };
  });
  expect(boxes.code).toEqual({ scrolls: true, inside: true, overflow: "auto" });
  expect(boxes.table.inside).toBe(true);
  expect(boxes.table.overflow).toBe("auto");
  expect(boxes.share).toBeLessThanOrEqual(0.76);
  expect(boxes.font).toMatch(/mono/i);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1)).toBe(true);
  // Grouped: the agent's two messages of yesterday are one group, one mark, one name and one time; a date stands between the days.
  await expect(talk.getByTestId("talk-day")).toHaveText(["어제", "오늘"]);
  // The agent row's preview reads the reply's words, not its marks.
  if (!phoneWidth(page)) await expect(page.getByTestId("nav-talk-0").getByTestId("talk-preview")).toHaveText("오늘 정리");
  const groups = await talk.getByTestId("talk-group").evaluateAll((all) => all.map((group) => [group.classList.contains("is-mine") ? "me" : "agent", group.querySelectorAll(".talk-turn").length, group.querySelectorAll(".mark").length, group.querySelectorAll("[data-testid=talk-time]").length].join(":")));
  expect(groups).toEqual(["me:1:0:1", "agent:2:1:1", "me:1:0:1", "agent:1:1:1"]);
  await page.screenshot({ path: info.outputPath(`talk-markdown-${info.project.name}.png`) });
  await reply.locator(".md-table").scrollIntoViewIfNeeded();
  await reply.screenshot({ path: info.outputPath(`talk-markdown-reply-${info.project.name}.png`) });
});

/**
 * From now on, every move of the scroller: where it went, when, and for a move the page's code made, the call that made
 * it. Returns the read of that list.
 */
async function scrollMoves(scroller: Locator): Promise<() => Promise<unknown>> {
  await scroller.evaluate((element) => {
    const moves: { at: number; top: number; by: string }[] = [];
    (window as unknown as { __scrollMoves: typeof moves }).__scrollMoves = moves;
    const note = (by: string) => moves.push({ at: Math.round(performance.now()), top: Math.round(element.scrollTop), by });
    element.addEventListener("scroll", () => note("scroll event"));
    const proto = Element.prototype as unknown as Record<string, (...args: unknown[]) => unknown>;
    for (const name of ["scrollTo", "scrollBy", "scrollIntoView"]) {
      const real = proto[name];
      proto[name] = function (this: Element, ...args: unknown[]) {
        note(`${name}(${JSON.stringify(args)}) on ${this.className}\n${new Error().stack}`);
        return real.apply(this, args);
      };
    }
    const top = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    Object.defineProperty(Element.prototype, "scrollTop", {
      ...top,
      set(this: Element, value: number) {
        note(`scrollTop = ${value} on ${this.className}\n${new Error().stack}`);
        top.set!.call(this, value);
      },
    });
  });
  return () => scroller.evaluate(() => (window as unknown as { __scrollMoves: unknown }).__scrollMoves);
}

test("read up while a reply comes in: the window stays put and 맨 아래로 counts it, then returns to the bottom", async ({ page }, info) => {
  const core = await openWindow(page);
  const talk = page.getByTestId("agent-talk");
  const phone = (page.viewportSize()?.width ?? 0) < 900;
  const scroller = phone ? page.locator(".phone-main") : talk.locator(".agent-talk-turns");
  const gap = () => scroller.evaluate((element) => Math.round(element.scrollHeight - element.scrollTop - element.clientHeight));
  expect(await gap()).toBeLessThanOrEqual(48);
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill("배포 전에 한 번 더 알려 주세요");
  await field.press("Enter");
  await expect(talk.getByTestId("talk-mine").last()).toHaveAttribute("data-state", "sending");
  expect(await gap()).toBeLessThanOrEqual(48);
  await scroller.evaluate((element) => element.scrollTo(0, 0));
  const moves = await scrollMoves(scroller);
  const jump = talk.getByTestId("talk-jump");
  await expect(jump).toHaveAttribute("aria-label", "맨 아래로");
  core.answer();
  await expect(talk.getByTestId("talk-reply")).toHaveCount(4);
  await expect(jump).toHaveAttribute("aria-label", "맨 아래로 1");
  await expect(jump).toHaveText("1");
  const top = await scroller.evaluate((element) => element.scrollTop);
  // This failed once with the window at its end and has not been seen again (lina#79): a failure says what moved it.
  if (top !== 0) {
    const record = info.outputPath("scroll-moves.json");
    writeFileSync(record, JSON.stringify(await moves(), null, 2));
    await info.attach("scroll-moves", { path: record, contentType: "application/json" });
  }
  expect(top, "the window moved while the person read up; scroll-moves.json in test-results/ says what moved it").toBe(0);
  const size = (await jump.boundingBox())!;
  expect(size.width).toBeGreaterThanOrEqual(phone ? 44 : 40);
  // The button is what the page draws at its middle: above the field, not under it.
  expect(await jump.evaluate((button) => {
    const rect = button.getBoundingClientRect();
    const at = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
    return at !== null && button.contains(at);
  })).toBe(true);
  await page.screenshot({ path: info.outputPath(`talk-jump-${info.project.name}.png`) });
  await jump.click();
  await expect(jump).toHaveCount(0);
  expect(await gap()).toBeLessThanOrEqual(48);
});

// lina-app#474: the turn's last arrival is a card. It takes the typing bubble's place with the same key and no words,
// and the window at its end follows it, though no other line changes.
test("a card that takes the typing bubble's place keeps the window at the bottom", async ({ page }, info) => {
  const core = await openWindow(page);
  const talk = page.getByTestId("agent-talk");
  const phone = (page.viewportSize()?.width ?? 0) < 900;
  const scroller = phone ? page.locator(".phone-main") : talk.locator(".agent-talk-turns");
  const frame = (seq: number, ts: number) => ({ session_id: "app-ag-1", run_id: "run-card", seq, ts });
  core.send = (_message, ts) => [
    ["talk.started", { agent: "ag-1", session_id: "app-ag-1", message_id: "m_card_ask" }],
    ["message.started", { ...frame(1, ts), message: { id: "a-1", role: "assistant" } }],
    ["assistant.completed", { ...frame(2, ts), message_id: "a-1", content: "목표로 남겼어요." }],
    ["message.started", { ...frame(3, ts), message: { id: "a-card", role: "assistant", ref: { kind: "item", id: "G1" } } }],
    ["assistant.completed", { ...frame(4, ts), message_id: "a-card", content: "" }],
    ["done", frame(5, ts)],
  ];
  core.stall = true;
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill("목표로 남겨 주세요");
  await field.press("Enter");
  const card = talk.locator(".talk-card").last();
  await expect(card).toContainText("릴리스 노트 정리");
  await expect(talk.locator(".talk-typing")).toHaveCount(0);
  // The card is whole above the field's bar, and the window did not stop above it.
  const edges = await card.evaluate((element, onPhone) => {
    const bottom = element.getBoundingClientRect().bottom;
    const end = onPhone ? document.querySelector(".agent-talk-form")!.getBoundingClientRect().top : document.querySelector(".agent-talk-turns")!.getBoundingClientRect().bottom;
    return { bottom: Math.round(bottom), end: Math.round(end) };
  }, phone);
  expect(edges.bottom).toBeLessThanOrEqual(edges.end + 1);
  expect(await scroller.evaluate((element) => Math.round(element.scrollHeight - element.scrollTop - element.clientHeight))).toBeLessThanOrEqual(48);
  await page.screenshot({ path: info.outputPath(`talk-card-end-${info.project.name}.png`) });
});

test("a reply that broke off before the gateway kept it stays above the next exchange once the history is read again (lina-app#210)", async ({ page }, info) => {
  const core = await openWindow(page, true);
  const talk = page.getByTestId("agent-talk");
  const field = talk.getByRole("textbox", { name: "메시지" });
  const frame = (seq: number, ts: number) => ({ session_id: "app-ag-1", run_id: `run-${seq}`, seq, ts });
  // The first turn: the gateway took it, then the run failed before it kept anything.
  core.send = (_message, ts) => [
    ["talk.started", { agent: "ag-1", session_id: "app-ag-1", message_id: "m_broken" }],
    ["assistant.delta", { ...frame(1, ts), message_id: "r1", delta: "배포는" }],
    ["error", { ...frame(2, ts), cause: "ended_early" }],
  ];
  await field.fill("배포는 언제예요?");
  await field.press("Enter");
  await expect(talk.getByTestId("write-error")).toHaveText("답이 중간에 끊김");
  // The second turn comes back whole and the core keeps it.
  core.send = (message, ts) => {
    core.history.push({ id: "m_answered", role: "user", content: `[LINA app]\n\n${message}`, timestamp: ts }, { id: "m_answer", role: "assistant", content: "금요일 오후예요.", timestamp: ts });
    return [
      ["talk.started", { agent: "ag-1", session_id: "app-ag-1", message_id: "m_answered" }],
      ["assistant.completed", { ...frame(1, ts), message_id: "r2", content: "금요일 오후예요." }],
      ["done", frame(2, ts)],
    ];
  };
  await field.fill("다시 알려 주세요");
  await field.press("Enter");
  await expect(talk.getByTestId("talk-reply").last()).toHaveText("금요일 오후예요.");
  // Another device's exchange, then its change: the window reads the history again, and that read draws it.
  const at = Math.floor(Date.now() / 1000);
  core.history.push({ id: "m_other", role: "user", content: "[LINA app]\n\n다른 기기 질문", timestamp: at }, { id: "m_other_answer", role: "assistant", content: "다른 기기 답", timestamp: at });
  core.socket()?.send(JSON.stringify({ cursor: "c2", events: [{ source: "talk", kind: "message", id: "ag-1", at }] }));
  await expect(talk.getByTestId("talk-reply").last()).toHaveText("다른 기기 답");
  await expect(talk.getByTestId("talk-mine")).toHaveText(["어디까지 왔어요?", "오늘 할 일을 정리해 주세요", "배포는 언제예요?", "다시 알려 주세요", "다른 기기 질문"]);
  await expect(talk.getByTestId("talk-reply").filter({ hasText: "금요일 오후예요." })).toHaveCount(1);
  await page.screenshot({ path: info.outputPath(`talk-order-${info.project.name}.png`) });
});

test("a refused send says why in one line and a lost connection shows in the head", async ({ page }, info) => {
  const core = await openWindow(page);
  const talk = page.getByTestId("agent-talk");
  core.refuse = true;
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill("가짜 질문 하나");
  await talk.getByRole("button", { name: "보내기" }).click();
  await expect(talk.getByTestId("write-error")).toHaveText("에이전트가 바쁨");
  await expect(field).toHaveValue("가짜 질문 하나");
  await page.screenshot({ path: info.outputPath(`talk-refused-${info.project.name}.png`) });
  await page.unrouteAll({ behavior: "ignoreErrors" });
  await page.route("**/api/**", (route) => route.abort());
  // One change comes in while the core is unreachable: the read it asks for fails and the head says 연결 끊김.
  core.socket()?.send(JSON.stringify({ cursor: "c2", events: [{ source: "work", kind: "updated", id: "T1", at: Math.floor(Date.now() / 1000) }] }));
  await expect(page.getByTestId("freshness-line")).toHaveText("연결 끊김", { timeout: 15_000 });
  await expect(page.locator(".bottombar")).toBeVisible({ visible: (page.viewportSize()?.width ?? 0) < 900 });
  await page.screenshot({ path: info.outputPath(`talk-offline-${info.project.name}.png`) });
});
