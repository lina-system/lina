import { expect, test, type Page } from "@playwright/test";
import type { Item } from "../src/api/client";
import { EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#428: a secret write as a goal's decision row.
test.use({ serviceWorkers: "block" });
const ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"], ["item", "G1"]];
const DECISIONS = [
  { sentence: null, data: { action: "add", title: "Staging DB", fields: ["username", "password"], vault: "Team Ops" }, origin: "agent", tier: 2 },
  { sentence: null, data: { action: "archive", title: "Old DB", vault: "Team Ops", restorable: true }, origin: "agent", tier: 2 },
];

/** The core as it answers with goal G1 holding two secret writes. */
async function serveCore(page: Page): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  const goal = bodies.get(routePath("item", "G1")) as Item & { goal: { decisions: unknown[] } };
  goal.goal.decisions = DECISIONS;
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket(
    (url) => url.pathname === EVENTS_PATH,
    (route) => route.send(JSON.stringify({ cursor: "c1", events: [] })),
  );
}

test("a goal's decision rows read its secret writes by the app's labels", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/items/G1");
  await expect(page.getByTestId("item-decided").getByTestId("decision-row").locator(".decision-text")).toHaveText(["비밀 정보 추가 · Staging DB · username, password · Team Ops", "비밀 정보 보관 · Old DB · Team Ops · 복원 가능"]);
  await page.screenshot({ path: `captures/secret-write-${info.project.name}.png`, animations: "disabled" });
});
