import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#334: an approval a turn asks for is a card in the chat, and a reload shows the same conversation.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["devices"], ["modelsState"], ["checks"], ["settingsModels"]];
const COMMAND = "git push --force origin feature/release-notes";

/** The core as it answers a turn that asks: the history keeps the turn, and the approval is listed while it waits. */
async function serveCore(page: Page): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  const now = Math.floor(Date.now() / 1000);
  const history = [
    { id: "m_h0", role: "user", content: "[LINA app]\n\n어디까지 왔어요?", timestamp: now - 120 },
    { id: "m_h1", role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: now - 100 },
  ];
  const approvals: object[] = [];
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === routePath("approvals")) return route.fulfill({ json: { approvals, biometric: false } });
    if (url.pathname === agentTalkPath("ag-1") && route.request().method() === "POST") {
      const ts = Math.floor(Date.now() / 1000);
      const { message } = route.request().postDataJSON() as { message: string };
      const approval = { agent: "ag-1", request_id: "ap-1", target: COMMAND, action_summary: "git force push (rewrites remote history)", content_version: "v1", expires_at: ts + 600, state: "pending" };
      history.push({ id: "m_ask", role: "user", content: `[LINA app]\n\n${message}`, timestamp: ts }, { id: "m_reply", role: "assistant", content: "원격 브랜치를 덮어써요.", timestamp: ts });
      approvals.push(approval);
      const frame = (seq: number) => ({ session_id: "app-ag-1", run_id: "run-1", seq, ts });
      const events = [
        ["talk.started", { agent: "ag-1", session_id: "app-ag-1", message_id: "m_ask" }],
        ["assistant.completed", { ...frame(1), message_id: "m_reply", content: "원격 브랜치를 덮어써요." }],
        ["approval.request", { ...frame(2), ...approval }],
      ];
      return route.fulfill({ status: 200, headers: { "Content-Type": "text/event-stream" }, body: events.map(([event, data]) => `event: ${String(event)}\ndata: ${JSON.stringify(data)}\n\n`).join("") });
    }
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

/** The conversation as it reads: each message and card in order, without the times. */
function conversation(page: Page): Promise<string[]> {
  return page.getByTestId("agent-talk").locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=approval-card]").allInnerTexts();
}

test("a turn asks for an approval: its card stands in the chat, and a reload holds the same conversation", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/talk/ag-1");
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-reply")).toHaveCount(1);
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill("릴리스 노트 브랜치를 올려 주세요");
  await field.press("Enter");
  const card = talk.getByTestId("approval-card");
  await expect(card).toContainText(COMMAND);
  await expect(card).not.toContainText("rewrites remote history");
  await expect(card.getByRole("button")).toHaveText(["거절", "승인"]);
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect(talk.getByTestId("talk-mine")).toHaveCount(2);
  const before = await conversation(page);
  expect(before).toHaveLength(5);

  await page.reload();
  await expect(card).toContainText(COMMAND);
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect.poll(() => conversation(page)).toEqual(before);
  const bar = page.getByTestId("pinned-bar");
  await expect(bar).toBeVisible();
  await card.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath(`approval-${info.project.name}.png`) });
});
