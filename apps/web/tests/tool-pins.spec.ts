import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test("a pinned tool opens from the menu after a reload and is found by part of its name (lina#2503)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  const wide = info.project.name === "wide", star = page.getByRole("button", { name: "Review queue 핀 고정", exact: true });
  await gotoSynthetic(page, "#/desk");
  if (wide) await star.press("Space");
  else await star.tap();
  await expect(star).toHaveAttribute("aria-pressed", "true");
  await page.reload();
  await expect(star).toHaveAttribute("aria-pressed", "true");
  if (wide) {
    await page.getByTestId("pinned-tools").focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("menuitem", { name: "Review queue" })).toBeFocused();
    await page.keyboard.press("Enter");
  } else {
    await gotoSynthetic(page, "#/me");
    await page.getByTestId("me-tools").getByRole("link", { name: "Review queue" }).click();
  }
  await expect(page).toHaveURL(/#\/views\/view_7c2e91a04b6d$/);
  await gotoSynthetic(page, "#/talk");
  await page.getByTestId("chat-search").click();
  await page.getByRole("textbox", { name: "검색" }).fill("queue");
  await page.locator('[data-testid="search-row"][data-kind="tool"]').click();
  await expect(page).toHaveURL(/#\/views\/view_7c2e91a04b6d$/);
  await page.goBack();
  await expect(page.getByRole("textbox", { name: "검색" })).toHaveValue("queue");
});
