import { expect, test, type Page } from "@playwright/test";
import { EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#178: UI QA round 11. A check's line is an engine's English error. The synthetic scene is served through the core's client API in that shape, in made-up names, dark only.
test.use({ serviceWorkers: "block" });
const LIST_ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["devices"], ["modelsState"], ["checks"], ["settingsModels"]];
/** An engine's English error, as a check's line comes from the hub; invented names. */
const ENGLISH_LINE = "hold: tool on node 0.2.2-rc.1 (trial): trial: ACP error: Internal error: turn failed: fake-route: no API key";
/** Product names and short abbreviations a Korean line may keep. */
const KEPT = /DeepSeek|OCX|API|PR|QA/g;



async function serveCore(page: Page): Promise<void> {
  const at = Math.floor(Date.now() / 1000) - 20 * 60;
  const scene = new SyntheticSource().scene;
  const checks = { ...scene.checks, checks: [{ name: "fake-check", ok: false, line: ENGLISH_LINE, at, staleAfter: 3600, stale: false, state: "failing" as const, file: "fake-check.json" }, ...scene.checks.checks] };
  const source = new SyntheticSource({ scene: { ...scene, checks } });
  const bodies = new Map<string, unknown>();
  for (const [name, id] of LIST_ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, (socket) => socket.send(JSON.stringify({ cursor: "c1", events: [] })));
}


test.beforeEach(async ({ page }, info) => {
  test.skip(info.project.name === "wide", "dark only: the phone and the wide window are driven dark");
  await page.emulateMedia({ colorScheme: "dark" });
});

test("a check whose line is English reads its Korean line only, with no 자세히", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/status");
  const checks = page.getByRole("list", { name: "점검" });
  await expect(checks.locator(".status-check-row").first()).toBeVisible();
  await checks.scrollIntoViewIfNeeded();
  await checks.screenshot({ path: info.outputPath(`checks-${page.viewportSize()?.width ?? 0}.png`) });
  await expect(checks.getByText("자세히")).toHaveCount(0);
  await expect(checks.locator("details")).toHaveCount(0);
  const text = (await checks.textContent()) ?? "";
  expect(text.replace(KEPT, "")).not.toMatch(/[A-Za-z]/);
});
