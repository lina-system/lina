import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test";

// lina-app#395: a goal that waits on the person says 결정 필요 once in its card, its card page and its detail, before
// and after a reload. It runs against a local core with the mock model, from a checkout of lina-system/lina, seeded with
// tests/state-word-once.sql through the store's socket folder under TMPDIR:
//   TMPDIR=<dir> scripts/mock-core.sh <app>/tests/state-word-once.mock.json -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/state-word-once.spec.ts --project=wide --project=phone --workers=1'
// LINA_SHOTS (a folder) keeps the screenshots outside the test's output.
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const headers = { "X-Hermes-Session-Token": token ?? "" };
const STATE_WORD = /결정 필요|승인 필요/g;

test.beforeAll(() => {
  const seed = fileURLToPath(new URL("state-word-once.sql", import.meta.url));
  const dsn = `host=${store} user=lina dbname=lina`;
  const seeded = execFileSync("psql", ["-XAtq", dsn, "-c", "SELECT count(*) FROM work.goals WHERE agent = 'mock'"], { encoding: "utf8" }).trim();
  if (seeded === "0") execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", dsn, "-f", seed]);
});

async function once(place: Locator, name: string) {
  await expect(place).toContainText("결정 필요", { timeout: 30_000 });
  expect((await place.innerText()).match(STATE_WORD)?.length, name).toBe(1);
}

async function shot(page: Page, info: TestInfo, name: string) {
  const file = `${name}-${page.viewportSize()?.width}.png`;
  await page.waitForFunction(() => document.getAnimations().every((each) => each.playState !== "running" || each.effect?.getTiming().iterations === Infinity));
  await page.screenshot({ path: process.env.LINA_SHOTS ? `${process.env.LINA_SHOTS}/${file}` : info.outputPath(file) });
}

test("a goal waiting on the person says 결정 필요 once in its card, its card page and its detail, before and after a reload", async ({ page, request }, info) => {
  const { items } = (await (await request.get("/api/lina/work/items", { headers })).json()) as { items: { id: string; kind: string; title: string }[] };
  const goal = items.find((each) => each.kind === "goal" && each.title === "모임 날짜 정하기")!;
  const todo = items.find((each) => each.kind === "todo" && each.title === "언제가 좋아요?")!;
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");

  // The card: its 수신함 row, which opens its card page.
  await page.goto("/app/#/inbox");
  const row = page.getByRole("link", { name: /언제가 좋아요\?/ });
  await once(row, "수신함 row");
  await row.click();
  await expect(page).toHaveURL(new RegExp(`#/cards/${todo.id}`));
  for (const read of ["before reload", "after reload"]) {
    if (read === "after reload") await page.reload();
    const card = page.locator("article[data-testid=screen-card]");
    await expect(card.getByTestId("decision")).toBeVisible({ timeout: 30_000 });
    await once(card, `card page ${read}`);
  }
  await shot(page, info, "card-page");

  // The goal's detail.
  await page.goto(`/app/#/todos?detail=${goal.id}`);
  for (const read of ["before reload", "after reload"]) {
    if (read === "after reload") await page.reload();
    await once(page.locator("article.detail"), `goal detail ${read}`);
  }
  await shot(page, info, "goal-detail");

  // The to-do's detail.
  await page.goto(`/app/#/todos?detail=${todo.id}`);
  for (const read of ["before reload", "after reload"]) {
    if (read === "after reload") await page.reload();
    await once(page.locator("article.detail"), `to-do detail ${read}`);
  }
});
