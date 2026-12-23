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

test("the pinned tools stay inside a short window", async ({ page }, info) => {
  test.skip(info.project.name !== "wide");
  await page.addInitScript(() => localStorage.setItem("lina-app:tool-pins", JSON.stringify(["view_7c2e91a04b6d", "view_3f9a1c20b7de"])));
  await page.setViewportSize({ width: 1024, height: 385 });
  await gotoSynthetic(page, "#/desk");
  await page.getByTestId("pinned-tools").click();
  const menu = page.getByRole("menu", { name: "핀 고정" }), last = menu.getByRole("menuitem").last();
  await expect(menu.getByRole("menuitem")).toHaveCount(2);
  await page.keyboard.press("End");
  await expect(last).toBeFocused();
  const [box, item] = [(await menu.boundingBox())!, (await last.boundingBox())!];
  expect(box.y + box.height).toBeLessThanOrEqual(385);
  expect(item.y + item.height).toBeLessThanOrEqual(box.y + box.height);
});
