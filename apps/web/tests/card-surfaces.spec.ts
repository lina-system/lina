import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("raised lists share a tinted pane and a centered column with room inside each card", async ({ page }) => {
  for (const route of ["me", "settings", "settings/agents", "nodes", "scenarios", "todos"]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=prepared");
    const card = page.locator(route === "scenarios" ? ".scenario-catalog .empty" : ".group-card").last();
    await expect(card).toBeVisible();
    const layout = await card.evaluate(el => {
      const pane = el.closest(".phone-main, .list-pane, .detail-pane")!;
      const p = pane.getBoundingClientRect(), c = el.getBoundingClientRect();
      return { left: c.left - p.left, right: p.right - c.right, width: c.width, available: pane.clientWidth,
        inset: getComputedStyle(el).paddingLeft, ground: getComputedStyle(pane).backgroundColor };
    });
    expect.soft(Math.abs(layout.left - layout.right), route).toBeLessThanOrEqual(1);
    expect.soft(layout.width, route).toBe(Math.min(850, layout.available) - 32);
    expect.soft(layout.inset, route).toBe("16px");
    expect.soft(layout.ground, route).toMatch(/^rgb\((243, 246, 244|26, 31, 35)\)$/);
  }
});

test("the profile disclosure remains visible and the theme underline clears the card", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  await expect.soft(page.locator(".person-face .icon").last()).toBeVisible();
  const card = (await page.locator(".me-controls").boundingBox())!;
  const tab = (await page.locator(".profile-mode [aria-pressed=true]").boundingBox())!;
  expect(card.y + card.height - tab.y - tab.height).toBe(12);
});

test("profile controls have equal heights and a shared trailing inset", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  const bounds = await page.locator(".me-controls > *").evaluateAll(nodes => nodes.map(row => ({
    height: row.getBoundingClientRect().height,
    inset: row.getBoundingClientRect().right - row.lastElementChild!.getBoundingClientRect().right,
  })));
  expect(bounds).toEqual(Array(3).fill({ height: 68, inset: 0 }));
});

test("quick add placeholder and task titles share a text start", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const start = await page.locator(".quick-add-form input:not([type=date])").evaluate(el =>
    el.getBoundingClientRect().left + parseFloat(getComputedStyle(el).paddingLeft) + parseFloat(getComputedStyle(el).borderLeftWidth));
  const offsets = await page.locator(".todo-section .todo-line .title").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().left));
  expect(offsets.length).toBeGreaterThan(1);
  for (const x of offsets) expect.soft(Math.abs(x - start)).toBeLessThanOrEqual(1);
});

test("node labels align with values and the add action has its own surface", async ({ page }) => {
  await gotoSynthetic(page, "#/nodes");
  const positions = (selector: string) => page.locator(selector).evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().x));
  const headings = await positions(".node-head > span");
  expect(headings).toHaveLength(4);
  for (const row of await page.getByTestId("node-row").all()) {
    expect(await row.locator(".node-cells > span").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().x))).toEqual(headings);
  }
  await expect(page.getByTestId("node-join")).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
});

test("quick add, grouping and cards line up, with space for a wrapped goal", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const bar = (await page.locator(".quick-add-form").boundingBox())!;
  for (const selector of [".todo-head", ".todo-section h3", ".todo-section .rows"]) {
    const box = (await page.locator(selector).first().boundingBox())!;
    expect.soft([box.x, box.width]).toEqual([bar.x, bar.width]);
  }
  await expect(page.locator(".todo-line .lines").first()).toHaveCSS("row-gap", "8px");
});

test("Desk only accents filters with applied values", async ({ page }) => {
  await gotoSynthetic(page, "#/desk");
  const toggle = page.locator(".desk-filter-toggle");
  const phone = page.viewportSize()!.width < 900;
  // A phone's filter matches the search button beside it; a window's is a raised pill of its own.
  const rest = phone ? page.locator(".desk-search-form [type=submit]") : toggle;
  const neutral = await rest.evaluate(el => getComputedStyle(el).backgroundColor);
  const ink = await rest.evaluate(el => getComputedStyle(el).color);
  await expect(toggle).toHaveCSS("background-color", neutral);
  await toggle.click();
  await expect(toggle).toHaveCSS("color", ink);
  if (phone) await page.locator(".desk-filter select").first().selectOption({ index: 1 });
  else {
    await page.locator(".desk-filter").getByRole("combobox").first().click();
    await page.locator(".desk-filter").getByRole("option").nth(1).click();
  }
  await expect(toggle).not.toHaveCSS("color", ink);
  await toggle.click();
  await expect(toggle).toContainText(phone ? "(1)" : "1");
  await expect(toggle).not.toHaveCSS("background-color", neutral);
  await expect(toggle).toHaveCSS("background-color", await page.getByTestId("nav-desk").evaluate(el => {
    const probe = document.createElement("span");
    probe.style.backgroundColor = "var(--flat-select)";
    el.append(probe);
    const color = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return color;
  }));
});

test("recent file scrollers show whole cards before scrolling", async ({ page }) => {
  for (const [width, route] of [[390, "desk"], [768, "desk"], [1024, "desk"], [1440, "desk"]] as const) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, `#/${route}`);
    const items = page.locator(".desk-cards").first();
    await expect(items).toBeVisible();
    const right = await items.evaluate(el => {
      const end = el.getBoundingClientRect().right;
      return [...el.children].map(child => child.getBoundingClientRect()).filter(box => box.x < end).map(box => end - box.right);
    });
    expect.soft(Math.min(...right), String(width)).toBeCloseTo(0, 0);
  }
});

for (const width of [1024, 1440]) test(`an open file at ${width} leaves the Desk a column and fills the rest, its actions on one line and Close last`, async ({ page }) => {
  await page.setViewportSize({ width, height: 844 });
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  const box = async (selector: string) => (await page.locator(selector).first().boundingBox())!;
  await expect(page.locator(".desk-pdf canvas").first()).toBeVisible();
  await expect(page.locator(".desk-files [aria-current=page]")).toHaveText("quote.pdf");
  const column = await box(".list-pane"), file = await box(".desk-file-bar");
  expect.soft(column.width).toBe(340);
  expect.soft(file.x).toBeCloseTo(column.x + column.width, 0);
  expect.soft(file.x + file.width).toBeGreaterThan(width - 16);
  const actions = await page.locator(".desk-file-bar .file-actions > *").evaluateAll(nodes => nodes.map(el => el.getBoundingClientRect().toJSON()));
  const close = await box(".desk-file-bar .close-button");
  expect.soft(new Set(actions.map(each => each.y)).size).toBe(1);
  expect.soft(Math.max(...actions.map(each => each.right))).toBeLessThanOrEqual(close.x);
});

test("narrow Desk has one sort line and two aligned file lines", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/desk");
  await expect(page.locator(".desk-entry").first()).toBeVisible();
  await page.evaluate(() => document.fonts.ready);
  const boxes = (selector: string) => page.locator(selector).evaluateAll(nodes => nodes.map(el => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const ink = range.getBoundingClientRect();
    return { x: el.getBoundingClientRect().x, left: ink.left, right: ink.right, y: ink.y, height: ink.height };
  }));
  const keys = await boxes(".desk-columns button"), values = await boxes(".desk-entry > *");
  expect(keys).toHaveLength(5);
  for (const [index, key] of keys.entries()) {
    expect.soft(key.y).toBeCloseTo(keys[0].y, 0);
    if (index) expect.soft(key.left).toBeGreaterThan(keys[index - 1].right);
    expect.soft(key.height).toBeLessThan(24);
    expect.soft(values[index].y + values[index].height / 2 > values[0].y + values[0].height / 2 + 1).toBe([1, 3, 4].includes(index));
  }
  expect.soft(values[0].x).toBe(keys[0].x);
  expect.soft(values[1].x).toBe(keys[0].x);
  expect.soft(values[2].right).toBeCloseTo(values[3].right, 0);
  expect.soft(values[2].right).toBeCloseTo(keys[4].right, 0);
  const pin = (await page.locator(".desk-pin").first().boundingBox())!;
  expect.soft(pin.x + pin.width).toBeLessThanOrEqual(values[2].left);
  const gap = await page.locator(".desk-columns").evaluate(el =>
    el.nextElementSibling!.querySelector("h2")!.getBoundingClientRect().top - el.getBoundingClientRect().bottom);
  expect.soft(gap).toBeGreaterThanOrEqual(16);
  await expect.soft(page.getByTestId("view-row").first().locator("svg")).toBeVisible();
});

test("dark PDF previews use dark paper with light ink", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  await expect(page.locator(".desk-pdf canvas").first()).toHaveCSS("filter", /invert\(0\.9/);
});
