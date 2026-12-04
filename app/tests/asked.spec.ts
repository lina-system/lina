import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, clarifyPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type AgentTalkHistory, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#335: an answered question stays in the chat, folded to one line with its answer, live and after a reload.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"]];
const QUESTION = "배포는 언제 할까요?";
const CHOICES = ["금요일 오후", "월요일 오전"];
const RECOMMEND = "월요일 오전";

type Message = AgentTalkHistory["messages"][number];

interface TalkStream {
  talkStream?: ReadableStreamDefaultController<Uint8Array>;
}

/** The core with the history `history` holds, which a test adds to as the turn goes. */
async function serveCore(page: Page, history: Message[]): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === routePath("approvals")) return route.fulfill({ json: { approvals: [], biometric: false } });
    if (url.pathname === agentTalkPath("ag-1")) return route.fulfill({ json: { agent: "ag-1", session_id: "app-ag-1", messages: history } });
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket(
    (url) => url.pathname === EVENTS_PATH,
    (route) => route.send(JSON.stringify({ cursor: "c1", events: [] })),
  );
}

/** `route.fulfill` sends a body whole, and a live question lives only while its turn streams: the page holds the talk POST's stream open for `send`. */
async function holdTalkStream(page: Page): Promise<void> {
  await page.addInitScript((path) => {
    const real = window.fetch.bind(window);
    window.fetch = (input, init) => {
      if (init?.method !== "POST" || input !== path) return real(input, init);
      const body = new ReadableStream<Uint8Array>({ start: (controller) => void ((window as unknown as TalkStream).talkStream = controller) });
      return Promise.resolve(new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream" } }));
    };
  }, agentTalkPath("ag-1"));
}

async function send(page: Page, events: readonly (readonly [string, object])[]): Promise<void> {
  const text = events.map(([event, data]) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`).join("");
  await page.waitForFunction(() => (window as unknown as TalkStream).talkStream !== undefined);
  await page.evaluate((chunk) => (window as unknown as TalkStream).talkStream?.enqueue(new TextEncoder().encode(chunk)), text);
}

function earlier(now: number): Message[] {
  return [
    { id: "m_h0", role: "user", content: "[LINA app]\n\n어디까지 왔어요?", timestamp: now - 120 },
    { id: "m_h1", role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: now - 100 },
  ];
}

/** The conversation as it reads: each message and card in order, without the times. */
function conversation(page: Page): Promise<string[]> {
  return page.getByTestId("agent-talk").locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=talk-answered], [data-testid=talk-question], [data-testid=approval-card]").allInnerTexts();
}

test("a live question is answered with a tap: it folds to one line, and a reload holds the same conversation", async ({ page }, info) => {
  const now = Math.floor(Date.now() / 1000);
  const history = earlier(now);
  await serveCore(page, history);
  await holdTalkStream(page);
  const answers: unknown[] = [];
  await page.route(`**${clarifyPath("cl-1")}`, async (route) => {
    answers.push(route.request().postDataJSON());
    return route.fulfill({ json: { request_id: "cl-1", resolved: 1 } });
  });
  await page.goto("/app/#/talk/ag-1");
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-reply")).toHaveCount(1);

  const message = "배포 일정을 잡아 주세요";
  history.push({ id: "m_ask", role: "user", content: `[LINA app]\n\n${message}`, timestamp: now });
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill(message);
  await field.press("Enter");
  const frame = (seq: number) => ({ session_id: "app-ag-1", run_id: "run-1", seq, ts: now });
  await send(page, [
    ["talk.started", { agent: "ag-1", session_id: "app-ag-1", message_id: "m_ask" }],
    ["message.started", { ...frame(1), message: { id: "m_reply", role: "assistant" } }],
    ["assistant.completed", { ...frame(2), message_id: "m_reply", content: "일정을 확인했어요." }],
    ["clarify.request", { ...frame(3), request_id: "cl-1", question: QUESTION, choices: CHOICES, recommend: RECOMMEND }],
  ]);
  const open = talk.getByTestId("talk-question");
  await expect(open).toContainText(QUESTION);
  await expect(open.getByRole("button")).toHaveText([RECOMMEND, "금요일 오후"]);
  await expect(open.getByRole("button", { name: RECOMMEND })).toHaveClass(/is-recommended/);

  await open.getByRole("button", { name: "금요일 오후" }).click();
  const folded = talk.getByTestId("talk-answered");
  await expect(folded).toHaveText("배포는 언제 할까요? · 금요일 오후");
  await expect(talk.getByRole("group", { name: "배포는 언제 할까요? · 금요일 오후" })).toBeVisible();
  await expect(open).toHaveCount(0);
  await expect.poll(() => answers).toEqual([{ answer: "금요일 오후" }]);

  history.push(
    { id: "m_reply", role: "assistant", content: "일정을 확인했어요.", timestamp: now },
    { id: "call_1", role: "clarify", content: QUESTION, timestamp: now, question: { options: CHOICES, recommend: RECOMMEND, state: "answered", answer: "금요일 오후", answered_by: "person", answered_at: now } },
    { id: "m_close", role: "assistant", content: "금요일 오후로 잡았어요.", timestamp: now },
  );
  await send(page, [
    ["message.started", { ...frame(4), message: { id: "m_close", role: "assistant" } }],
    ["assistant.completed", { ...frame(5), message_id: "m_close", content: "금요일 오후로 잡았어요." }],
    ["done", frame(6)],
  ]);
  await page.evaluate(() => (window as unknown as TalkStream).talkStream?.close());
  await expect(talk.getByTestId("talk-reply")).toHaveCount(3);
  await expect(talk.getByTestId("talk-mine")).toHaveCount(2);
  // The last bubble arrives after its gap (lina-app#464).
  await expect(talk.getByTestId("talk-live")).toHaveCount(0);
  const before = await conversation(page);
  expect(before).toHaveLength(6);
  expect(before[4]).toContain("금요일 오후");

  await page.reload();
  await expect(folded).toHaveText("배포는 언제 할까요? · 금요일 오후");
  await expect(talk.getByRole("group", { name: "배포는 언제 할까요? · 금요일 오후" })).toBeVisible();
  await expect(talk.getByTestId("talk-reply")).toHaveCount(3);
  await expect.poll(() => conversation(page)).toEqual(before);
  await folded.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath(`asked-${info.project.name}.png`) });
});

test("a declined approval of the history is folded to one line, before and after a reload", async ({ page }) => {
  const now = Math.floor(Date.now() / 1000);
  const summary = "git force push (rewrites remote history)";
  await serveCore(page, [
    ...earlier(now),
    { id: "call_2", role: "approval", content: summary, timestamp: now - 60, question: { options: ["approve", "reject"], recommend: null, state: "answered", answer: "reject", answered_by: "person", answered_at: now - 50 } },
    { id: "m_h2", role: "assistant", content: "올리지 않았어요.", timestamp: now - 40 },
  ]);
  await page.goto("/app/#/talk/ag-1");
  const talk = page.getByTestId("agent-talk");
  const folded = talk.getByTestId("talk-answered");
  await expect(folded).toHaveText("승인 · 거절");
  await expect(talk.getByRole("group", { name: "승인 · 거절" })).toBeVisible();
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect(talk.getByTestId("approval-card")).toHaveCount(0);
  const before = await conversation(page);
  expect(before).toHaveLength(4);

  await page.reload();
  await expect(folded).toHaveText("승인 · 거절");
  await expect(talk.getByRole("group", { name: "승인 · 거절" })).toBeVisible();
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect.poll(() => conversation(page)).toEqual(before);
});
