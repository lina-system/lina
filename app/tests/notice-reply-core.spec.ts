import { expect, test } from "@playwright/test";
import { coreEnv, runSql, withToken } from "./helpers";

const { token, store } = coreEnv();
test.skip(!token || !store, "needs a fresh core with notice-reply-core.mock.json and its store");

test("a notice draft stays with the question answered on another device", async ({ page, browser, request }) => {
  const headers = { "X-Lina-Token": token ?? "", "X-Lina-Client": "web" };
  const seeded = await request.post("/api/lina/agents/mock/talk", { headers, data: { parts: [{ type: "text", text: "Book the meeting." }] } });
  expect(seeded.ok()).toBe(true);
  const items = await request.get("/api/lina/goals/items", { headers });
  const { items: rows }: { items: { id: string; title: string }[] } = await items.json();
  const day = rows.find((row) => row.title === "Which day?");
  if (!day) throw Error("Missing day question");
  const address = `/app/#/talk/mock?card=${day.id}`;
  await withToken(page, token, address);
  const outcome = '.agent-talk .item-card.is-folded';
  const card = `.agent-talk [data-item="${day.id}"]`;
  await expect(page.locator(card)).toHaveClass(/is-marked/);
  const field = page.locator(".agent-talk-form textarea");
  await field.fill("2");

  const other = await browser.newPage();
  try {
    await withToken(other, token, page.url());
    await other.locator(card).getByRole("button", { name: "Monday" }).click();
    await expect(other.locator(outcome).filter({ hasText: "Which day?" }).locator(".item-card-answer")).toHaveText(/Monday/);
  } finally { await other.close(); }

  const room = page.locator(".agent-talk .item-card").filter({ hasText: "Which room?" });
  await expect(room.getByRole("button", { name: "Elm" })).toBeEnabled();
  await expect(field).toHaveValue("2");
  const turns = () => runSql(store!, "SELECT count(*) FROM talk.turns");
  const before = turns();
  const response = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith(`/goals/items/${day.id}/talk`));
  await page.locator(".agent-talk-form .talk-send").click();
  expect((await response).status()).toBe(409);
  await expect(page.locator(outcome).filter({ hasText: "Which day?" }).locator(".item-card-answer")).toHaveText(/Monday/);
  await expect(field).toHaveValue("");
  await expect(page.locator('.agent-talk-form [role="status"]')).toContainText("Monday");
  await expect(page.getByTestId("talk-mine").filter({ hasText: /^2$/ })).toHaveCount(0);
  expect(turns()).toBe(before);
  await page.reload();
  await expect(room.getByRole("button", { name: "Elm" })).toBeEnabled();
  await expect(page.locator(outcome).filter({ hasText: "Which day?" }).locator(".item-card-answer")).toHaveText(/Monday/);
});
