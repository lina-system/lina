import { expect, test, type Page } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

const read = (page: Page) =>
  page.evaluate(() => {
    const style = getComputedStyle(document.documentElement);
    const box = document.querySelector(".goal-group")!.getBoundingClientRect();
    return { accent: style.getPropertyValue("--accent").trim(), agent: style.getPropertyValue("--agent-0").trim(), bg: style.getPropertyValue("--bg-2").trim(), box: [box.x, box.y, box.width, box.height] };
  });

test("a tone changes the colour tokens and nothing else", async ({ page }) => {
  await page.goto("about:blank");
  await gotoSynthetic(page, "#/");
  await expect(page.locator(".goal-group").first()).toBeVisible();
  const plain = await read(page);
  await page.goto("about:blank");
  await gotoSynthetic(page, "#/", "&tone=0");
  await expect(page.locator(".goal-group").first()).toBeVisible();
  expect(await read(page)).toEqual(plain);
  for (const tone of ["1", "2"]) {
    await page.goto("about:blank");
    await gotoSynthetic(page, "#/", `&tone=${tone}`);
    await expect(page.locator(".goal-group").first()).toBeVisible();
    await expect(page.locator("html")).toHaveAttribute("data-tone", tone);
    const toned = await read(page);
    expect(toned.accent).not.toBe(plain.accent);
    expect(toned.agent).not.toBe(plain.agent);
    expect(toned.bg).not.toBe(plain.bg);
    expect(toned.box).toEqual(plain.box);
  }
});
