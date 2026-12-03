import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";
import { LONG_TALK_TURNS, longTalk } from "./long-talk";

// lina-app#206: UI QA round 15, layout only. The core's client API (not `?source=synthetic`) serves the synthetic scene
// with a first agent whose app conversation is as long as the live hub's (tests/long-talk.ts) and a model row as long
// as the hub's: a provider/model id, no price (`—`) and a four-digit token count. Invented names.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["devices"], ["modelsState"], ["checks"], ["settingsModels"]];

async function serveCore(page: Page): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  const history = longTalk("ag-1", Math.floor(Date.now() / 1000));
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === agentTalkPath("ag-1")) return route.fulfill({ json: history });
    if (url.pathname.startsWith("/api/lina/agents/") && url.pathname.endsWith("/talk")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, (socket) => socket.send(JSON.stringify({ cursor: "c1", events: [] })));
}

async function open(page: Page, hash: string): Promise<void> {
  await serveCore(page);
  await page.goto(`/app/${hash}`);
  await expect(page.getByTestId("freshness-line")).toHaveText("");
}

for (const colorScheme of ["light", "dark"] as const) {
  test.describe(`phone ${colorScheme}`, () => {
    test.skip(({ viewport }) => (viewport?.width ?? 0) > 500, "phone layout only");
    test.use({ colorScheme });

    test("a conversation three screens long stays on screen and the card is absent", async ({ page }) => {
      await open(page, "#/talk/ag-1");
      await expect(page.getByTestId("talk-reply")).toHaveCount(LONG_TALK_TURNS);
      await expect(page.getByTestId("agent-card")).toHaveCount(0);
      await expect(page.getByText("에이전트 · 목표")).toHaveCount(0);
      const main = page.locator(".phone-main");
      const size = await main.evaluate((element) => ({ scroll: element.scrollHeight, client: element.clientHeight }));
      expect(size.scroll, "the conversation is at least three screens").toBeGreaterThanOrEqual(3 * size.client);
    });

    test("the conversation head picture stays 38 px", async ({ page }) => {
      await open(page, "#/talk/ag-1");
      const mark = (await page.locator(".navbar .talk-head > .mark").boundingBox())!;
      expect([mark.width, mark.height]).toEqual([38, 38]);
    });
  });
}

test.describe("wide", () => {
  test.skip(({ viewport }) => (viewport?.width ?? 0) < 900, "wide layout only");

  test("the conversation head picture is 36 px, centred in the toolbar", async ({ page }, info) => {
    await open(page, "#/talk/ag-1");
    const toolbar = (await page.locator(".toolbar").boundingBox())!;
    const mark = (await page.locator(".toolbar .talk-head > .mark").boundingBox())!;
    await page.screenshot({ path: info.outputPath(`talk-head-1280-${info.project.name}.png`) });
    expect([mark.width, mark.height]).toEqual([36, 36]);
    expect(mark.y - toolbar.y).toBeGreaterThanOrEqual(7);
    expect(toolbar.y + toolbar.height - (mark.y + mark.height)).toBeGreaterThanOrEqual(7);
  });
});
