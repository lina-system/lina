import { expect, test } from "@playwright/test";
import { stripTop } from "./strip";

// lina-app#142: a row brought into view (a tap, a focus move, a find) stops above the bottom bar on a phone, never
// under it.
test("on a phone the bottom bar never covers the last row of #/todos brought into view", async ({ page }, info) => {
  test.skip(info.project.name !== "phone", "phone layout only");
  await page.setViewportSize({ width: 390, height: 480 });
  await page.goto("/app/?source=synthetic&todos=many#/todos");
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  const fold = page.getByRole("button", { name: /^내 할 일/ });
  if (await fold.count()) await fold.first().click();
  const last = page.locator(".phone-main [data-testid=todo-row], .phone-main [data-testid=goal-row]").last();
  for (const bring of [() => last.evaluate((row) => row.scrollIntoView({ block: "end" })), () => page.locator(".phone-main").evaluate((main) => (main.scrollTop = main.scrollHeight))]) {
    await bring();
    const row = (await last.boundingBox())!;
    const bar = await stripTop(page);
    expect(row.y + row.height, `the last row ends at ${row.y + row.height}, the strip starts at ${bar}`).toBeLessThanOrEqual(bar);
  }
});
