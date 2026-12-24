import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("the rail's Home icon stays on axis with no badge in either selection state", async ({ page }) => {
  for (const width of [768, 1024, 1440]) {
    await page.setViewportSize({ width, height: width === 1024 ? 768 : 900 });
    for (const look of ["", "&look=rail-b"]) {
      await gotoSynthetic(page, "#/", `&chats=demo&todos=prepared${look}`);
      const home = page.getByTestId("nav-home");
      for (const active of [true, false]) {
        if (!active) await page.getByTestId("nav-feed").click();
        await expect(page.getByTestId(active ? "nav-home" : "nav-feed")).toHaveAttribute("aria-current", "page");
        const geometry = await home.evaluate(el => {
          const icon = el.querySelector("svg")!;
          const center = (node: Element) => {
            const box = node.getBoundingClientRect();
            return box.left + box.width / 2;
          };
          return {
            aligned: Math.abs(center(icon) - center(el.nextElementSibling!.querySelector("svg")!)) <= 0.5,
            badges: el.querySelectorAll("small").length,
          };
        });
        expect.soft(geometry, `${width} ${look} active=${active}`).toEqual({ aligned: true, badges: 0 });
      }
    }
  }
});

test("the first date label starts one list gap below the feed switch", async ({ page }) => {
  for (const width of [390, 768]) {
    await page.setViewportSize({ width, height: 844 });
    await gotoSynthetic(page, "#/feed?view=articles");
    const day = page.locator(".feed-day").first();
    await expect(day).toBeVisible();
    const gap = await day.evaluate(async el => {
      await document.fonts.ready;
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect().top - document.querySelector(".feed-tools")!.getBoundingClientRect().bottom;
    });
    expect.soft(Math.abs(gap - 12), `${width}px first date gap ${gap}`).toBeLessThanOrEqual(1);
  }
});
