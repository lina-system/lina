import { expect, test, type Page } from "@playwright/test";
import { gotoSynthetic, settledAnimations } from "./helpers";

// The chat layout rules of docs/design/chat.md, measured on the drawn page in Chromium and WebKit (projects layout-*).
const SIZES = [
  { name: "1440", viewport: { width: 1440, height: 900 } },
  { name: "1280", viewport: { width: 1280, height: 800 } },
  { name: "390", viewport: { width: 390, height: 844 } },
] as const;

interface Measured { readonly fails: string[]; readonly agent: number; readonly boxes: number; readonly gap: number | null; readonly column: number }

function measure(scrolled: boolean): Measured {
  const rect = (el: Element) => el.getBoundingClientRect();
  const label = (el: Element) => (el as HTMLElement).dataset.testid || [...el.classList].slice(0, 2).join(".") || el.tagName.toLowerCase();
  const phone = document.querySelector(".stack") !== null;
  const column = document.querySelector(".talk"), pane = document.querySelector(phone ? ".phone-main" : ".talk-pane");
  const scroller = document.querySelector(phone ? ".phone-main" : ".agent-talk-turns"), composer = document.querySelector(".agent-talk-form");
  const fails: string[] = [];
  if (!column || !pane || !scroller || !composer) return { fails: ["no chat window"], agent: 0, boxes: 0, gap: null, column: 0 };
  const c = rect(column), p = rect(pane), view = rect(scroller);
  const mid = (r: DOMRect) => (r.left + r.right) / 2;
  if (Math.abs(mid(c) - mid(p)) > 1) fails.push(`center: column ${mid(c).toFixed(1)} vs pane ${mid(p).toFixed(1)}`);
  const drawn = (el: Element) => el.getClientRects().length > 0 && rect(el).height > 0;
  const agent = [...document.querySelectorAll(".talk-group.is-agent .talk-turn.is-agent .md > *, .talk-group.is-agent .steps, .talk-group.is-agent .kind-label, .talk-group.is-agent .talk-time, .talk-card > *, .talk-dock > *")].filter(drawn);
  for (const el of agent) if (Math.abs(rect(el).left - c.left) > 1) fails.push(`left: ${label(el)} at ${rect(el).left.toFixed(1)} vs column ${c.left.toFixed(1)}`);
  for (const el of document.querySelectorAll(".talk-group.is-mine .talk-bubble")) {
    const b = rect(el);
    if (Math.abs(b.right - c.right) > 1) fails.push(`mine: right ${b.right.toFixed(1)} vs column ${c.right.toFixed(1)}`);
    if (b.width > c.width * 0.75 + 1) fails.push(`mine: ${b.width.toFixed(0)} wider than 75% of ${c.width.toFixed(0)}`);
  }
  const k = rect(composer);
  if (Math.abs(mid(k) - mid(c)) > 1) fails.push(`center: composer ${mid(k).toFixed(1)} vs column ${mid(c).toFixed(1)}`);
  if (Math.abs(k.width - c.width) > 1) fails.push(`width: composer ${k.width.toFixed(1)} vs column ${c.width.toFixed(1)}`);
  const docked = document.querySelector(".item-card.is-docked");
  let gap: number | null = null;
  if (docked) {
    const a = rect(docked);
    gap = +(k.top - a.bottom).toFixed(1);
    if (Math.abs(mid(a) - mid(k)) > 1) fails.push(`center: approval ${mid(a).toFixed(1)} vs composer ${mid(k).toFixed(1)}`);
    if (Math.abs(a.width - k.width) > 1) fails.push(`width: approval ${a.width.toFixed(1)} vs composer ${k.width.toFixed(1)}`);
    if (gap < 12 - 0.5 || gap > 16 + 0.5) fails.push(`gap: approval to composer ${gap}`);
  } else fails.push("no docked approval card");
  // The floating layer: the docked card with its label, the composer and the button back to the latest. Nothing that
  // scrolls under it shows through any of its parts, its top edge fades what passes under it, the label sits inside it
  // with 8 px of the layer above it, and none of its parts overlaps another (docs/design/chat.md, Composer).
  const layer = ".talk-dock, .agent-talk-form, .talk-jump";
  for (const el of document.querySelectorAll(".talk-dock, .talk-dock > *, .agent-talk-form, .talk-jump")) {
    if (!drawn(el)) continue;
    const b = rect(el);
    for (const fx of [0.25, 0.5, 0.75]) for (const fy of [0.25, 0.5, 0.75]) {
      const x = b.left + b.width * fx, y = b.top + b.height * fy, at = document.elementFromPoint(x, y);
      if (y >= 0 && y < innerHeight && !at?.closest(layer)) fails.push(`layer: ${label(el)} shows ${at ? label(at) : "nothing"} at ${x.toFixed(0)},${y.toFixed(0)}`);
    }
  }
  const dock = document.querySelector(".talk-dock");
  if (dock) {
    const fade = getComputedStyle(dock, "::before");
    // The band above the dock: a fade of at least 12 px that ends in 8 px of the page, so the label never meets the cut.
    const [band, stop] = [parseFloat(fade.height), parseFloat(/\)\s+([\d.]+)px\)$/.exec(fade.backgroundImage)?.[1] ?? "NaN")];
    if (!fade.backgroundImage.includes("gradient") || !(stop >= 12) || band - stop < 8 - 0.5) fails.push(`fade: the docked card's top edge has ${fade.backgroundImage} over ${fade.height}`);
    const kind = dock.querySelector(":scope > .kind-label");
    if (kind && Math.abs(rect(kind).top - rect(dock).top) > 0.5) fails.push(`layer: the docked label is not at the layer's top (${(rect(kind).top - rect(dock).top).toFixed(1)} px)`);
  }
  const under = getComputedStyle(composer, "::after");
  if (!under.backgroundImage.includes("gradient") || parseFloat(under.top) > -12) fails.push(`fade: the composer's top edge has ${under.backgroundImage} ${under.top}`);
  const pinned = (el: Element) => el.matches(".agent-talk-form, .item-card.is-docked, .talk-dock > .kind-label, .talk-jump");
  const boxes = [...document.querySelectorAll(".talk-group.is-agent .talk-turn.is-agent .md > *, .steps, .kind-label, .talk-time, .talk-group.is-mine .talk-bubble, .item-card, .talk-day, .agent-talk-form, .talk-jump, .talk-group.is-agent > .mark, .talk-name")]
    .filter((el) => drawn(el) && (pinned(el) || (rect(el).bottom > view.top + 1 && rect(el).top < view.bottom - 1)))
    .map((el) => { const b = rect(el), fixed = pinned(el); return { el: label(el), fixed, x: b.left, r: b.right, y: fixed ? b.top : Math.max(b.top, view.top), b: fixed ? b.bottom : Math.min(b.bottom, view.bottom) }; });
  for (let i = 0; i < boxes.length; i += 1) for (let j = i + 1; j < boxes.length; j += 1) {
    const A = boxes[i], B = boxes[j], ox = Math.min(A.r, B.r) - Math.max(A.x, B.x), oy = Math.min(A.b, B.b) - Math.max(A.y, B.y);
    if (ox > 0.5 && oy > 0.5 && !(scrolled && A.fixed !== B.fixed)) fails.push(`overlap: ${A.el} x ${B.el} (${ox.toFixed(0)}x${oy.toFixed(0)})`);
  }
  return { fails, agent: agent.length, boxes: boxes.length, gap, column: c.width };
}

async function openLayout(page: Page, panel: boolean): Promise<void> {
  await gotoSynthetic(page, `#/talk/ag-1${panel ? "/me" : ""}`, "&chat=layout", null);
  await expect(page.locator(".item-card.is-docked")).toBeVisible();
  if (panel) await expect(page.getByTestId("side-head")).toBeVisible();
  await settledAnimations(page);
  const scroller = page.locator((page.viewportSize()?.width ?? 0) < 900 ? ".phone-main" : ".agent-talk-turns");
  await expect.poll(() => scroller.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight))).toBeLessThanOrEqual(1);
}

test.describe("chat layout", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of SIZES) {
    for (const colorScheme of ["dark", "light"] as const) {
      for (const panel of [false, true]) {
        test(`${size.name} ${colorScheme} panel ${panel ? "open" : "closed"}: one column, one agent edge, no overlap, the approval card docked above the composer`, async ({ page }, info) => {
          // lina#828 diagnostic only (branch test/828-diag, never merged): the same extra sheet in both conditions, which
          // takes every backdrop filter away only when DIAG_BLUR is off.
          const blur = process.env.DIAG_BLUR === "off" ? "off" : "default";
          await page.addInitScript((off) => {
            const sheet = new CSSStyleSheet();
            sheet.replaceSync(off ? "*, *::before, *::after { -webkit-backdrop-filter: none !important; backdrop-filter: none !important; }" : "html { --diag-828: 1; }");
            document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
          }, blur === "off");
          // lina#828 diagnostic only (branch test/828-diag, never merged): frame, scroll and button times after the scroll.
          await page.addInitScript(() => {
            const w = window as unknown as { rec: { raf: number[]; scroll: number[]; jump: number } };
            w.rec = { raf: [], scroll: [], jump: -1 };
            const raf = (t: number) => { w.rec.raf.push(Math.round(t)); (window as unknown as { wall: number[] }).wall.push(performance.timeOrigin + t); requestAnimationFrame(raf); };
            (window as unknown as { wall: number[] }).wall = []; requestAnimationFrame(raf);
            document.addEventListener("scroll", () => w.rec.scroll.push(Math.round(performance.now())), true);
            new MutationObserver(() => { if (w.rec.jump < 0 && document.querySelector('[data-testid="talk-jump"]')) w.rec.jump = Math.round(performance.now()); })
              .observe(document, { childList: true, subtree: true });
          });
          const mark: Record<string, number> = { body: Date.now() };
          await page.setViewportSize(size.viewport);
          await page.emulateMedia({ colorScheme });
          mark.open = Date.now();
          await openLayout(page, panel);
          mark.opened = Date.now();
          const m = await page.evaluate(measure, false);
          mark.shot = Date.now();
          await page.screenshot({ path: info.outputPath(`chat-${size.name}-${colorScheme}-${panel ? "panel" : "closed"}.png`) });
          // Read up to the start: the thread passes under the docked card and the composer, which is the only overlap allowed.
          mark.shotDone = Date.now();
          const style = await page.evaluate(() => {
            const on = (v: string | undefined) => !!v && v !== "none";
            const els = [...document.querySelectorAll("*")].filter((el) => { const s = getComputedStyle(el) as CSSStyleDeclaration & { webkitBackdropFilter?: string }; return on(s.backdropFilter) || on(s.webkitBackdropFilter); });
            const kind = (el: Element) => (el.classList.contains("glass") ? "glass" : el.classList.contains("sidebar") ? "sidebar" : el.classList.contains("bottombar") ? "bottombar" : "other");
            const glass = [...document.querySelectorAll(".glass")];
            return { filtered: els.length, kinds: els.map(kind).sort(), glassDrawn: glass.filter((el) => el.getClientRects().length > 0).length, sample: els.length ? (getComputedStyle(els[0]) as CSSStyleDeclaration & { webkitBackdropFilter?: string }).webkitBackdropFilter ?? "" : "none" };
          });
          console.log(`STYLE828 ${info.project.name} ${size.name} ${colorScheme} ${panel ? "open" : "closed"} ${blur} ${JSON.stringify(style)}`);
          await page.evaluate(() => { (window as unknown as { rec: { jump: number } }).rec.jump = -1; });
          const at = Date.now();
          const sent = await page.locator((size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns")).evaluate((el) => { const t = performance.now(); el.scrollTo({ top: 0, behavior: "instant" }); return Math.round(t); });
          const read = (t: number) => page.evaluate((t0) => {
            const r = (window as unknown as { rec: { raf: number[]; scroll: number[]; jump: number } }).rec;
            const after = r.raf.filter((x) => x >= t0);
            return { now: Math.round(performance.now()) - t0, scroll: r.scroll.filter((x) => x >= t0).map((x) => x - t0), jump: r.jump > 0 ? r.jump - t0 : -1, raf: after.slice(0, 6).map((x) => x - t0), rafCount: after.length, lastRafBefore: t0 - Math.max(0, ...r.raf.filter((x) => x < t0)) };
          }, t);
          const label = `${info.project.name} ${size.name} ${colorScheme} ${panel ? "open" : "closed"}`;
          // Read up, the button back to the latest joins the floating layer and is measured with it.
          const timeline = async () => {
              const tl = await page.evaluate(() => {
                const w = window as unknown as { wall: number[]; rec: { scroll: number[] } };
                const nav = performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming | undefined;
                const fcp = performance.getEntriesByName("first-contentful-paint")[0];
                const o = performance.timeOrigin;
                return { origin: o, wall: w.wall, scroll: w.rec.scroll.map((x) => o + x), dcl: nav ? o + nav.domContentLoadedEventEnd : null, load: nav ? o + nav.loadEventEnd : null, fcp: fcp ? o + fcp.startTime : null };
              });
              const z = mark.body, r = (x: number | null) => (x === null ? null : Math.round(x - z));
              const gaps: [number, number][] = [];
              for (let i = 1; i < tl.wall.length; i += 1) if (tl.wall[i] - tl.wall[i - 1] > 60) gaps.push([r(tl.wall[i - 1])!, r(tl.wall[i])!]);
              console.log(`TL828 ${info.project.name} ${size.name} ${colorScheme} ${panel ? "open" : "closed"} ${JSON.stringify({
                bodyEpoch: z, marks: Object.fromEntries(Object.entries(mark).map(([k, v]) => [k, r(v)])),
                page: { origin: r(tl.origin), dcl: r(tl.dcl), load: r(tl.load), fcp: r(tl.fcp), firstFrame: r(tl.wall[0] ?? null), frames: tl.wall.length },
                scrollSent: r(tl.origin + sent), scrollEvent: r(tl.scroll.find((x) => x >= tl.origin + sent) ?? null), gaps })}`);
          };
          try {
            await expect(page.getByTestId("talk-jump")).toBeVisible();
            mark.jumpSeen = Date.now();
            await timeline();
            console.log(`DIAG828 pass ${label} ${JSON.stringify({ at, ...(await read(sent)) })}`);
          } catch (e) {
            console.log(`DIAG828 FAIL ${label} ${JSON.stringify({ at, ...(await read(sent)) })}`);
            await expect.poll(() => page.evaluate(() => (window as unknown as { rec: { jump: number } }).rec.jump), { timeout: 8_000 }).toBeGreaterThan(0).catch(() => {});
            console.log(`DIAG828 LATE ${label} ${JSON.stringify({ at, ...(await read(sent)) })}`);
            mark.jumpSeen = Date.now();
            await timeline();
            await page.screenshot({ path: info.outputPath("diag-after-fail.png") });
            console.log(`DIAG828 SHOT ${label} ${JSON.stringify({ at, ...(await read(sent)) })}`);
            throw e;
          }
          await settledAnimations(page);
          const top = await page.evaluate(measure, true);
          await page.screenshot({ path: info.outputPath(`chat-${size.name}-${colorScheme}-${panel ? "panel" : "closed"}-top.png`) });
          expect(m.fails).toEqual([]);
          expect(top.fails).toEqual([]);
          expect(m.agent).toBeGreaterThanOrEqual(8);
          expect(m.column).toBeLessThanOrEqual(760);
        });
      }
    }
  }
});

test.describe("reading up while the thread changes size (lina#745)", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of [SIZES[0], SIZES[2]]) {
    test(`${size.name}: a size change that lands before the scroll event does not pull the owner back to the bottom`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      const scroller = size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns";
      const after = await page.locator(scroller).evaluate(async (el) => {
        const frame = () => new Promise((done) => requestAnimationFrame(() => done(null)));
        // Hold the scroll events back: a capture listener on the window runs before the chat's own on the document.
        let held = 0;
        const hold = (event: Event) => { held += 1; event.stopImmediatePropagation(); };
        window.addEventListener("scroll", hold, true);
        el.scrollTo({ top: 0, behavior: "instant" });
        // A size change of the thread (a font that loads, an image) is handled first.
        const thread = document.querySelector<HTMLElement>("ol.talk")!;
        thread.style.minHeight = `${thread.getBoundingClientRect().height + 24}px`;
        await frame(); await frame(); await frame();
        const sized = el.scrollTop;
        // Then the scroll event comes.
        window.removeEventListener("scroll", hold, true);
        el.dispatchEvent(new Event("scroll"));
        await frame();
        thread.style.minHeight = "";
        await frame(); await frame();
        return { held, sized, top: el.scrollTop };
      });
      expect(after.held, "the scroll event was held back").toBeGreaterThan(0);
      expect(after.sized, JSON.stringify(after)).toBeLessThanOrEqual(30);
      expect(after.top, JSON.stringify(after)).toBeLessThanOrEqual(30);
      await expect(page.getByTestId("talk-jump")).toBeVisible();
    });
  }
});

test.describe("phone screen change and arrivals (lina#665)", () => {
  test.use({ serviceWorkers: "block" });

  test("a push into a chat moves the phone screen sideways only", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await gotoSynthetic(page, "#/talk");
    const row = page.locator('a[href^="#/talk/ag-"]').first();
    await expect(row).toBeVisible();
    const samples = await row.evaluate(async (link) => {
      const matrix = (pseudo: string) => { const v = /matrix\(([^)]+)\)/.exec(getComputedStyle(document.documentElement, pseudo).transform); return v ? v[1].split(",").map(Number) : null; };
      (link as HTMLElement).click();
      const out: { group: number[] | null; next: number[] | null }[] = [];
      for (const t0 = performance.now(); performance.now() - t0 < 500;) {
        await new Promise((r) => requestAnimationFrame(r));
        out.push({ group: matrix("::view-transition-group(phone-screen)"), next: matrix("::view-transition-new(phone-screen)") });
      }
      return out;
    });
    await expect(page).toHaveURL(/#\/talk\/ag-/);
    expect(Math.max(0, ...samples.map((s) => Math.abs(s.group?.[5] ?? 0)))).toBeLessThanOrEqual(0.5);
    expect(samples.some((s) => Math.abs(s.next?.[4] ?? 0) > 1), "the new screen slid in from the side").toBe(true);
  });

  for (const size of [SIZES[0], SIZES[2]]) {
    test(`${size.name}: what is already in the history does not play an arrival when the chat opens; a reply that comes in does`, async ({ page }) => {
      await page.addInitScript(() => {
        const seen: string[] = [];
        (window as unknown as { __arrivals: string[] }).__arrivals = seen;
        document.addEventListener("animationstart", (event) => { const el = event.target as Element; if (el.matches?.(".talk-turn, .talk-card")) seen.push(`${event.animationName} ${el.className}`); }, true);
      });
      const arrivals = () => page.evaluate(() => (window as unknown as { __arrivals: string[] }).__arrivals.splice(0));
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      expect(await arrivals()).toEqual([]);
      const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
      await field.fill("오늘 밤 결과도 알려 줘요.");
      await field.press("Enter");
      await expect(page.locator(".talk-turn.is-agent.is-arrived")).toHaveCount(1, { timeout: 10_000 });
      expect((await arrivals()).length).toBeGreaterThan(0);
      await page.evaluate(() => { location.hash = "#/todos"; });
      await expect(page.getByTestId("agent-talk")).toHaveCount(0);
      await arrivals();
      await page.evaluate(() => { location.hash = "#/talk/ag-1"; });
      await expect(page.locator(".item-card.is-docked")).toBeVisible();
      await settledAnimations(page);
      expect(await arrivals()).toEqual([]);
      await expect(page.locator(".is-arrived")).toHaveCount(0);
      // Leave while a reply is still coming and come back after it ended: it is history by then and does not play either.
      await field.fill("메일 백업도 다시 확인해 줘요.");
      await field.press("Enter");
      await expect(page.getByTestId("talk-mine").last()).toHaveText("메일 백업도 다시 확인해 줘요.");
      await page.evaluate(() => { location.hash = "#/todos"; });
      await expect(page.getByTestId("agent-talk")).toHaveCount(0);
      await page.waitForTimeout(4_000);
      await arrivals();
      await page.evaluate(() => { location.hash = "#/talk/ag-1"; });
      await expect(page.getByTestId("talk-mine").last()).toHaveText("메일 백업도 다시 확인해 줘요.");
      await expect(page.getByTestId("talk-live")).toHaveCount(0);
      await settledAnimations(page);
      expect(await arrivals()).toEqual([]);
    });
  }
});

test.describe("agent parts (lina#668)", () => {
  test.use({ serviceWorkers: "block" });
  // On a phone the synthetic reply wraps, so its words are taller than the typing dots they replace and the window moves.
  for (const size of [SIZES[2]]) {
    test(`${size.name}: when a reply's words show at the end, the window glides down to them and ends at the bottom`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      const scroller = size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns";
      await page.evaluate((selector) => {
        const el = document.querySelector(selector)!, seen: { at: number; top: number }[] = [], marks: { words?: number } = {};
        Object.assign(window, { __glide: { seen, marks } });
        el.addEventListener("scroll", () => seen.push({ at: performance.now(), top: el.scrollTop }));
        new MutationObserver(() => { if (marks.words === undefined && el.querySelector(".talk")?.textContent?.includes("알려 드릴게요.")) Object.assign(marks, { words: performance.now(), top: el.scrollTop }); }).observe(el, { subtree: true, childList: true, characterData: true });
      }, scroller);
      const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
      await field.fill("오늘 밤 결과도 알려 줘요.");
      await field.press("Enter");
      await expect(page.getByTestId("talk-reply").last()).toContainText("알려 드릴게요.", { timeout: 10_000 });
      await expect.poll(() => page.locator(scroller).evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight))).toBeLessThanOrEqual(1);
      const glide = await page.evaluate(() => { const { seen, marks } = (window as unknown as { __glide: { seen: { at: number; top: number }[]; marks: { words: number } } }).__glide; return { tops: seen.filter((s) => s.at >= marks.words).map((s) => s.top), from: (marks as unknown as { top: number }).top }; });
      // A pin moves in one step; the spring passes through the frames between.
      expect((glide.tops.at(-1) ?? glide.from) - glide.from, "the words needed the window to move").toBeGreaterThan(8);
      expect(glide.tops.length, `scroll steps after the words showed: ${JSON.stringify(glide)}`).toBeGreaterThanOrEqual(3);
      expect(glide.tops.every((top, i) => i === 0 || top >= glide.tops[i - 1])).toBe(true);
    });
  }
  for (const size of [SIZES[1], SIZES[2]]) {
    for (const colorScheme of ["light", "dark"] as const) {
      test(`${size.name} ${colorScheme}: a search and a page read open to what they found, one line per page (lina#686)`, async ({ page }, info) => {
        await page.setViewportSize(size.viewport);
        await page.emulateMedia({ colorScheme });
        await openLayout(page, false);
        const steps = page.getByTestId("talk-reply").filter({ hasText: "결과는 가족 메일로 보낼게요." }).getByTestId("tool-steps");
        await steps.scrollIntoViewIfNeeded();
        await expect(steps.getByTestId("step-found")).toHaveCount(0);
        await steps.getByRole("button").click();
        const found = steps.getByTestId("step-found");
        await expect(found).toHaveCount(2);
        // At most three pages, each its site and title; a page read, which has no title, shows where a redirect took it.
        await expect(found.first().locator("li")).toHaveText(["restic.readthedocs.io · Troubleshooting - restic documentation", "forum.restic.net · Retry a failed backup", "example.com · restic check and prune on a schedule"]);
        await expect(found.last().locator("li")).toHaveText(["restic.readthedocs.io/en/stable/045_working_with_repos.html"]);
        // Plain text, never a link, and each one line inside the column.
        await expect(found.locator("a")).toHaveCount(0);
        const lines = await found.locator("li").evaluateAll((items) => items.map((li) => ({ tall: li.getBoundingClientRect().height, right: li.getBoundingClientRect().right, edge: li.closest(".steps")!.getBoundingClientRect().right })));
        for (const line of lines) {
          expect(line.tall).toBeLessThanOrEqual(19);
          expect(line.right).toBeLessThanOrEqual(line.edge);
        }
        await steps.screenshot({ path: info.outputPath(`found-${size.name}-${colorScheme}.png`) });
      });
      test(`${size.name} ${colorScheme}: steps from the history, a kind label 8 px above what it labels, code and question chips`, async ({ page, browserName }, info) => {
        await page.setViewportSize(size.viewport);
        await page.emulateMedia({ colorScheme });
        await openLayout(page, false);
        const labelled = page.getByTestId("talk-reply").filter({ has: page.getByTestId("kind-label") });
        await labelled.scrollIntoViewIfNeeded();
        const [label, steps] = [labelled.getByTestId("kind-label"), labelled.getByTestId("tool-steps")];
        await expect(label).toHaveText("처리하기");
        const gap = await labelled.evaluate((turn) => turn.querySelector("[data-testid=tool-steps]")!.getBoundingClientRect().top - turn.querySelector("[data-testid=kind-label]")!.getBoundingClientRect().bottom);
        expect(gap).toBeCloseTo(8, 0);
        // One step stored with the reply: one line, its name, input and time, nothing to open.
        await expect(steps).toHaveClass(/is-one/);
        await expect(steps).toContainText("명령 실행");
        await expect(steps).toContainText("restic snapshots --latest 3");
        await expect(steps).toContainText("0.9초");
        // The plain answer above carries no label, and its three steps open to one row each, the failed one marked.
        const answer = page.getByTestId("talk-reply").filter({ hasText: "세 개 중 두 개는 정상이에요." });
        await expect(answer.getByTestId("kind-label")).toHaveCount(0);
        const many = answer.getByTestId("tool-steps");
        await expect(many.getByRole("button")).toHaveAttribute("aria-expanded", "false");
        await many.getByRole("button").click();
        await expect(many.locator(".step")).toHaveCount(3);
        await expect(many.locator(".step.is-failed")).toHaveCount(1);
        // The code block: its language, numbered lines, and the numbers are not part of the text.
        const code = labelled.getByTestId("code-block");
        await expect(code.locator(".code-lang")).not.toBeEmpty();
        const lines = await code.locator(".code-line").count();
        expect(lines).toBeGreaterThan(1);
        expect(await code.locator("pre").evaluate((pre) => (pre as HTMLElement).innerText.split("\n")[0])).not.toMatch(/^\s*1/);
        if (browserName === "chromium") {
          await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
          await code.getByRole("button", { name: "복사" }).click();
          await expect(code.getByRole("button", { name: "복사됨" })).toBeVisible();
          expect((await page.evaluate(() => navigator.clipboard.readText())).split("\n")).toHaveLength(lines);
        }
        // The question's options are round chips, the recommended one first with its star.
        const chips = page.locator(".talk-card .item-card.is-question:not(.is-approval) .item-card-tile");
        await expect(chips.first().locator(".item-card-star")).toBeVisible();
        await expect(chips.nth(1).locator(".item-card-star")).toBeHidden();
        // The docked approval keeps its label above it.
        await expect(page.getByTestId("talk-dock").getByTestId("kind-label")).toHaveText("처리하기");
        await labelled.scrollIntoViewIfNeeded();
        await page.screenshot({ path: info.outputPath(`parts-${size.name}-${colorScheme}.png`) });
      });
    }
  }
});

test.describe("glass on the floating layer (lina#669)", () => {
  test.use({ serviceWorkers: "block" });
  const PANES = [".agent-talk-form", ".item-card.is-docked"] as const;

  async function openScrolled(page: Page, size: (typeof SIZES)[number], colorScheme: "light" | "dark") {
    await page.setViewportSize(size.viewport);
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/talk/ag-1", "&chat=long", null);
    await expect(page.locator(".item-card.is-docked")).toBeVisible();
    await settledAnimations(page);
    // Read up a little, so the chat's words, tables and code pass behind both panes.
    await page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns").evaluate((el) => { el.scrollTop = el.scrollHeight - el.clientHeight - 900; });
  }

  /** What the panes draw: their filter, and how far text behind a pane stands out from it next to the pane's own text. */
  function readPanes(panes: readonly string[]) {
    // A colour as computed, `rgb(...)`, `rgba(...)` or `color(srgb r g b / a)`, as 0..1 channels and alpha.
    const parse = (value: string) => {
      const n = (value.match(/[\d.]+/g) ?? []).map(Number), srgb = value.startsWith("color(");
      const [r, g, b] = srgb ? n.slice(0, 3) : n.slice(0, 3).map((c) => c / 255);
      return { r, g, b, a: n.length > 3 ? n[3] : 1 };
    };
    const over = (top: ReturnType<typeof parse>, under: ReturnType<typeof parse>) => ({ r: top.r * top.a + under.r * (1 - top.a), g: top.g * top.a + under.g * (1 - top.a), b: top.b * top.a + under.b * (1 - top.a), a: 1 });
    const lum = (c: ReturnType<typeof parse>) => { const f = (v: number) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4); return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b); };
    const ratio = (x: ReturnType<typeof parse>, y: ReturnType<typeof parse>) => { const [l1, l2] = [lum(x), lum(y)].sort((p, q) => q - p); return (l1 + 0.05) / (l2 + 0.05); };
    const probe = document.querySelector(".agent-talk")!.appendChild(document.createElement("i"));
    probe.style.background = "var(--chat-page)";
    const ground = parse(getComputedStyle(probe).backgroundColor);
    probe.remove();
    const words = parse(getComputedStyle(document.querySelector(".talk-group.is-agent .talk-bubble")!).color);
    // The faintest words of the composer's own: its progress row.
    const faintest = parse(getComputedStyle(document.querySelector(".agent-talk-form > .doing-line")!).color);
    return panes.map((selector) => {
      const pane = document.querySelector(selector)!, cs = getComputedStyle(pane);
      const tint = parse(selector === ".agent-talk-form" ? getComputedStyle(pane, "::before").backgroundColor : cs.backgroundColor);
      return {
        selector, filter: cs.backdropFilter, tintAlpha: tint.a, rim: getComputedStyle(pane.querySelector(".glass-rim")!).display,
        // Without any blur (a browser that draws none), text behind the pane through its tint, and the composer's progress row.
        behind: +ratio(over(tint, words), over(tint, ground)).toFixed(2), own: +ratio(over(faintest, over(tint, ground)), over(tint, ground)).toFixed(2),
        refraction: /url\(/.test(cs.backdropFilter) && document.querySelector(`${selector} .glass-defs feDisplacementMap`) !== null,
      };
    });
  }

  for (const size of [SIZES[0], SIZES[2]]) {
    for (const colorScheme of ["light", "dark"] as const) {
      test(`${size.name} ${colorScheme}: the composer and the docked card are glass, and text behind them never competes with their own`, async ({ page, browserName }, info) => {
        await openScrolled(page, size, colorScheme);
        await expect.poll(() => page.evaluate(readPanes, PANES).then((all) => all.every((p) => !p.refraction) === (browserName !== "chromium"))).toBe(true);
        const panes = await page.evaluate(readPanes, PANES);
        await page.screenshot({ path: info.outputPath(`glass-${size.name}-${colorScheme}.png`) });
        for (const p of panes) {
          expect(p.filter, p.selector).toMatch(/blur\(\d+px\)/);
          expect(p.rim, p.selector).not.toBe("none");
          // Chromium bends the backdrop at the edges; WebKit (Safari, iPhone) takes no SVG filter there and keeps the blur.
          expect(p.refraction, p.selector).toBe(browserName === "chromium");
          // Even before any blur, words behind the tint stand at most 1.5:1 from the pane, under half of the progress row's.
          expect(p.behind, `${p.selector} ${JSON.stringify(p)}`).toBeLessThanOrEqual(1.5);
          expect(p.behind * 2, `${p.selector} ${JSON.stringify(p)}`).toBeLessThanOrEqual(p.own);
        }
        // Nothing else in the window is glass.
        expect(await page.locator(".glass").count()).toBe(2);
      });
    }
  }

  test("more contrast, and in Chromium reduced transparency, turn the glass into the solid surface", async ({ page, browserName }) => {
    await page.emulateMedia({ contrast: "more" });
    await openScrolled(page, SIZES[1], "light");
    const solid = (panes: Awaited<ReturnType<typeof readPanes>>) => panes.every((p) => p.filter === "none" && p.tintAlpha === 1 && p.rim === "none");
    expect(solid(await page.evaluate(readPanes, PANES))).toBe(true);
    if (browserName !== "chromium") return;
    await page.emulateMedia({ contrast: "no-preference" });
    expect(solid(await page.evaluate(readPanes, PANES))).toBe(false);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-transparency", value: "reduce" }] });
    expect(solid(await page.evaluate(readPanes, PANES))).toBe(true);
  });
});
