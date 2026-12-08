import { expect, test, type Page } from "@playwright/test";
import type { Items, TodoItem } from "../src/api/client";
import { EVENTS_PATH, EVENTS_TICKET_PATH, routePath, type RouteName } from "../src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";

// lina#278: an approval's to-do reads in words on its card in the chat.
test.use({ serviceWorkers: "block" });
const ROUTES: readonly (readonly [RouteName, string?])[] = [["items"], ["items", "final:50"], ["agents"], ["settingsModels"]];
const COMMAND = "find . -maxdepth 1 -name no-such-file -delete; echo approved-run";

const row = {
  kind: "todo" as const, state: "not_started" as const, detail: [] as string[], since: 0, line: "", agent: "ag-1", doer: null, on_person: true,
  goal_id: null, task_id: null, conversation_id: null, due: null,
};
const asked = { answer: null, answered_by: null, answer_source: null, note: null, opened_by: "agent" as const, judgement: true, endable: false, material: "", options: ["approve", "reject"], reason: "", recommend: "" };
const TODOS: TodoItem[] = [
  { ...row, id: "ap-del", title: "secret_delete", todo: { ...asked, approval: { code: "secret_delete", target: "mail", data: { title: "mail", vault: "test-vault" } } } },
  { ...row, id: "ap-share", title: "secret_share", todo: { ...asked, approval: { code: "secret_share", target: "mail", data: { title: "mail", vault: "test-vault", addresses: ["friend@example.com"], expires_in: 604_800, once: true } } } },
  { ...row, id: "ap-find", title: "find -delete", todo: { ...asked, approval: { code: "find_delete", target: COMMAND } } },
];

/** The core as it answers with the two approvals' to-dos open and their cards in the agent's conversation. */
async function serveCore(page: Page): Promise<void> {
  const source = new SyntheticSource();
  const bodies = new Map<string, unknown>();
  for (const [name, id] of ROUTES) {
    const result = await source.read(name, id);
    if (result.kind === "data") bodies.set(routePath(name, id), result.data);
  }
  (bodies.get(routePath("items")) as Items).items.push(...TODOS);
  const messages = TODOS.map((todo, at) => ({ id: `m${at}`, role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: todo.id } }));
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === routePath("approvals")) return route.fulfill({ json: { approvals: [], biometric: false } });
    if (url.pathname.startsWith("/api/lina/agents/")) return route.fulfill({ json: { agent: "ag-1", session_id: "s", messages } });
    const body = bodies.get(`${url.pathname}${url.search}`) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  await page.routeWebSocket(
    (url) => url.pathname === EVENTS_PATH,
    (route) => route.send(JSON.stringify({ cursor: "c1", events: [] })),
  );
}

test("the approvals' to-do cards read what is being approved, in words", async ({ page }, info) => {
  await serveCore(page);
  await page.goto("/app/#/talk/ag-1");
  const cards = page.getByTestId("agent-talk").getByTestId("item-card");
  await expect(cards.locator(".item-card-title")).toHaveText(["비밀 정보 삭제", "비밀 정보 공유", "찾은 파일 삭제"]);
  await expect(cards.locator(".item-card-command")).toHaveText(["mail", "mail", COMMAND]);
  await expect(cards.nth(0).locator(".item-card-status")).toContainText("test-vault");
  await expect(cards.nth(1).locator(".item-card-status")).toContainText("test-vault · friend@example.com · 7일 유효 · 한 번만 열림");
  for (const at of [0, 1, 2]) await expect(cards.nth(at).locator(".item-card-tile")).toHaveText(["거절", "승인"]);
  await expect(cards.nth(0)).not.toContainText(/secret_delete|approve|reject/);
  await expect(cards.nth(1)).not.toContainText(/secret_share|approve|reject/);
  await expect(cards.nth(2)).not.toContainText(/find -delete|reject/);
  await cards.nth(2).scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath("approval-todo.png"), animations: "disabled" });
});
