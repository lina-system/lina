import { expect, test } from "@playwright/test";
import { phoneViewport } from "./helpers";

/**
 * The work-only dist (`npm run build:work`, then `LINA_WORK_ONLY=1 npx playwright test tests/work-only.spec.ts`).
 * Default capture still serves `dist/` and skips this file.
 */
test.skip(process.env.LINA_WORK_ONLY !== "1", "work-only dist");

const APP = "/app/?source=synthetic";

test("work-only home has no talk, status or agent-ops, and a hidden address opens home", async ({ page }) => {
  await page.goto(`${APP}#/`);
  await expect(page.locator("[data-lina-mode=work]")).toBeVisible();
  await expect(page.getByTestId("tabs")).toHaveCount(0);
  await expect(page.getByTestId("tab-talk")).toHaveCount(0);
  await expect(page.getByTestId("tab-status")).toHaveCount(0);
  await expect(page.getByTestId("screen-todos")).toBeVisible();

  // On a phone the lists live in the header 메뉴 page (chrome-qa9); wide keeps the sidebar on screen.
  const phone = phoneViewport(page);
  if (phone) await page.getByRole("button", { name: "메뉴" }).click();
  const nav = phone ? page.getByRole("region", { name: "메뉴" }) : page.getByTestId("sidebar");
  await expect(nav.getByTestId("nav-settings")).toHaveCount(0);
  await expect(page.getByTestId("dnd-toggle")).toHaveCount(0);
  await expect(nav.locator("[data-testid^=nav-agent-]")).toHaveCount(0);
  await expect(nav.locator("[data-testid^=nav-talk-]")).toHaveCount(0);
  await expect(nav.getByTestId("nav-todos")).toBeVisible();

  if (phone) {
    await expect(nav).toHaveAttribute("data-frame", "page");
    await page.goBack();
    await expect(nav).toHaveCount(0);
    await page.getByTestId("bell").click();
    await expect(page.getByTestId("notices")).toHaveAttribute("data-frame", "page");
    await page.getByTestId("close-notices").click();
    await expect(page.getByTestId("notices")).toHaveCount(0);
  }
  await page.goto(`${APP}#/talk`);
  await expect(page.locator("[data-lina-mode=work]")).toBeVisible();
  await expect(page.getByTestId("screen-todos")).toBeVisible();
  expect(new URL(page.url()).hash).toBe("#/");
});

test("work-only item detail keeps 맡은 에이전트, with no talk or runs", async ({ page }) => {
  await page.goto(`${APP}#/items/T3`);
  await expect(page.getByTestId("screen-item")).toBeVisible();
  await expect(page.getByTestId("talk")).toHaveCount(0);
  await expect(page.getByRole("list", { name: "실행" })).toHaveCount(0);
  await expect(page.getByTestId("assigned-bot")).toHaveText(/^맡은 에이전트/);
});

// lina-app#430: the recommended choice is first and filled, with no word.
test("work-only to-do's recommended choice is first and filled, with no word", async ({ page }) => {
  await page.goto(`${APP}#/items/T2`);
  const choices = page.getByTestId("decision-answer").locator(".choice");
  await expect(choices).toHaveText(["금요일 오후", "월요일 오전"]);
  await expect(choices.nth(0)).toHaveClass(/is-filled/);
  const fill = (index: number) => choices.nth(index).evaluate((node) => [getComputedStyle(node).backgroundColor, getComputedStyle(node).color].join(" "));
  expect(await fill(0)).toBe("rgb(19, 104, 89) rgb(255, 255, 255)");
  expect(await fill(1)).not.toBe(await fill(0));
  await expect(page.getByTestId("screen-item")).not.toContainText("추천");
});
