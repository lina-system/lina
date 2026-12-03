import { expect, test } from "@playwright/test";

// #/running is the to-do list (lina-app#349).
const APP = "/app/?source=synthetic&todos=many#/running";

test.use({ viewport: { width: 390, height: 844 } });

test("#/running shows the to-do list", async ({ page }) => {
  await page.goto(APP);
  await expect(page.getByTestId("screen-todos")).toBeVisible();
  await expect(page.getByTestId("screen-running")).toHaveCount(0);
});
