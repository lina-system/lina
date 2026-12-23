import { expect, test } from "@playwright/test";
import { gotoSynthetic, phoneViewport } from "./helpers";

// A phone reads a report down the page only: what is wider than the page moves inside its own box (lina#1840).
for (const colorScheme of ["light", "dark"] as const) {
  test(`a long report never moves sideways on a phone, and its wide table scrolls in its own box (${colorScheme})`, async ({ page }) => {
    test.skip(!phoneViewport(page), "a phone's width");
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/reports/rep_5e1f0a7c2b90", "&reports=demo");
    const report = page.getByTestId("report");
    await expect(report.locator(".report-image img")).toHaveCount(3);
    const table = report.locator(".report-table:has(th:nth-child(5))").first();
    await expect(table).toBeVisible();
    const moved = await table.evaluate((box) => { box.scrollLeft = box.scrollWidth; return box.scrollLeft; });
    expect(moved, "the wide table scrolls in its own box").toBeGreaterThan(0);
    const past = await page.evaluate(() => {
      const root = document.documentElement, body = document.querySelector("[data-testid=report]")!;
      return [root.scrollWidth - root.clientWidth, body.scrollWidth - body.clientWidth];
    });
    expect(past, "the page and the report are no wider than the phone").toEqual([0, 0]);
  });
}
