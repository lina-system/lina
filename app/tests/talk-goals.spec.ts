import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// The app's service worker would fetch past page.route once it takes the page.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["devices"], ["modelsState"], ["checks"], ["settingsModels"]];

async function serveCore(page: Page): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    const path = `${url.pathname}${url.search}`;
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === agentTalkPath("ag-1")) return route.fulfill({ json: { agent: "ag-1", session_id: null, messages: [] } });
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(path) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, (socket) => socket.send(JSON.stringify({ cursor: "c1", events: [] })));
}

test("on a phone the card is absent and the conversation is on screen", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "phone layout only");
  await serveCore(page);
  await page.goto("/app/#/talk/ag-1");
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await expect(page.getByTestId("agent-card")).toHaveCount(0);
  await expect(page.getByText("에이전트 · 목표")).toHaveCount(0);
});
