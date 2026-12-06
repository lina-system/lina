import { expect, test, type Page } from "@playwright/test";

// lina-app#398: a to-do the person ended opens again from 완료 and stands among the open to-dos, before and after a
// reload. It runs against a local core with the mock model, from a checkout of lina-system/lina:
//   scripts/mock-core.sh -- npm --prefix <app> exec -- playwright test tests/reopen-todo.spec.ts --project=wide --project=phone --workers=1
// The reopen is a gated write: serve the core with --owner-login, --owner-devices and a --tailscale that names this
// browser one of those devices, as the core's own tests do. The mock agent keeps the to-do (@mock). LINA_SHOTS (a
// folder) keeps the screenshots.
const token = process.env.LINA_APP_TOKEN;
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

const open = (page: Page, title: string) => page.getByTestId("todo-row").filter({ hasText: title });
const finished = (page: Page, title: string) => page.getByTestId("finished-row").filter({ hasText: title });

async function openFinished(page: Page) {
  const toggle = page.getByTestId("todo-finished-toggle");
  if ((await toggle.count()) && (await toggle.getAttribute("aria-expanded")) !== "true") await toggle.click();
}

async function shot(page: Page, name: string) {
  const file = `reopen-todo-${name}-${page.viewportSize()?.width}.png`;
  if (process.env.LINA_SHOTS) await page.screenshot({ path: `${process.env.LINA_SHOTS}/${file}` });
}

test("a to-do the person ended opens again from 완료, before and after a reload", async ({ page }, info) => {
  test.setTimeout(120_000);
  const title = `${info.project.name} 우표 사기`;
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  await page.goto("/app/#/todos");

  await page.getByTestId("todo-quick-add").getByRole("textbox", { name: "할 일", exact: true }).fill(`@mock ${title}`);
  await page.getByTestId("todo-quick-add").getByRole("button", { name: "저장" }).click();
  await open(page, title).getByRole("button", { name: /완료로 표시$/ }).click();
  await expect(open(page, title)).toHaveCount(0, { timeout: 30_000 });

  await page.reload();
  await openFinished(page);
  await expect(finished(page, title)).toBeVisible({ timeout: 30_000 });
  await shot(page, "before");

  await finished(page, title).getByRole("button", { name: /다시 열기$/ }).click();
  await expect(open(page, title)).toBeVisible({ timeout: 30_000 });
  await expect(finished(page, title)).toHaveCount(0);

  await page.reload();
  await expect(open(page, title)).toBeVisible({ timeout: 30_000 });
  await openFinished(page);
  await expect(finished(page, title)).toHaveCount(0);
  await open(page, title).scrollIntoViewIfNeeded();
  await shot(page, "after");
});
