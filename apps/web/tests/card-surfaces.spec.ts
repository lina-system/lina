import { expect, test } from "@playwright/test";
import { gotoSynthetic, LIST_ROUTES, serveCore, withToken } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("raised lists share a tinted pane and a centered column with room inside each card", async ({ page }) => {
  for (const route of ["settings", "settings/agents", "nodes", "scenarios", "todos"]) {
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
    const column = route === "scenarios" ? 552 : 850;
    expect.soft(layout.width, route).toBe(Math.min(column, layout.available) - 32);
    expect.soft(layout.inset, route).toBe(route === "scenarios" ? "32px" : "16px");
    expect.soft(layout.ground, route).toMatch(/^rgb\((243, 246, 244|26, 31, 35)\)$/);
  }
});

test("a scenario screen fits its pane when an item opens beside it", async ({ page }) => {
  for (const width of [900, 1024, 1440]) for (const route of ["scenarios", "scenarios/one"]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, `#/${route}`, `&width=${width}`);
    const card = page.locator(".list-pane .scenario-empty");
    await expect(card).toBeVisible();
    await page.keyboard.press("Control+k");
    const search = page.getByTestId("search-palette");
    await search.getByRole("textbox").fill("릴리스 변경");
    await search.getByText("릴리스 변경 목록 정리", { exact: true }).first().click();
    await expect(page).toHaveURL(/#\/items\/k-101$/);
    await expect(page.locator(".detail-pane")).toBeVisible();
    const layout = await card.evaluate(el => {
      const pane = el.closest(".list-pane")!, p = pane.getBoundingClientRect(), c = el.getBoundingClientRect();
      return { overflow: pane.scrollWidth - pane.clientWidth, left: c.left - p.left, right: p.left + pane.clientLeft + pane.clientWidth - c.right };
    });
    expect.soft(layout, `${width} ${route}`).toEqual({ overflow: 0, left: 16, right: 16 });
  }
});

test("Me centres its columns on the tinted pane and every card fills its column", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  await expect.soft(page.locator(".person-more")).toBeVisible();
  const { ground, left, right, columns } = await page.locator(".me-screen").evaluate(el => {
    const pane = el.closest(".phone-main, .list-pane")!.getBoundingClientRect(), all = [...el.querySelectorAll(".me-column")];
    return { ground: getComputedStyle(el.parentElement!).backgroundColor, left: all[0].getBoundingClientRect().left - pane.left, right: pane.right - all.at(-1)!.getBoundingClientRect().right,
      columns: all.map(column => [column.getBoundingClientRect().width, ...[...column.querySelectorAll(".group-card")].map(card => card.getBoundingClientRect().width)]) };
  });
  expect(ground).toMatch(page.viewportSize()!.width > 900 ? /^rgb\((239, 244, 241|32, 37, 42)\)$/ : /^rgb\(243, 246, 244\)$/);
  expect(Math.abs(left - right)).toBeLessThanOrEqual(1);
  for (const [column, ...cards] of columns) expect(cards).toEqual([column, column]);
});

test("profile controls have equal heights and a shared trailing inset", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  const bounds = await page.locator(".me-screen .settings-row > *").evaluateAll(nodes => nodes.map(row => ({
    height: row.getBoundingClientRect().height,
    inset: row.getBoundingClientRect().right - row.lastElementChild!.getBoundingClientRect().right,
  })));
  expect(bounds).toEqual(Array(5).fill({ height: 65, inset: 0 }));
});

test("a long reason on the notification switch wraps clear of its name and leaves the switch in its row", async ({ page }) => {
  const refusal = "알림 설정을 저장할 수 없습니다. 이 설정은 소유자의 기기에서만 바꿀 수 있습니다. 기기 목록에서 이 기기가 등록되어 있는지 확인해야 합니다.";
  await serveCore(page, { routes: [...LIST_ROUTES, ["settings"]], onApi: async (route, url) => {
    if (url.pathname !== "/api/lina/settings" || route.request().method() !== "PATCH") return false;
    await route.fulfill({ status: 422, json: { error: { code: "invalid", message: refusal } } });
    return true;
  } });
  await withToken(page, "token", "/app/#/me");
  for (const place of ["me-quick", "profile-menu"]) {
    if (place === "profile-menu") await page.getByTestId("person").click();
    const at = page.getByTestId(place), toggle = at.getByTestId("notification-switch"), height = (await toggle.boundingBox())!.height;
    await toggle.click();
    await expect(at.getByText(refusal)).toBeVisible();
    const fits = await toggle.evaluate((row, was) => {
      const [name, knob] = [row.querySelector("span:not(.switch)")!, row.querySelector(".switch")!].map(el => el.getBoundingClientRect());
      const box = row.getBoundingClientRect(), text = document.createRange(), reason = row.nextElementSibling!.querySelector("small")!;
      text.selectNodeContents(reason);
      const word = text.getBoundingClientRect(), mark = row.querySelector(".icon")!.getBoundingClientRect(), me = !!row.closest(".settings-row");
      return { clear: word.top >= box.bottom && word.top >= name.bottom, inside: knob.right <= box.right && knob.bottom <= box.bottom && word.right <= box.right, row: box.height === was,
        start: Math.abs(word.left - (me ? name.left : mark.left)) <= 1 };
    }, height);
    expect.soft(fits, place).toEqual({ clear: true, inside: true, row: true, start: true });
  }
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
  const search = page.locator(".desk-search-form [type=submit]");
  const neutral = await search.evaluate(el => getComputedStyle(el).backgroundColor);
  const ink = await search.evaluate(el => getComputedStyle(el).color);
  await expect(toggle).toHaveCSS("background-color", neutral);
  await toggle.click();
  await expect(toggle).toHaveCSS("color", ink);
  await page.locator(".desk-filter select").first().selectOption({ index: 1 });
  await expect(toggle).not.toHaveCSS("color", ink);
  await toggle.click();
  await expect(toggle).toContainText("(1)");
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
  for (const [width, route] of [[390, "desk"], [768, "desk"], [1024, "desk/inbox/quote.pdf"], [1440, "desk/inbox/quote.pdf"]] as const) {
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

for (const width of [390, 1440]) test(`narrow Desk at ${width} has one sort line and two aligned file lines`, async ({ page }) => {
  await page.setViewportSize({ width, height: 844 });
  await gotoSynthetic(page, width === 390 ? "#/desk" : "#/desk/inbox/quote.pdf");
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
  if (width === 1440) {
    const filter = page.locator(".desk-filter-toggle"), download = page.locator(".desk-download").first();
    await expect.soft(download).toHaveCSS("border-radius", await filter.evaluate(el => getComputedStyle(el).borderRadius));
    expect.soft((await download.boundingBox())!.height).toBe((await filter.boundingBox())!.height);
  }
});

test("dark PDF previews use dark paper with light ink", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  await expect(page.locator(".desk-pdf canvas").first()).toHaveCSS("filter", /invert\(0\.9/);
});
