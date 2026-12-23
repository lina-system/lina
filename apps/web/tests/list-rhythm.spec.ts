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
    const rect = el.getBoundingClientRect();
    return [rect.height, el.previousElementSibling ? rect.top - el.previousElementSibling.getBoundingClientRect().bottom : 0];
  }));
  expect.soft(rows).toEqual(Array(6).fill([68, 0]));
  const insets = await page.locator(".profile-mode").evaluate(el => {
    const row = el.getBoundingClientRect(), tabs = el.querySelector(".underline-tabs")!.getBoundingClientRect();
    return [tabs.top - row.top, row.bottom - tabs.bottom];
  });
  expect(insets).toEqual([12, 12]);
});

test("model warnings have a distinct tint and keep the middle dot with its clause", async ({ page }) => {
  await open(page, "settings", 390);
  await expect(page.getByTestId("settings-warning")).toHaveCount(2);
  await page.evaluate(() => {
    const unusable = { model: "openai/model-d", fallback_model: "openai/model-d" };
    return (window as unknown as { __linaSettingsElsewhere: { write: (patch: unknown) => unknown } }).__linaSettingsElsewhere.write({ worker: { runners: { codex: unusable, "release-notes-and-handbook-writer": { type: "command", argv: ["writer"], ...unusable } } } });
  });
  await expect(page.getByTestId("settings-warning")).toHaveCount(3);
  const plain = await page.locator(".settings-group .rows").first().evaluate(el => getComputedStyle(el).backgroundColor);
  expect.soft(await page.getByTestId("settings-warnings").evaluate(el => getComputedStyle(el).backgroundColor)).not.toBe(plain);
  const lines = await page.getByTestId("settings-warning").filter({ hasText: "·" }).evaluateAll(all => all.map(el => {
    const range = document.createRange(), walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT), tops: { letter: string; top: number }[] = [];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) for (let at = 0; at < node.textContent!.length; at++) {
      if (!node.textContent![at].trim()) continue;
      range.setStart(node, at);
      range.setEnd(node, at + 1);
      tops.push({ letter: node.textContent![at], top: range.getBoundingClientRect().top });
    }
    const dot = tops.findIndex(({ letter }) => letter === "·");
    return { wraps: tops[dot].top - tops[0].top > 15, apart: Math.abs(tops[dot + 1].top - tops[dot].top) };
  }));
  expect(lines).toHaveLength(2);
  expect(lines.some(({ wraps }) => wraps)).toBe(true);
  for (const { apart } of lines) expect(apart).toBeLessThanOrEqual(2);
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

for (const width of [390, 1440]) test(`every node stands once, in one card, with its state inside its row at ${width}`, async ({ page }) => {
  await open(page, "nodes", width);
  const cards = page.getByTestId("screen-nodes").locator(".group-card");
  await expect(cards).toHaveCount(1);
  await expect(cards.getByTestId("node-row")).toHaveCount(3);
  const rows = await cards.getByTestId("node-row").evaluateAll(all => all.map(el => {
    const row = el.getBoundingClientRect(), state = el.querySelector(".sub")!.getBoundingClientRect(), end = el.querySelector(".settings-pill, button, .disclosure")!.getBoundingClientRect();
    return { left: el.querySelector(".title")!.getBoundingClientRect().left, tall: row.height >= 44, inside: state.bottom <= row.bottom && end.right <= row.right && end.bottom <= row.bottom, apart: state.right <= end.left };
  }));
  expect(rows).toEqual(Array(3).fill({ left: rows[0].left, tall: true, inside: true, apart: true }));
  const broken = await cards.locator(".sub").evaluateAll(all => all.flatMap(sub => sub.textContent!.split(" · ").filter(part => {
    const walker = document.createTreeWalker(sub, NodeFilter.SHOW_TEXT), range = document.createRange();
    for (let text = walker.nextNode(); text; text = walker.nextNode()) {
      const at = text.textContent!.indexOf(part);
      if (at < 0) continue;
      range.setStart(text, at); range.setEnd(text, at + part.length);
      return new Set([...range.getClientRects()].map(({ top }) => top)).size !== 1;
    }
    return true;
  })));
  expect(broken).toEqual([]);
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

test("Home reserves a preview line and centers unread marks on the branch", async ({ page }) => {
  for (const width of [390, 768, 1024, 1440]) {
    await open(page, "", width);
    await expect(page.locator(".goal-agent .talk-preview")).toHaveCount(2);
    const groups = await page.locator(".goal-group").evaluateAll(all => all.map(el => {
      const title = el.querySelector(".goal-agent-title")!.getBoundingClientRect();
      const branch = el.querySelector(".goal-branch")!.getBoundingClientRect();
      const dot = el.querySelector(".talk-unseen")?.getBoundingClientRect();
      return { gap: branch.top - title.bottom, offset: dot && dot.left + dot.width / 2 - branch.left };
    }));
    expect.soft(groups.some(row => row.offset !== undefined)).toBe(true);
    for (const { offset } of groups) if (offset !== undefined) expect.soft(Math.abs(offset)).toBeLessThanOrEqual(1);
    expect.soft(new Set(groups.map(row => row.gap)).size).toBe(1);
    const ground = await page.locator("body").evaluate(el => getComputedStyle(el).backgroundColor);
    expect.soft(await page.getByTestId("goal-list").evaluate(el => getComputedStyle(el).backgroundColor)).toBe(ground);
  }
});

test("Home filter faces share a diameter and the selected row clears the tree", async ({ page }) => {
  for (const width of [390, 1024]) {
    await open(page, "", width);
    const faces = await page.locator(".goal-filters button > :first-child").evaluateAll(all => all.map(el => {
      const box = el.getBoundingClientRect();
      return [box.width, box.height];
    }));
    expect.soft(faces).toEqual(Array(4).fill(faces[1]));
    if (width === 1024) {
      const gap = await page.locator(".goal-agent:has([aria-current])").evaluate(el =>
        el.nextElementSibling!.getBoundingClientRect().top - el.getBoundingClientRect().bottom);
      expect(gap).toBe(8);
    }
  }
});
