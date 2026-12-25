import { expect, test } from "@playwright/test";
import { gotoSynthetic, settledAnimations } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

const fixture = "&chats=demo&todos=prepared";

test("Feed rows clear the tabs and use dividers only between entries", async ({ page }) => {
  for (const width of [390, 768, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    await gotoSynthetic(page, "#/feed?view=timeline", fixture);
    // Hash-only navigation can keep the previous viewport's shell until matchMedia fires.
    await expect(page.locator(width === 390 ? ".stack:not([data-rail])" : width === 768 ? ".stack[data-rail]" : ".split")).toBeVisible();
    const tabs = page.locator(".feed-tools .underline-tabs");
    await expect(page.locator(".feed-post").first()).toBeVisible();
    // Posts and articles are two reads: while one is pending, a row above the first post says so.
    await expect(page.locator(".feed-scroll > .empty")).toHaveCount(0);
    await page.evaluate(() => document.fonts.ready);
    const row = (await tabs.boundingBox())!;
    const head = (await page.locator(".navbar, .toolbar").first().boundingBox())!;
    expect.soft(row.y - head.y - head.height).toBeGreaterThanOrEqual(width < 900 ? 8 : 4);
    const face = (await page.locator(".feed-post .mark").first().boundingBox())!;
    expect.soft(face.y - row.y - row.height).toBeCloseTo(width < 900 ? 20 : 30, 0);
    for (const selector of [".feed-post", ".feed-story"]) {
      if (selector === ".feed-story") await page.getByRole("radio", { name: "아티클" }).click();
      const rows = page.locator(selector);
      await expect(rows.first()).toBeVisible();
      expect.soft(await rows.first().evaluate(el => parseFloat(getComputedStyle(el).borderBottomWidth))).toBeGreaterThan(0);
      expect.soft(await rows.last().evaluate(el => getComputedStyle(el).borderBottomWidth)).toBe("0px");
    }
    const day = page.locator(".feed-day").first();
    const date = await day.evaluate(el => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect().toJSON();
    });
    expect.soft(Math.abs(date.top - row.y - row.height - (width < 900 ? 20 : 29))).toBeLessThanOrEqual(1);
    if (width === 768) {
      const image = (await page.locator(".feed-story img").first().boundingBox())!;
      expect.soft(image.y - date.bottom).toBeGreaterThanOrEqual(12);
    }
  }
});

test("Feed selection stays inside the row with balanced padding and legible dark previews", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  for (const width of [1024, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/feed?view=articles", fixture);
    await page.locator(".feed-story").first().click();
    const current = page.locator(".feed-story[aria-current]");
    await expect(current).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    const fill = await current.evaluate(el => {
      const style = getComputedStyle(el), day = el.closest(".feed-group")!.querySelector(".feed-day")!;
      const bounds = el.getBoundingClientRect(), next = document.querySelector(".feed-scroll")!.lastElementChild!.getBoundingClientRect();
      return {
        box: [bounds.left, bounds.right], line: [next.left, next.right], shadow: style.boxShadow,
        padding: [style.paddingLeft, style.paddingRight, style.paddingTop, style.paddingBottom],
        gap: bounds.top - day.getBoundingClientRect().bottom, fill: style.backgroundColor,
      };
    });
    expect.soft(fill.box).toEqual(fill.line);
    expect.soft(fill.fill).not.toBe("rgba(0, 0, 0, 0)");
    expect.soft(fill.shadow).toBe("none");
    expect.soft(new Set(fill.padding).size).toBe(1);
    expect.soft(parseFloat(fill.padding[0])).toBeGreaterThanOrEqual(8);
    expect.soft(fill.gap).toBe(10);
    const filter = await page.locator(".feed-story .feed-document").evaluate(el => getComputedStyle(el).filter);
    expect.soft(Number(filter.match(/brightness\(([\d.]+)\)/)?.[1])).toBeLessThanOrEqual(0.6);
    const reader = page.locator(".feed-reader");
    await reader.locator(".feed-copy").first().click();
    await reader.locator("summary:visible").click();
    await expect(reader.getByRole("textbox")).toBeFocused();
    await expect.soft(reader.getByRole("textbox")).toHaveCSS("resize", "none");
    const field = (await reader.getByRole("textbox").boundingBox())!;
    const save = (await reader.getByRole("button", { name: "저장" }).boundingBox())!;
    expect.soft(save.x - field.x - field.width).toBeCloseTo(12, 0);
    const editor = (await reader.locator(".feed-memo[data-editing]").boundingBox())!;
    expect.soft(editor.x + editor.width - save.x - save.width).toBeCloseTo(17, 0);
  }
});

test("the split list sets its own edge, and small faces and byline dots keep their proportions", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/feed?view=articles", fixture);
  await page.locator(".feed-story").first().click();
  await expect(page.locator(".feed-reader")).toBeVisible();
  const list = page.locator(".feed-reading > .feed-list"), pane = (await list.boundingBox())!;
  for (const selector of [".underline-tabs", ".feed-group"]) {
    expect.soft((await list.locator(selector).first().boundingBox())!.x - pane.x, selector).toBe(20);
  }
  expect.soft(await list.evaluate(el => getComputedStyle(el).getPropertyValue("--inset") === getComputedStyle(document.documentElement).getPropertyValue("--inset"))).toBe(true);
  for (const face of [".feed-story .sub > .mark", ".feed-byline > .mark", ".feed-reason > .mark"]) {
    expect.soft(await page.locator(face).first().evaluate(el => parseFloat(getComputedStyle(el).fontSize) / el.getBoundingClientRect().width), face).toBeCloseTo(0.42, 1);
  }
  const dots = await page.locator(".feed-byline > span:not(.mark)").evaluateAll(nodes => nodes.map(el => {
    const dot = getComputedStyle(el, "::before");
    return [dot.width, dot.height, dot.marginRight, getComputedStyle(el.parentElement!).columnGap];
  }));
  expect.soft(dots).toEqual([["3px", "3px", "10px", "10px"], ["3px", "3px", "10px", "10px"]]);
});

test("pressing the next paragraph closes an empty memo and selects the paragraph under the pointer", async ({ page }) => {
  await gotoSynthetic(page, "#/feed/a/studio", fixture);
  const sections = page.locator(".feed-reader section");
  await sections.nth(1).locator(".feed-copy").click();
  await sections.nth(1).locator("summary").click();
  await expect(sections.nth(1).getByRole("textbox")).toBeFocused();
  await sections.nth(2).locator(".feed-copy").click();
  await expect(page.locator(".feed-reader section[data-selected]")).toHaveCount(1);
  await expect(sections.nth(2)).toHaveAttribute("data-selected");
  await expect(page.locator(".feed-reader").getByRole("textbox")).toHaveCount(0);
});

test("compact phone tabs keep breathing room around the icon and the to-dos dot", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/feed", fixture);
  await page.locator(".feed-scroll").evaluate(el => { el.scrollTop = el.scrollHeight; });
  await expect(page.getByTestId("sidebar")).toHaveAttribute("data-shrunk", "");
  await settledAnimations(page);
  const feed = page.getByTestId("nav-feed");
  const pill = (await feed.boundingBox())!, dot = (await page.getByTestId("todos-dot").boundingBox())!, todos = (await page.getByTestId("nav-todos").boundingBox())!;
  expect.soft(todos.x + todos.width - dot.x - dot.width).toBeGreaterThanOrEqual(8);
  expect.soft(dot.y - todos.y).toBeGreaterThanOrEqual(4);
  expect.soft((await feed.locator("svg").boundingBox())!.y - pill.y).toBeGreaterThanOrEqual(6);
});

test("Home and the conversation share one header surface and bottom edge", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1", fixture);
  const heads = await page.locator(".goals-head, .toolbar").evaluateAll(nodes =>
    nodes.map(node => [node.getBoundingClientRect().bottom, getComputedStyle(node).backgroundColor]));
  expect(heads).toHaveLength(2);
  expect(heads[0]).toEqual(heads[1]);
});

test("closed memos have no box and expanded memos clear the next paragraph and phone bar", async ({ page }) => {
  for (const width of [390, 768]) {
    await page.setViewportSize({ width, height: 844 });
    await gotoSynthetic(page, "#/feed/a/studio", width === 390 ? fixture : "&chats=demo&todos=many&finished=many&chat=long");
    if (width === 390) await page.addStyleTag({ content: ":root { --safe-top: 47px; --safe-bottom: 34px }" });
    const reader = page.locator(".feed-reader");
    await expect(reader.locator(".feed-comment")).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    const edge = width === 390 ? (await page.getByTestId("tab-bar").boundingBox())!.y : 844;
    const closed = reader.locator("details:not([open]) textarea");
    expect.soft(await closed.evaluateAll(nodes => nodes.filter(n => n.getClientRects().length).length)).toBe(0);
    const sections = reader.locator("section");
    for (const section of [sections.nth(1), sections.last()]) {
      await section.locator(".feed-copy").click();
      await section.locator("summary").click();
      await expect(section.locator("textarea")).toBeVisible();
      const gap = await section.evaluate(el => {
        const memo = el.querySelector("textarea")!;
        memo.style.height = "152px";
        const next = el.nextElementSibling?.querySelector("p");
        return (next ?? el).getBoundingClientRect()[next ? "top" : "bottom"] - memo.getBoundingClientRect().bottom;
      });
      expect.soft(gap).toBeGreaterThanOrEqual(0);
      const button = (await section.getByRole("button", { name: "밑줄" }).boundingBox())!;
      expect.soft((await section.locator("summary").boundingBox())!.y).toBe(button.y);
    }
    await reader.evaluate(el => { el.scrollTop = el.scrollHeight; });
    const box = (await sections.last().locator("textarea").boundingBox())!;
    expect.soft(box.y + box.height).toBeLessThanOrEqual(edge - 11);
  }
});

test("Home branches start past the parent's face edge, and counts and states end on one line", async ({ page }) => {
  for (const width of [390, 768, 1024, 1440]) {
    // Load fresh at each width: a hash-only goto keeps the page laid out for the previous width.
    await page.setViewportSize({ width, height: 900 });
    await page.goto("about:blank");
    await gotoSynthetic(page, "#/", fixture);
    await expect(page.locator(".goal-branch").first()).toBeVisible();
    const pane = page.locator(width < 900 ? ".stack .goal-list" : ".split > .goal-list");
    await expect(pane).toBeVisible();
    await settledAnimations(page);
    const edge = await pane.locator(".home-todos small").evaluate(el => el.getBoundingClientRect().right);
    const frame = (await page.locator(".phone-main, .split > .goal-list").first().boundingBox())!;
    expect.soft(Math.abs(edge - (frame.x + frame.width - (width < 900 ? 16 : 20)))).toBeLessThanOrEqual(1);
    for (const group of await pane.locator(".goal-group:has(.goal-row)").all()) {
      const face = (await group.locator(".goal-agent .mark").boundingBox())!;
      expect.soft((await group.locator(".goal-row .wrap-line").first().boundingBox())!.x).toBeGreaterThanOrEqual(face.x);
      const ends = await group.locator(".goal-agent small, .goal-row small").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().right));
      expect.soft(ends.filter(x => Math.abs(x - edge) > 1)).toEqual([]);
      expect.soft(await group.locator(".goal-row a").evaluateAll(links => links.every(link => {
        const title = link.querySelector("span")!.getBoundingClientRect(), status = link.querySelector("small")!.getBoundingClientRect();
        return status.left - title.right >= 12 && status.top < title.top + 8;
      }))).toBe(true);
    }
  }
});

test("Search aligns all results and highlights only the open search on the rail", async ({ page }) => {
  await gotoSynthetic(page, "#/?page=search", fixture);
  await expect(page.locator(".search-row[data-kind=goal]").first()).toBeVisible();
  await expect(page.locator(".search-heading h2")).toHaveText(["에이전트", "목표"]);
  const starts = await page.locator(".search-row > :first-child, .search-heading h2").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().left));
  expect.soft(new Set(starts).size).toBe(1);
  const names = await page.locator('[data-kind="agent"] .search-lines').evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().left));
  expect.soft(new Set(names).size).toBe(1);
  expect.soft(names[0]).toBeGreaterThan(starts[0]);
  const field = (await page.locator(".search-bar input").boundingBox())!;
  expect.soft(field.height).toBeLessThanOrEqual(44);
  expect.soft(field.width).toBeLessThanOrEqual(850);
  if (page.viewportSize()!.width >= 600) {
    const search = page.getByTestId("chat-search"), home = page.getByTestId("nav-home"), desk = (await page.getByTestId("nav-desk").boundingBox())!;
    const button = (await search.boundingBox())!;
    expect.soft(button.y - desk.y - desk.height).toBeCloseTo(6, 0);
    await expect.soft(home).toHaveCSS("background-color", "rgba(0, 0, 0, 0)", { timeout: 500 });
    await expect(home.locator("small")).toHaveCount(0);
  }
});

test("Feed titles, reply spacing and scroll extent follow the reading column", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/feed", fixture);
  const title = (await page.getByTestId("screen-title").boundingBox())!;
  const pane = (await page.locator(".list-pane").boundingBox())!, post = (await page.locator(".feed-post").first().boundingBox())!;
  expect.soft(title.x).toBeCloseTo(pane.x + 16, 0);
  expect.soft([post.x - pane.x, post.width]).toEqual([(pane.width - 658) / 2, 658]);
  const write = page.locator(".toolbar").getByRole("button", { name: "글쓰기" });
  const action = (await write.boundingBox())!;
  expect.soft(action.x + action.width).toBeCloseTo(pane.x + pane.width - 16, 0);
  expect.soft(action.height).toBe(32);
  expect.soft(await write.evaluate(el => {
    const sample = document.createElement("span");
    sample.style.cssText = "background: var(--soft); color: var(--flat-ink)";
    el.after(sample);
    const want = getComputedStyle(sample), got = getComputedStyle(el);
    const same = [got.backgroundColor === want.backgroundColor, got.color === want.color, got.borderRadius, el.querySelectorAll("svg").length];
    sample.remove();
    return same;
  })).toEqual([true, true, "10px", 1]);
  const share = page.locator(".feed-post:has(.feed-source) + .feed-post > .feed-strand").first();
  expect.soft(await share.evaluate(el => el.getBoundingClientRect().top - el.parentElement!.previousElementSibling!.lastElementChild!.getBoundingClientRect().bottom)).toBeGreaterThanOrEqual(20);
  const scroll = (await page.locator(".feed-scroll").boundingBox())!;
  expect.soft(scroll.y + scroll.height).toBe(890);
  // The notice for a core of another release stands between the header and the page.
  await gotoSynthetic(page, "#/feed", `${fixture}&core=0.0.1-alpha.1.1`);
  await expect(page.getByTestId("version-notice")).toBeVisible();
  expect.soft((await page.getByTestId("screen-title").boundingBox())!.x).toBe(title.x);
  expect.soft((await write.boundingBox())!.x).toBe(action.x);
  // A plain address opens the remembered article list, which has no write button.
  await page.getByRole("radio", { name: "아티클" }).click();
  await expect(page.locator(".feed-story").first()).toBeVisible();
  await gotoSynthetic(page, "#/feed", fixture);
  await expect(page.locator(".feed-story").first()).toBeVisible();
  await expect(write).toHaveCount(0);
});

test("Article headings, covers and the selected summary stay legible in the split list", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await gotoSynthetic(page, "#/feed?view=articles", fixture);
  const day = (await page.locator(".feed-day").first().boundingBox())!;
  const first = page.locator(".feed-story").first();
  expect.soft((await first.locator("h3").boundingBox())!.y - day.y - day.height).toBeCloseTo(14, 0);
  const cover = page.locator('.feed-story[href$="/ridge"] img');
  await expect.soft(cover).toHaveCSS("object-fit", "contain", { timeout: 500 });
  expect.soft(await cover.evaluate(el => parseFloat(getComputedStyle(el).borderWidth))).toBeGreaterThan(0);
  await first.click();
  await expect(page.locator(".feed-reader")).toBeVisible();
  expect.soft(await first.getAttribute("aria-current")).toBe("page");
  expect.soft(await first.locator("p").evaluate(el => el.scrollHeight - el.clientHeight)).toBeLessThanOrEqual(1);
});
