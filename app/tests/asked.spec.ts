import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type AgentTalkHistory, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#335: an answered question of the history is folded to one line with its answer, also after a reload.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"]];

type Message = AgentTalkHistory["messages"][number];

/** The core with the history `history` holds. */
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

function earlier(now: number): Message[] {
  return [
    { id: "m_h0", role: "user", content: "[LINA app]\n\n어디까지 왔어요?", timestamp: now - 120 },
    { id: "m_h1", role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: now - 100 },
  ];
}

/** The conversation as it reads: each message and card in order, without the times. */
function conversation(page: Page): Promise<string[]> {
  return page.getByTestId("agent-talk").locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=talk-answered]").allInnerTexts();
}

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
  const before = await conversation(page);
  expect(before).toHaveLength(4);

  await page.reload();
  await expect(folded).toHaveText("승인 · 거절");
  await expect(talk.getByRole("group", { name: "승인 · 거절" })).toBeVisible();
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect.poll(() => conversation(page)).toEqual(before);
});
