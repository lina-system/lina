import { expect, test } from "@playwright/test";
import { APP, gotoSynthetic, phoneViewport } from "./helpers";

// A phone reads a report down the page only: what is wider than the page moves inside its own box (lina#1840).
for (const colorScheme of ["light", "dark"] as const) {
  test(`a long report never moves sideways on a phone, and its wide table scrolls in its own box (${colorScheme})`, async ({ page }) => {
    test.skip(!phoneViewport(page), "a phone's width");
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/reports/rep_5e1f0a7c2b90", "&reports=demo");
    const report = page.getByTestId("report");
    await expect(report.locator(".report-image img")).toHaveCount(3);
    const table = report.locator(".report-table:has(th:nth-child(5))").first();
    await expect(table).toBeVisible();
    const moved = await table.evaluate((box) => { box.scrollLeft = box.scrollWidth; return box.scrollLeft; });
    expect(moved, "the wide table scrolls in its own box").toBeGreaterThan(0);
    const past = await page.evaluate(() => {
      const root = document.documentElement, body = document.querySelector("[data-testid=report]")!;
      return [root.scrollWidth - root.clientWidth, body.scrollWidth - body.clientWidth];
    });
    expect(past, "the page and the report are no wider than the phone").toEqual([0, 0]);
  });
}

test("a report sets a column of numbers right, heading and cells, unless its writer aligned it", async ({ page }) => {
  await gotoSynthetic(page, "#/reports/rep_5e1f0a7c2b90", "&reports=demo");
  const numbers = page.getByTestId("report").locator(".report-table .is-number:not([style])");
  await expect(numbers.first()).toBeAttached();
  expect(await numbers.evaluateAll((cells) => [...new Set(cells.map((cell) => `${cell.tagName} ${getComputedStyle(cell).textAlign}`))].sort())).toEqual(["TD right", "TH right"]);
});

test("a row copied from a report's table keeps its columns", async ({ page }) => {
  test.skip(phoneViewport(page), "a phone selects by touch");
  await gotoSynthetic(page, "#/reports/rep_5e1f0a7c2b90", "&reports=demo");
  const row = page.getByTestId("report").locator(".report-table:has(th:nth-child(5)) tbody tr").first();
  const [copied, cells] = await row.evaluate((tr) => {
    getSelection()!.selectAllChildren(tr);
    return [getSelection()!.toString().trim().split("\t").length, tr.children.length];
  });
  expect(copied).toBe(cells);
});

test("nothing shows between a phone's header and the report's bar while the report scrolls", async ({ page }) => {
  test.skip(!phoneViewport(page), "a phone's page");
  await gotoSynthetic(page, "#/reports/rep_5e1f0a7c2b90", "&reports=demo");
  const bar = page.getByTestId("report").locator(".report-tools");
  await expect(bar).toBeVisible();
  const gap = await bar.evaluate((el) => {
    const pane = el.closest(".phone-main")!;
    pane.scrollTop = 600;
    return [pane.scrollTop, el.getBoundingClientRect().top - pane.getBoundingClientRect().top];
  });
  expect(gap).toEqual([600, 0]);
});

test.describe("a report with many versions and long unbroken values", () => {
  test.beforeEach(async ({ page }) => {
    if (!phoneViewport(page)) await page.setViewportSize({ width: 1024, height: 900 });
    await gotoSynthetic(page, "#/reports/rep_2f8d6b0c4e17", "&reports=demo");
    await expect(page.getByTestId("report")).toHaveAttribute("data-version", "14");
  });

  test("a small table breaks a long value inside its cell", async ({ page }) => {
    const past = await page.getByTestId("report").evaluate((report) => {
      const edge = report.getBoundingClientRect().right;
      return [...report.querySelectorAll("td, td *")].filter((el) => el.getBoundingClientRect().right > edge + 1).length;
    });
    expect(past).toBe(0);
  });

  test("a sentence with code, bold and a link stays one text, and no word of it is cut", async ({ page }) => {
    const cell = page.getByTestId("report").locator(".report-table td", { hasText: "config.toml" });
    await expect(cell).toHaveCount(1);
    const cut = await cell.evaluate((td) => {
      const texts = document.createTreeWalker(td, NodeFilter.SHOW_TEXT), out: string[] = [];
      for (let node = texts.nextNode(); node; node = texts.nextNode()) for (const word of node.textContent!.matchAll(/\S+/g)) {
        const range = document.createRange();
        range.setStart(node, word.index);
        range.setEnd(node, word.index + word[0].length);
        if (new Set([...range.getClientRects()].map((box) => Math.round(box.top))).size > 1) out.push(word[0]);
      }
      return out;
    });
    expect(cut).toEqual([]);
  });

  test("the bar stays inside the pane and shows the current version", async ({ page }) => {
    const report = page.getByTestId("report");
    const seen = await report.evaluate((el) => {
      const pane = el.getBoundingClientRect(), box = el.querySelector("[data-testid=report-versions]")!, list = box.getBoundingClientRect();
      const current = box.querySelector("[aria-pressed=true]")!.getBoundingClientRect();
      return { list: list.left >= pane.left - 1 && list.right <= pane.right + 1, current: current.left >= list.left - 1 && current.right <= list.right + 1 };
    });
    expect(seen).toEqual({ list: true, current: true });
  });

  test("the close button ends the title's row, however many versions there are", async ({ page }) => {
    test.skip(phoneViewport(page), "a phone page has Back instead");
    for (const width of [1024, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      const row = await page.getByTestId("report").locator(".report-bar").evaluate((bar) => {
        const title = bar.querySelector(".report-title")!.getBoundingClientRect(), close = bar.querySelector("[data-testid=report-close]")!.getBoundingClientRect(), edge = bar.getBoundingClientRect().right;
        return { beside: close.left >= title.right && close.top < title.bottom && close.bottom > title.top, atEnd: edge - close.right <= 16 };
      });
      expect(row, `${width}`).toEqual({ beside: true, atEnd: true });
    }
  });
});

test.describe("a report's version bar when the web font loads late", () => {
  const holdFonts = async (page: import("@playwright/test").Page) => {
    let release = () => {};
    let heldCount = 0;
    let doneCount = 0;
    const held = new Promise<void>((resolve) => { release = resolve; });
    await page.route("**/fonts/**/*.woff2", async (route) => {
      heldCount += 1;
      await held;
      try {
        await route.continue();
      } finally {
        doneCount += 1;
      }
    });
    return {
      release: () => release(),
      heldCount: () => heldCount,
      allDone: () => doneCount === heldCount && heldCount > 0,
    };
  };

  test("keeps the current version wholly inside the bar when the web font loads late", async ({ page }) => {
    if (!phoneViewport(page)) await page.setViewportSize({ width: 1024, height: 900 });
    const fonts = await holdFonts(page);
    await page.goto(`${APP}&reports=demo#/reports/rep_2f8d6b0c4e17`, { waitUntil: "domcontentloaded" });
    await expect(page.getByTestId("freshness-line")).toHaveText("");
    const report = page.getByTestId("report");
    await expect(report).toHaveAttribute("data-version", "14");
    await expect.poll(fonts.heldCount).toBeGreaterThan(0);
    fonts.release();
    await expect.poll(fonts.allDone).toBe(true);
    const loaded = await page.evaluate(async () => {
      await document.fonts.ready;
      await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
      return [...document.fonts].filter((font) => font.status === "loaded").length;
    });
    expect(loaded).toBeGreaterThan(0);
    const seen = await report.evaluate((el) => {
      const pane = el.getBoundingClientRect(), box = el.querySelector("[data-testid=report-versions]")!, list = box.getBoundingClientRect();
      const current = box.querySelector("[aria-pressed=true]")!.getBoundingClientRect();
      return { list: list.left >= pane.left - 1 && list.right <= pane.right + 1, current: current.left >= list.left - 1 && current.right <= list.right + 1 };
    });
    expect(seen).toEqual({ list: true, current: true });
  });

  test("does not move the version bar back after the person scrolled it by hand when the web font loads late", async ({ page }) => {
    if (!phoneViewport(page)) await page.setViewportSize({ width: 1024, height: 900 });
    const fonts = await holdFonts(page);
    await page.goto(`${APP}&reports=demo#/reports/rep_2f8d6b0c4e17`, { waitUntil: "domcontentloaded" });
    await expect(page.getByTestId("freshness-line")).toHaveText("");
    const report = page.getByTestId("report");
    await expect(report).toHaveAttribute("data-version", "14");
    await expect.poll(fonts.heldCount).toBeGreaterThan(0);
    const bar = report.getByTestId("report-versions");
    await expect.poll(() => bar.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);
    await bar.evaluate(async (el) => {
      const scrolled = new Promise<void>((resolve) => el.addEventListener("scroll", () => resolve(), { once: true }));
      el.scrollLeft = 0;
      await scrolled;
      await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });
    expect(await bar.evaluate((el) => el.scrollLeft)).toBe(0);
    fonts.release();
    await expect.poll(fonts.allDone).toBe(true);
    await page.evaluate(async () => {
      await document.fonts.ready;
      await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });
    expect(await bar.evaluate((el) => el.scrollLeft)).toBe(0);
  });
});
