import { expect, test, type Page } from "@playwright/test";
import { APP, findClippedText, gotoSynthetic, settledAnimations } from "./helpers";

const CHAT = "대화에 쓰던 글", GOAL = "목표에 쓰던 글", PICTURE = "web/public/icons/icon-512.png";
const go = (page: Page, hash: string) => page.evaluate((next) => { location.hash = next; }, hash);
const field = (page: Page) => page.locator(".talk-form textarea");
const language = (page: Page, name: string) => page.getByTestId("settings-language").getByRole("radio", { name, exact: true });
const choose = (page: Page, name: string) => Promise.all([page.waitForEvent("load"), language(page, name).click()]);

async function writeDrafts(page: Page) {
  await go(page, "#/threads/ag-1/G1");
  await field(page).fill(GOAL);
  await go(page, "#/talk/ag-1");
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await field(page).fill(CHAT);
  await page.locator('input[type="file"]').first().setInputFiles(PICTURE);
  await expect(page.locator(".agent-talk-form img")).toHaveCount(1);
  await go(page, "#/settings/language");
}

test("a new language keeps every unsent draft, holds after a reload, and can be taken back", async ({ page }) => {
  await gotoSynthetic(page);
  await writeDrafts(page);
  await expect(language(page, "한국어")).toBeChecked();
  for (const [name, code, title, send] of [["English", "en", "Language", "Message"], ["한국어", "ko", "언어", "메시지"]] as const) {
    await choose(page, name);
    await expect(page.locator("html")).toHaveAttribute("lang", code);
    await expect(language(page, name)).toBeChecked();
    await expect(page.getByRole("heading", { name: title, exact: true }).first()).toBeVisible();
    await go(page, "#/talk/ag-1");
    await expect(page.getByRole("textbox", { name: send, exact: true })).toHaveValue(CHAT);
    await expect(page.locator(".agent-talk-form img")).toHaveCount(1);
    await go(page, "#/threads/ag-1/G1");
    await expect(field(page)).toHaveValue(GOAL);
    await go(page, "#/settings/language");
  }
});

test("a store that fails keeps the language and what was typed", async ({ page }) => {
  await gotoSynthetic(page);
  await writeDrafts(page);
  await page.evaluate(() => { IDBObjectStore.prototype.put = () => { throw new DOMException("full", "QuotaExceededError"); }; });
  await language(page, "English").click();
  await expect(page.getByTestId("settings-language")).toContainText("쓰던 글을 보관하지 못함");
  await expect(language(page, "한국어")).toBeChecked();
  expect(await page.evaluate(() => localStorage.getItem("lina-app:language"))).toBeNull();
  await go(page, "#/talk/ag-1");
  await expect(field(page)).toHaveValue(CHAT);
});

test.describe("in English", () => {
  test.use({ locale: "en-US" });
  // A name may end in an ellipsis; what the app itself says may not.
  const CONTENT = ".one-line, .talk-bubble, [data-testid=row] .title";
  const PAGES = ["", ...["alerts", "agents", "agent/ag-1", "language", "accounts", "usage", "connections", "devices", "history", "advanced", "default-runner", "runner/codex", "runner/codex/effort"].map((page) => `/${page}`)];

  test("the browser's language decides until one is chosen, and the search finds a setting in it", async ({ page }) => {
    await gotoSynthetic(page, "#/settings");
    await expect(page.locator("html")).toHaveAttribute("lang", "en");
    for (const query of ["notifications", "알람"]) {
      await page.getByRole("searchbox", { name: "Search settings" }).fill(query);
      await expect(page.getByTestId("settings-result").first()).toContainText("Notifications");
    }
  });

  test("the profile menu names its way out in English word order", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await gotoSynthetic(page, "#/me");
    await page.getByTestId("person").click();
    await expect(page.getByTestId("profile-close")).toHaveAccessibleName("Close Profile");
  });

  test("the notice about a device that may not write keeps clear of a phone's edges", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.addInitScript(() => sessionStorage.setItem("lina-app:entered", "1"));
    await gotoSynthetic(page, "#/", "&settings=readonly");
    const box = (await page.getByTestId("device-limits").boundingBox())!;
    expect(box.x).toBeGreaterThanOrEqual(8);
    expect(box.x + box.width).toBeLessThanOrEqual(382);
  });

  test("a goal's tabs and an agent's name fit the narrowest wide window", async ({ page }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await gotoSynthetic(page, "#/goals/G5");
    const tabs = page.locator(".goal-detail-tabs");
    await expect(tabs.getByRole("tab")).toHaveCount(5);
    expect(await tabs.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);
    const cut = await page.locator(".goal-agent-name").evaluateAll((names) => names.filter((el) => el.scrollWidth > el.clientWidth + 1).map((el) => el.textContent));
    expect(cut).toEqual([]);
  });

  for (const width of [1440, 1024, 390]) {
    test(`no settings label is cut at ${width}`, async ({ page }) => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      for (const each of PAGES) {
        await page.goto("about:blank");
        await page.goto(`${APP}#/settings${each}`);
        await expect(page.locator(each ? ".settings-page :is(.rows, .push-row, form, .settings-facts, .settings-stats)" : "[data-testid=screen-settings]").first()).toBeVisible();
        await settledAnimations(page);
        const cut = await Promise.all((await page.locator(".settings-side, .settings").all()).map((part) => findClippedText(part, CONTENT)));
        expect([each, cut.flat(), await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)]).toEqual([each, [], 0]);
      }
    });
  }
});
