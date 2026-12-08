import { expect, test, type Locator } from "@playwright/test";

// lina-app#232, lina-app#213: white words on the accent measured 3.65:1 in dark (4.02:1 in light), and on the state red
// 3.41:1. The owner's bubble, a selected chip and a red mark are filled so their words reach 4.5:1, read here from the
// colours the browser draws, light and dark.
test.use({ serviceWorkers: "block" });

/** WCAG contrast of the element's own text colour on its own background colour, as the browser computed them. */
async function drawnContrast(target: Locator): Promise<number> {
  return target.evaluate((element) => {
    const channels = (value: string) => {
      const parts = (value.match(/[\d.]+/g) ?? []).map(Number);
      if (parts.length < 3 || (parts.length > 3 && parts[3] !== 1)) throw new Error(`not an opaque colour: ${value}`);
      return parts.slice(0, 3);
    };
    const luminance = (rgb: number[]) => {
      const [r, g, b] = rgb.map((channel) => {
        const c = channel / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const style = getComputedStyle(element);
    const [high, low] = [luminance(channels(style.color)), luminance(channels(style.backgroundColor))].sort((a, b) => b - a);
    return (high + 0.05) / (low + 0.05);
  });
}

for (const colorScheme of ["light", "dark"] as const) {
  test.describe(colorScheme, () => {
    test.use({ colorScheme });

    test("the owner's bubble reaches 4.5:1", async ({ page }) => {
      await page.goto("/app/?source=synthetic#/talk/ag-1");
      const bubble = page.getByTestId("talk-mine").first().locator(".talk-bubble");
      await bubble.waitFor();
      expect(await drawnContrast(bubble)).toBeGreaterThanOrEqual(4.5);
    });

    test("a selected chip reaches 4.5:1", async ({ page }) => {
      await page.goto("/app/?source=synthetic#/settings/rule-new");
      const chip = page.getByRole("button", { name: "M", exact: true });
      await chip.click();
      await expect(chip).toHaveAttribute("aria-pressed", "true");
      // Measured at rest: the pointer leaves the chip it pressed.
      await page.mouse.move(0, 0);
      await chip.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      expect(await drawnContrast(chip)).toBeGreaterThanOrEqual(4.5);
    });

    test("a selected chip under the pointer reaches 4.5:1", async ({ page }) => {
      await page.goto("/app/?source=synthetic#/settings/rule-new");
      const selected = page.getByRole("button", { name: "M", exact: true });
      const other = page.getByRole("button", { name: "S", exact: true });
      await selected.click();
      await expect(selected).toHaveAttribute("aria-pressed", "true");
      await expect(other).toHaveAttribute("aria-pressed", "false");
      await selected.hover();
      await selected.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      expect(await drawnContrast(selected)).toBeGreaterThanOrEqual(4.5);
      const canHover = await page.evaluate(() => matchMedia("(hover: hover)").matches);
      if (canHover) {
        const fill = await selected.evaluate((element) => getComputedStyle(element).backgroundColor);
        const rest = await other.evaluate((element) => getComputedStyle(element).backgroundColor);
        await other.hover();
        await other.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
        const hovered = await other.evaluate((element) => getComputedStyle(element).backgroundColor);
        expect(hovered).not.toBe(rest);
        expect(hovered).not.toBe(fill);
      }
    });

    // lina-app#213: white on the red fill.
    test("a rule's remove mark reaches 4.5:1", async ({ page }) => {
      await page.goto("/app/?source=synthetic#/settings");
      await page.getByTestId("rules-edit").click();
      const mark = page.locator(".settings-remove > span").first();
      await mark.waitFor();
      expect(await drawnContrast(mark)).toBeGreaterThanOrEqual(4.5);
    });
  });
}
