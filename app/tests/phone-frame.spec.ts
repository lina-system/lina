import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test.skip(({ viewport }) => viewport?.width !== 390, "floating phone bar");
test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("pushed screens put one title beside Back and keep frame targets tappable", async ({ page }) => {
  await gotoSynthetic(page, "#/desk");
  const pin = page.locator(".desk-pin").first();
  await expect(pin).toBeVisible();
  expect.soft(await pin.evaluate(el => Math.min(el.clientHeight, el.clientWidth))).toBeGreaterThanOrEqual(44);
  for (const route of ["desk/inbox/quote.pdf", "settings", "settings/alerts", "nodes", "scenarios", "todos", "talk/ag-1/me"]) {
    await gotoSynthetic(page, `#/${route}`);
    const head = page.locator(".navbar:visible").first();
    await expect(head.getByRole("heading"), route).toHaveCount(1);
    expect.soft(await head.evaluate(el => {
      const title = el.querySelector("h1,h2"), button = el.querySelector("button");
      return title && button && title.getBoundingClientRect().left >= button.getBoundingClientRect().right
        && title.clientHeight <= parseFloat(getComputedStyle(title).lineHeight)
        && Math.min(button.clientHeight, button.clientWidth) >= 44;
    }), route).toBe(true);
  }
});

test("the four tabs and pushed screens share the page surface", async ({ page }) => {
  for (const [route, content] of [
    ["", ".goal-list"], ["feed", ".feed-list"], ["feed?view=articles", ".feed-list"],
    ["desk", ".desk"], ["me", ".me-screen"], ["todos", ".todos"], ["settings", ".settings-index"],
    ["settings/alerts", ".settings-page"], ["nodes", ".nodes"], ["scenarios", ".scenario-catalog"],
    ["me?page=profile", ".phone-page-body"], ["me?page=notices", ".phone-page-body"], ["nodes?page=join", ".node-form"],
    ["talk/ag-1/automations", ".side-body"], ["talk/ag-1/settings", ".side-body"], ["talk/ag-1/notebook", ".side-body"],
    ["desk/inbox/quote.pdf", ".desk-file"], ["talk/ag-1", ".agent-talk"], ["talk/ag-1/me", ".side-body"],
    ["threads/ag-1/G1", ".agent-talk"], ["items/T2", ".detail"],
  ]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo");
    const screen = page.locator(content).first();
    await expect(screen).toBeVisible();
    const colors = await screen.evaluate(el => {
      const frame = el.closest(".phone-page, .stack")!;
      const surface = (element: Element) => getComputedStyle(element).backgroundColor;
      return [surface(frame), surface(frame.querySelector("header")!), surface(el.parentElement!), surface(el)]
        .filter(color => color !== "rgba(0, 0, 0, 0)");
    });
    expect.soft([...new Set(colors)], route).toEqual([await page.locator("body").evaluate(el => getComputedStyle(el).backgroundColor)]);
  }
});

test("the last row clears the full phone bar at scroll end, including the safe area", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 420 });
  for (const [route, rows] of [["", ".goal-group"], ["desk", ".desk-tree .desk-row"], ["settings", ".settings-index .row"], ["todos", ".todos .list-section"]]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=many&finished=many");
    await page.addStyleTag({ content: ":root { --safe-bottom: 34px }" });
    const last = page.locator(rows).last();
    await expect(last).toBeVisible();
    const bar = (await page.getByTestId("tab-bar").boundingBox())!;
    const padding = await page.locator(".phone-main").evaluate(el => {
      el.scrollTop = el.scrollHeight;
      return parseFloat(getComputedStyle(el).paddingBottom);
    });
    expect.soft(await last.evaluate(el => el.getBoundingClientRect().bottom), route).toBeLessThanOrEqual(bar.y);
    expect.soft(padding, route).toBe(bar.height + 34 + 16);
  }
});

test("controls, first rows and section headings keep the same gaps across screens", async ({ page }) => {
  async function gap(before: string, after: string, px: number) {
    const top = await page.locator(before).first().evaluate(el => el.getBoundingClientRect().bottom);
    const bottom = await page.locator(after).first().evaluate(el => el.getBoundingClientRect().top);
    expect.soft(bottom - top, `${before} to ${after}`).toBe(px);
  }
  await gotoSynthetic(page, "#/", "&chats=demo");
  await gap(".navbar", ".goal-filters button", 12);
  await gap(".goal-filters button", ".home-todos", 12);
  await gap(".goal-agent-title", ".talk-preview-line", 4);
  await gap(".goal-agent", ".goal-branch", 4);
  await gotoSynthetic(page, "#/me");
  await gap(".navbar", ".person-face", 12);
  await gap(".person-face", ".me-controls", 12);
  await gap(".me-controls", ".settings-group", 12);
  await gotoSynthetic(page, "#/me?page=profile");
  await gap(".phone-page .navbar", ".profile-top", 12);
  await gotoSynthetic(page, "#/talk/ag-1/automations");
  await gap(".phone-page .navbar", ".agent-work .rows", 12);
  await gotoSynthetic(page, "#/desk");
  await gap(".navbar", ".desk-search input", 12);
  await gap(".desk-search input", ".desk-recent h2", 20);
  await gap(".desk-recent h2", ".desk-cards > *", 8);
  await gap(".desk-filter", ".desk-columns", 12);
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  await expect(page.locator(".file-actions a")).toBeVisible();
  await gap(".file-actions", ".desk-preview", 12);
  await gotoSynthetic(page, "#/settings");
  await gap(".settings-warnings", ".settings-head", 20);
  await gap(".settings-head", ".settings-group .rows", 8);
  await gotoSynthetic(page, "#/todos");
  await gap(".navbar", ".quick-add-form", 12);
  await gap(".quick-add-form", ".todo-head", 20);
  await gap(".todo-section h3", ".todo-row", 8);
  const starts: number[] = [];
  for (const view of ["timeline", "articles"]) {
    await gotoSynthetic(page, `#/feed?view=${view}`);
    await gap(".navbar", ".feed-tools button", 12);
    await gap(".feed-tools", ".feed-scroll .empty", 12);
    starts.push(await page.locator(".feed-scroll .empty").evaluate(el => el.getBoundingClientRect().left));
    const tabs = page.locator(".underline-tabs");
    expect.soft(await tabs.evaluate(el => el.getBoundingClientRect().bottom - parseFloat(getComputedStyle(el).borderBottomWidth)
      - el.querySelector("button")!.getBoundingClientRect().bottom)).toBe(12);
  }
  await gotoSynthetic(page, "#/scenarios");
  await gap(".navbar", ".scenario-catalog .empty", 12);
  starts.push(await page.locator(".scenario-catalog .empty").evaluate(el => el.getBoundingClientRect().left));
  expect(starts).toEqual([16, 16, 16]);
});
