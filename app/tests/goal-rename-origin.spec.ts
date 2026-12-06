import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "@playwright/test";

// lina-app#505: a goal's 결정 shows who made each decision, and a rename the core refuses reads the app's line. It runs
// against a local core with the mock model, from a checkout of lina-system/lina, seeded with tests/goal-rename-origin.sql:
//   TMPDIR=<dir> scripts/mock-core.sh -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/goal-rename-origin.spec.ts --project=wide --project=phone --workers=1'
// The rename is a gated write: serve the core with --owner-agents and a --tailscale that names this browser an owner
// device, as tests/reopen-todo.spec.ts does.
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const GOAL = "50500000-0000-4000-8000-000000000505";
const dsn = `host=${store} user=lina dbname=lina`;
const sql = (command: string) => execFileSync("psql", ["-XAtq", "-v", "ON_ERROR_STOP=1", dsn, "-c", command], { encoding: "utf8" }).trim();

// Before each test: the rename test takes the goal away, and the next project reads it again.
test.beforeEach(async ({ page }) => {
  const seed = fileURLToPath(new URL("goal-rename-origin.sql", import.meta.url));
  if (sql(`SELECT count(*) FROM work.goals WHERE goal_id = '${GOAL}'`) === "0") execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", dsn, "-f", seed]);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
});

/** Every read has landed, the agent's letter among them, and nothing is still moving. */
async function settled(page: Page) {
  await expect(page.locator('[data-origin="agent"] .mark')).toHaveText(/^m$/i, { timeout: 30_000 });
  await expect(page.getByText("불러오는 중")).toHaveCount(0, { timeout: 30_000 });
  await page.waitForFunction(() => document.getAnimations().every((each) => each.playState !== "running" || each.effect?.getTiming().iterations === Infinity));
}

test("a goal's 결정 box reads one decision of each origin", async ({ page }, info) => {
  await page.goto(`/app/#/items/${GOAL}`);
  const box = page.getByTestId("item-decided");
  const rows = box.getByTestId("decision-row");
  await expect(rows.locator(".decision-text")).toHaveText(["모임은 금요일 저녁에 한다", "장소는 회사 근처에서 먼저 찾는다", "기본값 · 예산은 한 사람에 삼만 원으로 잡는다"], { timeout: 30_000 });
  expect(await rows.evaluateAll((all) => all.map((row) => [row.getAttribute("data-origin"), row.querySelector(".mark") !== null]))).toEqual([
    ["person", false],
    ["agent", true],
    ["default", false],
  ]);
  await expect(box).toBeInViewport({ ratio: 1 });
  await settled(page);
  await page.screenshot({ path: info.outputPath(`decided-${info.project.name}.png`) });
});

test("a refused rename reads the app's line, never the core's message", async ({ page }, info) => {
  await page.goto(`/app/#/goals/${GOAL}`);
  await settled(page);
  await page.getByRole("button", { name: "저녁 모임 준비 이름 바꾸기" }).click();
  const field = page.getByRole("textbox", { name: "목표 이름" });
  await field.fill("송년 모임 준비");
  // The goal leaves the store under the open field, so the core itself refuses the write.
  sql(`DELETE FROM work.todos WHERE goal_id = '${GOAL}'; DELETE FROM work.decisions WHERE goal_id = '${GOAL}'; DELETE FROM work.goals WHERE goal_id = '${GOAL}'`);
  const answered = page.waitForResponse((response) => response.url().endsWith(`/api/lina/work/items/${GOAL}/title`));
  await field.press("Enter");
  const refusal = await answered;
  expect([refusal.status(), (await refusal.json()).error]).toEqual([404, { code: "unknown_item", message: "no goal has this id" }]);
  await expect(page.getByRole("alert")).toHaveText("찾을 수 없는 목표");
  await expect(field).toHaveValue("송년 모임 준비");
  await expect(page.locator("body")).not.toContainText("no goal has this id");
  await settled(page);
  await page.screenshot({ path: info.outputPath(`rename-refused-${info.project.name}.png`) });
});
