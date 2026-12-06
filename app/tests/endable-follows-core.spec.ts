import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

// lina-app#509: the checkbox follows the core's `todo.endable`, 완료 holds the to-dos the agent ended on the person's word,
// and a rename the owner-device gate refuses says this device cannot change it. It runs against a local core with the
// mock model, from a checkout of lina-system/lina, seeded with tests/endable-follows-core.sql:
//   TMPDIR=<dir> scripts/mock-core.sh -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/endable-follows-core.spec.ts --project=wide --project=phone --workers=1'
// The core is served with its owner-device gate closed, as scripts/mock-core.sh serves it.
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const GOAL = "50900000-0000-4000-8000-000000000001";
const LEFT = "50900000-0000-4000-8000-000000000014";
const dsn = `host=${store} user=lina dbname=lina`;
const sql = (command: string) => execFileSync("psql", ["-XAtq", "-v", "ON_ERROR_STOP=1", dsn, "-c", command], { encoding: "utf8" }).trim();

test.beforeEach(async ({ page }) => {
  const seed = fileURLToPath(new URL("endable-follows-core.sql", import.meta.url));
  if (sql(`SELECT count(*) FROM work.goals WHERE goal_id = '${GOAL}'`) === "0") execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", dsn, "-f", seed]);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
});

async function settled(page: Page) {
  await expect(page.getByText("불러오는 중")).toHaveCount(0, { timeout: 30_000 });
  await page.waitForFunction(() => document.getAnimations().every((each) => each.playState !== "running" || each.effect?.getTiming().iterations === Infinity));
}

const row = (page: Page, title: string) => page.getByTestId("todo-row").filter({ hasText: title });

test("each row's mark follows endable, and 완료 counts the ones the agent ended on the person's word", async ({ page }, info) => {
  await page.goto("/app/#/todos");
  await expect(row(page, "앨범 표지 사진 고르기")).toHaveCount(1, { timeout: 30_000 });
  for (const title of ["우표 사기", "서명한 신청서 보내기", "앨범 표지 사진 고르기"]) await expect(row(page, title).locator("button.item-card-mark.is-checkbox")).toHaveCount(1);
  await expect(row(page, "무슨 요일이 좋아요?").locator("button.item-card-mark")).toHaveCount(0);
  await expect(row(page, "무슨 요일이 좋아요?").locator(".item-card-mark.is-question")).toHaveCount(1);
  await expect(row(page, "앨범 표지 사진 고르기")).not.toContainText("결정 필요");
  const toggle = page.getByTestId("todo-finished-toggle");
  await expect(toggle).toHaveText("완료 3");
  await toggle.click();
  await expect(page.getByTestId("finished-row")).toHaveCount(3);
  await settled(page);
  await page.screenshot({ path: info.outputPath(`todos-${info.project.name}.png`), fullPage: true });
});

test("the to-do an ended goal left behind reads no 결정 필요 in its detail and has the checkbox", async ({ page }) => {
  await page.goto(`/app/#/items/${LEFT}`);
  const detail = page.getByTestId("screen-item");
  await expect(detail.locator(".head-check button.item-card-mark.is-checkbox")).toHaveCount(1, { timeout: 30_000 });
  await expect(detail).not.toContainText("결정 필요");
});

test("a rename this device may not make says so and offers no 다시 시도", async ({ page }, info) => {
  await page.goto(`/app/#/goals/${GOAL}`);
  await settled(page);
  await page.getByRole("button", { name: "저녁 모임 준비 이름 바꾸기" }).click();
  const field = page.getByRole("textbox", { name: "목표 이름" });
  await field.fill("송년 모임 준비");
  const answered = page.waitForResponse((response) => response.url().endsWith(`/api/lina/work/items/${GOAL}/title`));
  await field.press("Enter");
  const refusal = await answered;
  expect([refusal.status(), (await refusal.json()).error.code]).toEqual([403, "not_owner_device"]);
  await expect(page.getByRole("alert")).toHaveText("이 기기에서는 바꿀 수 없음");
  await expect(page.locator("body")).not.toContainText("다시 시도");
  await settled(page);
  await page.screenshot({ path: info.outputPath(`rename-refused-${info.project.name}.png`) });
});
