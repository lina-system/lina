import { expect, test, type Page } from "@playwright/test";
import { gotoSynthetic, settledAnimations } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

async function open(page: Page, route: string, width: number) {
  await page.setViewportSize({ width, height: 844 });
  await page.goto("about:blank");
  await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=prepared");
  await page.evaluate(() => document.fonts.ready);
  await settledAnimations(page);
}

test("both Me cards use one uninterrupted row rhythm and inset the mode selector", async ({ page }) => {
  await open(page, "me", 390);
  const rows = await page.locator(".me-screen .group-card > *").evaluateAll(all => all.map(el => {
    const rect = el.getBoundingClientRect(), named = el.matches("[data-testid]") ? el : el.querySelector("[data-testid]");
    return [named?.getAttribute("data-testid"), rect.height, el.previousElementSibling ? rect.top - el.previousElementSibling.getBoundingClientRect().bottom : 0];
  }));
  expect.soft(rows).toEqual(["person", "theme-light", "me-settings", "nav-nodes", "nav-scenarios"].map(row => [row, 68, 0]));
  const insets = await page.locator(".profile-mode").evaluate(el => {
    const row = el.getBoundingClientRect(), tabs = el.querySelector(".underline-tabs")!.getBoundingClientRect();
    return [tabs.top - row.top, row.bottom - tabs.bottom];
  });
  expect(insets).toEqual([12, 12]);
});

test("model warnings have a distinct tint and keep the middle dot with its clause", async ({ page }) => {
  await open(page, "settings", 390);
  const plain = await page.locator(".settings-group .rows").first().evaluate(el => getComputedStyle(el).backgroundColor);
  expect.soft(await page.getByTestId("settings-warnings").evaluate(el => getComputedStyle(el).backgroundColor)).not.toBe(plain);
  const offsets = await page.getByTestId("settings-warning").evaluateAll(all => all.map(el => {
    const range = document.createRange(), walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const index = node.textContent!.indexOf("·");
      if (index < 0) continue;
      range.setStart(node, index);
      range.setEnd(node, index + 1);
      return range.getBoundingClientRect().top - el.getBoundingClientRect().top;
    }
    return null;
  }));
  expect(offsets).toHaveLength(2);
  expect(offsets[0]).toBeGreaterThan(15);
  expect(offsets[0]).toEqual(offsets[1]);
});

test("at scroll end the final raised card clears the floating bar and its shadow", async ({ page }) => {
  for (const route of ["settings", "todos"]) {
    await open(page, route, 390);
    await page.addStyleTag({ content: ":root { --safe-top: 47px; --safe-bottom: 34px }" });
    await page.locator(".phone-main").evaluate(el => { el.scrollTop = el.scrollHeight; });
    await settledAnimations(page);
    const bottom = await page.locator(".group-card").last().evaluate(el => el.getBoundingClientRect().bottom);
    const bar = await page.getByTestId("tab-bar").evaluate(el => el.getBoundingClientRect().top);
    expect.soft(bar - bottom, route).toBeGreaterThanOrEqual(23);
  }
});

test("node headings and all rows share a card and an equal track, including live capacity", async ({ page }) => {
  await open(page, "nodes", 390);
  const rows = await page.getByTestId("node-row").evaluateAll(all => all.map(el => {
    const card = el.closest(".group-card");
    return { heading: !!card?.querySelector(".node-head"), height: el.getBoundingClientRect().height };
  }));
  expect(rows).toHaveLength(3);
  expect(rows).toEqual(Array(3).fill({ heading: true, height: rows[0].height }));
});

test("the scenario empty state is a raised card", async ({ page }) => {
  await open(page, "scenarios", 768);
  const empty = page.locator(".scenario-catalog .empty");
  expect(await empty.evaluate(el => {
    const style = getComputedStyle(el);
    const probe = document.createElement("div");
    probe.style.cssText = "background: var(--card-raised); box-shadow: var(--card-shadow); border-radius: var(--r-item)";
    el.after(probe);
    const card = getComputedStyle(probe);
    const same = ["backgroundColor", "boxShadow", "borderRadius"] as const;
    const differs = same.filter(key => style[key] !== card[key]);
    probe.remove();
    return differs;
  })).toEqual([]);
});

test("quick add paints a leading ring and grouping controls precede the list by one gap", async ({ page }) => {
  await open(page, "todos", 768);
  const ring = await page.locator(".quick-add-form .note").evaluate(el => {
    const mark = getComputedStyle(el, "::before");
    return [mark.width, mark.height, mark.borderStyle];
  });
  expect.soft(ring).toEqual(["19px", "19px", "solid"]);
  const gap = await page.locator(".todo-head").evaluate(el =>
    el.nextElementSibling!.getBoundingClientRect().top - el.querySelector(".underline-tabs")!.getBoundingClientRect().bottom);
  expect(gap).toBe(12);
});

test("agent work opens with a raised row one heading gap below its label", async ({ page }) => {
  await open(page, "todos", 1440);
  const section = page.getByTestId("todo-agent").first();
  const gap = await section.evaluate(el => {
    const range = document.createRange();
    range.selectNodeContents(el.previousElementSibling!);
    return el.getBoundingClientRect().top - range.getBoundingClientRect().bottom;
  });
  expect.soft(Math.abs(gap - 8)).toBeLessThanOrEqual(1);
  expect(await section.evaluate(el => getComputedStyle(el).boxShadow)).not.toBe("none");
});

test("Home centers unread marks on the branch and starts every branch at one distance", async ({ page }) => {
  for (const width of [390, 768, 1024, 1440]) {
    await open(page, "", width);
    await expect(page.locator(".goal-agent .talk-preview")).toHaveCount(2);
    const groups = await page.locator(".goal-group").evaluateAll(all => all.map(el => {
      const agent = el.querySelector(".goal-agent")!.getBoundingClientRect(), first = el.querySelector(".goal-row")!.getBoundingClientRect();
      const arrow = el.querySelector(".goal-fold > .icon")!.getBoundingClientRect(), branch = arrow.left + arrow.width / 2;
      const dot = el.querySelector(".talk-unseen")?.getBoundingClientRect();
      return { gap: first.top - agent.bottom, offset: dot && dot.left + dot.width / 2 - branch };
    }));
    expect.soft(groups.some(row => row.offset !== undefined)).toBe(true);
    for (const { offset } of groups) if (offset !== undefined) expect.soft(Math.abs(offset)).toBeLessThanOrEqual(1);
    expect.soft(new Set(groups.map(row => row.gap)).size).toBe(1);
    const ground = await page.locator("body").evaluate(el => getComputedStyle(el).backgroundColor);
    expect.soft(await page.getByTestId("goal-list").evaluate(el => getComputedStyle(el).backgroundColor)).toBe(ground);
  }
});

test("Home filter faces share a diameter and the selected row meets the tree", async ({ page }) => {
  for (const width of [390, 1024]) {
    await open(page, "", width);
    const faces = await page.locator(".goal-filters .mark").evaluateAll(all => all.map(el => {
      const box = el.getBoundingClientRect();
      return [box.width, box.height];
    }));
    expect.soft(faces).toEqual(Array(3).fill(faces[1]));
    if (width === 1024) {
      const gap = await page.locator(".goal-agent:has([aria-current])").evaluate(el =>
        el.nextElementSibling!.querySelector(".goal-row")!.getBoundingClientRect().top - el.getBoundingClientRect().bottom);
      expect(gap).toBe(2);
    }
  }
});
