import { expect, test, type Page } from "@playwright/test";
import type { Item } from "../src/api/client";
import { EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina-app#428: the two secret approvals' cards in the chat, and a secret write as a goal's decision row.
test.use({ serviceWorkers: "block" });
const ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"], ["item", "G1"]];
const VALUE = "pw-7Hq2-never-drawn";
const approval = { agent: "ag-1", target: "Staging DB", content_version: "v1", expires_at: 4_000_000_000, state: "pending" };
const APPROVALS = [
  { ...approval, request_id: "ap-del", action_summary: "secret_delete", code: "secret_delete", data: { title: "Staging DB", vault: "Team Ops" } },
  {
    ...approval,
    request_id: "ap-share",
    action_summary: "secret_share",
    code: "secret_share",
    data: { title: "Staging DB", vault: "Team Ops", addresses: ["mira.ops"], expires_in: 604_800, once: true, value: VALUE },
  },
];
const DECISIONS = [
  { sentence: null, data: { action: "add", title: "Staging DB", fields: ["username", "password"], vault: "Team Ops" }, origin: "agent", tier: 2 },
  { sentence: null, data: { action: "archive", title: "Old DB", vault: "Team Ops", restorable: true }, origin: "agent", tier: 2 },
];

/** The core as it answers with two secret approvals pending and goal G1 holding two secret writes. */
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
    if (url.pathname === routePath("approvals")) return route.fulfill({ json: { approvals: APPROVALS, biometric: false } });
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket(
    (url) => url.pathname === EVENTS_PATH,
    (route) => route.send(JSON.stringify({ cursor: "c1", events: [] })),
  );
}

test("the secret delete and share cards lay out their data and no value", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/talk/ag-1");
  const cards = page.getByTestId("agent-talk").getByTestId("approval-card");
  await expect(cards.locator(".item-card-title")).toHaveText(["비밀 정보 삭제", "비밀 정보 공유"]);
  await expect(cards.nth(0).locator(".item-card-status")).toContainText("Team Ops");
  await expect(cards.nth(1).locator(".item-card-status")).toContainText("Team Ops · mira.ops · 7일 유효 · 한 번만 열림");
  await expect(page.getByTestId("agent-talk")).not.toContainText(VALUE);
  await cards.nth(1).scrollIntoViewIfNeeded();
  await page.screenshot({ path: `captures/secret-approval-${info.project.name}.png`, animations: "disabled" });
});

test("a goal's decision rows read its secret writes by the app's labels", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/items/G1");
  await expect(page.getByTestId("item-decided").getByTestId("decision-row").locator(".decision-text")).toHaveText(["비밀 정보 추가 · Staging DB · username, password · Team Ops", "비밀 정보 보관 · Old DB · Team Ops · 복원 가능"]);
  await page.screenshot({ path: `captures/secret-write-${info.project.name}.png`, animations: "disabled" });
});
