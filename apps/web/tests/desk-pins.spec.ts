import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test("a file is pinned, opened from its card, kept over a reload and unpinned (lina#1578)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  await gotoSynthetic(page, "#/desk");
  const pin = page.getByRole("button", { name: "quote.pdf 핀 고정", exact: true }), cards = page.getByRole("region", { name: "핀 고정", exact: true });
  await expect(pin).toHaveAttribute("aria-pressed", "false");
  await expect(cards).toHaveCount(0);
  await pin.click();
  await expect(pin).toHaveAttribute("aria-pressed", "true");
  await expect(cards.getByRole("button")).toHaveCount(1);
  await page.screenshot({ path: info.outputPath("pinned.png") });
  await cards.getByRole("button").click();
  await expect(page).toHaveURL(/#\/desk\/inbox\/quote\.pdf$/);
  await page.goBack();
  await expect(cards.getByRole("button")).toHaveCount(1);
  await page.reload();
  await expect(pin).toHaveAttribute("aria-pressed", "true");
  await expect(cards.getByRole("button")).toHaveCount(1);
  await pin.click();
  await expect(cards).toHaveCount(0);
  await page.reload();
  await expect(pin).toHaveAttribute("aria-pressed", "false");
  await expect(cards).toHaveCount(0);
});
