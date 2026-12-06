import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

// lina-app#383: a stuck goal's card shows the agent's line after the stuck word, or the stuck word alone, never the
// core's English. It runs against a local core with the mock model, from a checkout of lina-system/lina, seeded with
// tests/stuck-card.sql through the store's socket folder under TMPDIR:
//   TMPDIR=<dir> scripts/mock-core.sh <app>/tests/stuck-card.mock.json -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/stuck-card.spec.ts --workers=1'
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

test.beforeAll(() => {
  const seed = fileURLToPath(new URL("stuck-card.sql", import.meta.url));
  const dsn = `host=${store} user=lina dbname=lina`;
  const seeded = execFileSync("psql", ["-XAtq", dsn, "-c", "SELECT count(*) FROM work.goals WHERE agent = 'mock'"], { encoding: "utf8" }).trim();
  if (seeded === "0") execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", dsn, "-f", seed]);
});

test("a stuck goal's row reads the agent's line after the stuck word, or the stuck word alone", async ({ page }, info) => {
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  await page.goto("/app/#/todos");
  const status = (title: string) => page.getByTestId("goal-row").filter({ hasText: title }).locator(".goal-status");
  await expect(status("가계부 자동 정리")).toHaveText("문제 생김 · 은행 파일이 안 열려 다른 내보내기를 찾고 있어요.", { timeout: 30_000 });
  await expect(status("이름 짓기")).toHaveText("문제 생김", { timeout: 30_000 });
  await expect(page.getByTestId("screen-todos")).not.toContainText(/plan|decide what is next|person:/);
  await page.screenshot({ path: info.outputPath(`stuck-card-${info.project.name}.png`) });
});
