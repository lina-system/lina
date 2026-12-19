import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

for (const width of [390, 768, 1440]) {
  test(`row labels share the page inset at ${width}`, async ({ page }, info) => {
    test.skip(info.project.name !== (width === 390 ? "phone" : "wide"));
    await page.setViewportSize({ width, height: 900 });
    for (const [route, selectors] of [
      ["me", [".person-face > .one-line", ".me-controls .profile-row > span:first-of-type", ".me-screen .row .title"]],
      ["settings", [".settings-head span", ".settings-index .row .title", ".settings-index .row .lines > .sub"]],
      ["scenarios", [".scenario-catalog .empty"]],
      ["desk", [".desk .section-head", ".desk-filter [role=radio]:first-child", ".desk-columns button:first-child", ".desk .view-list .desk-name", ".desk-tree > li > .desk-row .desk-name"]],
      ["feed", [".feed-tools button:first-child", ".feed-scroll .empty"]],
    ] as const) {
      await gotoSynthetic(page, `#/${route}`);
      const edge = (await page.locator(".phone-main, .list-pane").boundingBox())!.x + 16;
      for (const selector of selectors) {
        const labels = page.locator(selector);
        await expect(labels.first()).toBeVisible();
        const positions = await labels.evaluateAll(nodes => nodes.map(node => {
          const range = document.createRange();
          range.selectNodeContents(node);
          return range.getBoundingClientRect().left;
        }));
        expect.soft(positions.filter(x => Math.abs(x - edge) > 1), `${route} ${selector} expected x=${edge}`).toEqual([]);
      }
    }
  });
}

for (const width of [600, 768, 1440]) {
  test(`search fills the window and leaves the rail usable at ${width}`, async ({ page }, info) => {
    test.skip(info.project.name !== "wide");
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/desk");
    const search = page.getByTestId("search-palette");
    for (const shortcut of [null, "Control+k", "Meta+k"]) {
      if (shortcut) await page.keyboard.press(shortcut);
      else await page.getByTestId("chat-search").click();
      await expect(search.getByRole("textbox")).toBeFocused();
      expect(await search.boundingBox()).toEqual({ x: 72, y: 10, width: width - 82, height: 880 });
      await page.getByTestId("nav-desk").click({ trial: true });
      if (shortcut) await page.keyboard.press("Escape");
      else await page.getByTestId("search-close").click();
      await expect(search).toHaveCount(0);
      await expect(page).toHaveURL(/#\/desk$/);
    }
  });
}

test("Settings and Nodes retain Me’s visible rail indicator and Desk has the same destinations", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/me");
  const rail = page.getByTestId("rail");
  for (const [route, tab] of [["me", "settings"], ["settings", "settings"], ["nodes", "settings"], ["settings/device", "settings"], ["desk", "desk"]]) {
    await gotoSynthetic(page, `#/${route}`);
    await expect(page.getByTestId("toggle-goals")).toHaveAttribute("aria-expanded", "false");
    await expect(rail.getByRole("button")).toHaveCount(4);
    const selected = rail.locator("[aria-current=page]");
    await expect(selected).toHaveAttribute("data-testid", `nav-${tab}`);
    // The pale tint alone blends into the rail behind the avatar.
    expect.soft(await selected.evaluate(el => getComputedStyle(el, "::before").backgroundColor), route).not.toBe("rgba(0, 0, 0, 0)");
  }
  await page.getByTestId("toggle-goals").click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await expect(page.getByTestId("toggle-goals")).toHaveAttribute("aria-expanded", "true");
});

test("Desk filter and task grouping use the Feed switch and keep keyboard selection", async ({ page }) => {
  for (const [route, selector] of [["desk", ".desk-filter"], ["todos", ".todo-head"]]) {
    await gotoSynthetic(page, `#/${route}`, "&todos=prepared");
    const tabs = page.locator(selector).locator(".underline-tabs").getByRole("radio");
    await expect(tabs).toHaveCount(2);
    await expect(tabs.first()).toHaveAttribute("aria-checked", "true");
    await tabs.first().press("ArrowRight");
    await expect(tabs.last()).toBeFocused();
    await expect(tabs.last()).toHaveAttribute("aria-checked", "true");
    if (route === "desk") await expect(page.locator(".desk-filter select")).toHaveCount(2);
    else await expect(page.getByTestId("todo-group-today")).toHaveCount(0);
    await tabs.first().click();
    if (route === "desk") await expect(page.locator(".desk-filter select")).toHaveCount(0);
    else await expect(page.getByTestId("todo-group-today")).toBeVisible();
  }
});

test("Scenarios returns to Me from a desktop direct link", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/scenarios");
  await page.getByTestId("back").click();
  await expect(page.getByTestId("screen-me")).toBeVisible();
});
