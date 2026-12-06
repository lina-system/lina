import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

// lina-app#511: a goal the core holds while the person's open judgement to-dos are at the ceiling (lina#1541) reads 결정
// 대기 on its row and in its detail, and the detail's word leads to the to-dos. It runs against a local core with the mock
// model, from a checkout of lina-system/lina, seeded with tests/goal-held.sql (build the app first):
//   TMPDIR=<dir> scripts/mock-core.sh -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/goal-held.spec.ts --project=wide --project=phone --workers=1'
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const GOAL = "51100000-0000-4000-8000-000000000511";
const TITLE = "환불 문의 답장 정리";
const dsn = `host=${store} user=lina dbname=lina`;
const sql = (command: string) => execFileSync("psql", ["-XAtq", "-v", "ON_ERROR_STOP=1", dsn, "-c", command], { encoding: "utf8" }).trim();

test.beforeEach(async ({ page }) => {
  const seed = fileURLToPath(new URL("goal-held.sql", import.meta.url));
  if (sql(`SELECT count(*) FROM work.goals WHERE goal_id = '${GOAL}'`) === "0") execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", dsn, "-f", seed]);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
});

test("a goal held at the judgement ceiling reads 결정 대기 on its row and in its detail, and leads to the to-dos", async ({ page }, info) => {
  const width = page.viewportSize()?.width;
  console.log(`CORE ${info.project.name}: ${sql(`SELECT state || ' ' || detail::text FROM work.items WHERE item_id = '${GOAL}'`)}`);

  await page.goto("/app/#/todos");
  const row = page.getByTestId("goal-row").filter({ hasText: TITLE });
  await expect(row.locator(".goal-status")).toHaveText("결정 대기", { timeout: 30_000 });
  console.log(`SEEN ${info.project.name} row: ${JSON.stringify(await row.innerText())}`);
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath(`511-row-${width}.png`) });

  await row.locator("button").click();
  const state = page.locator("article.detail [data-testid=state]");
  await expect(state).toHaveText("결정 대기", { timeout: 30_000 });
  await expect(page.locator("article.detail")).not.toContainText("ceiling");
  console.log(`SEEN ${info.project.name} detail: ${JSON.stringify(await page.locator("article.detail").innerText())}`);
  await page.waitForFunction(() => document.getAnimations().every((each) => each.playState !== "running" || each.effect?.getTiming().iterations === Infinity));
  await page.screenshot({ path: info.outputPath(`511-detail-${width}.png`) });

  await state.getByRole("link", { name: "결정 대기" }).click();
  await expect(page).toHaveURL(/#\/todos$/);
  await expect(page.getByTestId("todo-row").first()).toBeVisible();
});
