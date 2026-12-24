import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("raised lists share a tinted pane and a centered column with room inside each card", async ({ page }) => {
  for (const route of ["me", "settings", "settings/agents", "nodes", "scenarios", "todos"]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=prepared");
    const card = page.locator(route === "scenarios" ? ".scenario-catalog .empty" : ".group-card").last();
    await expect(card).toBeVisible();
    const layout = await card.evaluate(list => {
      // Beside the menu a list under a title of its own lies flat in the titled card, which is then the raised surface.
      const el = list.closest(".settings-body .is-titled") ?? list;
      // Beside the settings menu a short list is a centered column and any other page starts at the left, 24px in.
      const page = el.closest(".settings-body > .settings"), painted = el.closest(".phone-main, .list-pane, .detail-pane")!, pane = page?.parentElement ?? painted;
      const p = pane.getBoundingClientRect(), c = (el.closest(".settings-columns") ?? el).getBoundingClientRect();
      const short = page?.matches(".settings-index, [data-page=agents]");
      return { widest: page ? (short ? 568 : 1064) : 850, gutter: page ? 24 : 16, centered: !page || !!short, left: c.left - p.left, right: p.right - c.right, width: c.width, available: pane.clientWidth,
        inset: getComputedStyle(el).paddingLeft, ground: getComputedStyle(painted).backgroundColor };
    });
    if (layout.centered) expect.soft(Math.abs(layout.left - layout.right), route).toBeLessThanOrEqual(1);
    else expect.soft(layout.left, route).toBe(layout.gutter);
    expect.soft(layout.width, route).toBe(Math.min(route === "scenarios" ? 552 : layout.widest, layout.available) - 2 * layout.gutter);
    expect.soft(layout.inset, route).toBe(route === "scenarios" ? "32px" : layout.gutter === 24 ? "20px" : "16px");
    expect.soft(layout.ground, route).toMatch(layout.gutter === 24 ? /^rgb\((238, 241, 250|30, 32, 41)\)$/ : /^rgb\((244, 246, 252|26, 28, 36)\)$/);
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
  expect(bounds).toEqual(Array(2).fill({ height: 68, inset: 0 }));
});

test("quick add placeholder and task titles share a text start", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const start = await page.locator(".quick-add-form input:not([type=date])").evaluate(el =>
    el.getBoundingClientRect().left + parseFloat(getComputedStyle(el).paddingLeft) + parseFloat(getComputedStyle(el).borderLeftWidth));
  const offsets = await page.locator(".todo-section .todo-line .title").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().left));
  expect(offsets.length).toBeGreaterThan(1);
  for (const x of offsets) expect.soft(Math.abs(x - start)).toBeLessThanOrEqual(1);
});

test("node states end on one line and the add action has its own surface", async ({ page }) => {
  await gotoSynthetic(page, "#/nodes");
  const ends = await page.getByTestId("node-row").locator(".settings-pill, button").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().right));
  expect(ends).toHaveLength(2);
  expect(ends).toEqual(Array(2).fill(ends[0]));
  await expect(page.getByTestId("node-join")).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
});

test("the rows by use share their columns and stay inside the card", async ({ page }) => {
  await gotoSynthetic(page, "#/settings/usage", "&usage=demo");
  const read = () => page.getByTestId("usage-use").evaluateAll(all => all.map(el => {
    const row = el.getBoundingClientRect(), box = (selector: string) => el.querySelector(selector)!.getBoundingClientRect();
    return { name: box(".usage-name").left, bar: [box("progress").left, box("progress").width], share: box(".usage-share").right, tokens: box(".usage-tokens").right, inside: box(".usage-tokens").right <= row.right };
  }));
  const rows = await read();
  expect(rows).toHaveLength(7);
  expect(rows).toEqual(Array(7).fill({ ...rows[0], inside: true }));
  // The largest number a sum can hold widens the column of every row alike.
  await page.getByTestId("usage-use").nth(1).locator(".usage-tokens").evaluate(el => { el.textContent = `${Number.MAX_SAFE_INTEGER.toLocaleString("ko-KR")} 토큰`; });
  const wide = await read();
  expect(wide).toEqual(Array(7).fill({ ...wide[0], inside: true }));
  expect(wide[0].bar[1]).toBeGreaterThan(80);
});

test("a service's line is never cut on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/settings/accounts", "&settings=accounts");
  await expect(page.getByTestId("quota-account")).toHaveCount(5);
  const lines = await page.getByTestId("service-quota").locator(".settings-value").evaluateAll(all => all.map(el => ({ cut: el.scrollWidth > el.clientWidth, inside: el.getBoundingClientRect().right <= el.closest("li")!.getBoundingClientRect().right })));
  expect(lines).toEqual(Array(11).fill({ cut: false, inside: true }));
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

test("a device that may not approve sees the approval closed and answers an ordinary question as anywhere (lina#1770)", async ({ page }) => {
  for (const width of [390, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/talk/ag-1", `&chat=layout&device=other&width=${width}`);
    const talk = page.getByTestId("agent-talk");
    const approval = talk.locator('.item-card[data-item="l-waiting"]'), question = talk.locator('.item-card[data-item="l-ask"]');
    const approve = approval.getByRole("button", { name: "승인" });
    await expect(approve, `${width}`).toHaveAttribute("aria-disabled", "true");
    await expect(approve).toHaveAccessibleDescription("이 기기에서는 답할 수 없음");
    // The reason is for a screen reader: it takes no room on the screen.
    await expect(approval.getByTestId("refused-why")).toBeHidden();
    const answer = question.getByRole("button", { name: "90일" });
    await expect(answer).not.toHaveAttribute("aria-disabled", "true");
    await answer.click();
    await expect(question.getByRole("button", { name: "90일" })).toHaveCount(0);
    await expect(approve).toBeVisible();
  }
});

test("a refused card inside the thread moves nothing on the screen (lina#1770)", async ({ page }) => {
  for (const width of [390, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    const tops: number[] = [];
    for (const device of ["owner", "other"]) {
      await gotoSynthetic(page, "#/talk/ag-1", `&chat=layout&approvals=two&device=${device}&width=${width}`);
      const talk = page.getByTestId("agent-talk"), approve = talk.locator('.item-card[data-item="l-approved"]').getByRole("button", { name: "승인" });
      if (device === "other") await expect(approve).toHaveAccessibleDescription("이 기기에서는 답할 수 없음");
      else await expect(approve).toBeEnabled();
      await expect(talk.locator('.item-card[data-item="l-waiting"]')).toBeInViewport();
      tops.push((await talk.locator(".talk-form").boundingBox())!.y);
    }
    expect(tops[1], `${width}`).toBe(tops[0]);
  }
});
