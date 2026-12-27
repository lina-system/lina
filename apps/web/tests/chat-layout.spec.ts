import { writeFileSync } from "node:fs";
import { expect, test, type Page } from "@playwright/test";
import { type AgentTalkHistory, type CoreReportSummary, routePath, talkPath } from "../../client/src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";
import { drawnContrast, eventSocket, gotoSynthetic, LIST_ROUTES, serveCore, settledAnimations } from "./helpers";
import { longTalk } from "./long-talk";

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
  const agent = [...document.querySelectorAll(".talk-group.is-agent .talk-turn.is-agent .md > *, .talk-group.is-agent .steps, .talk-group.is-agent .kind-label, .talk-card > *, .talk-dock > *")].filter(drawn);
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
    if (Math.abs(gap - 12) > 0.5) fails.push(`gap: approval to composer ${gap}`);
  } else fails.push("no docked approval card");
  // The controls: the docked card with its label, the composer and the button back to the latest. Nothing of the thread
  // shows through any of their parts and none of them overlaps another. On a phone they float: the top edge fades what
  // passes under it and the label sits inside the layer with 8 px of it above. On a wide window they stand under the
  // thread, which ends 8 px above them, and the composer keeps 22 px to the pane's bottom (docs/design/chat.md, Composer).
  const layer = phone && pane.hasAttribute("inert") ? '[data-testid="side-panel"][data-form="page"]' : ".talk-dock, .agent-talk-form, .talk-jump";
  for (const el of document.querySelectorAll(".talk-dock, .talk-dock > *, .agent-talk-form, .talk-jump")) {
    if (!drawn(el)) continue;
    const b = rect(el);
    if (el.matches(".talk-jump")) {
      if (b.top < view.top - 0.5) fails.push(`jump above chat by ${(view.top - b.top).toFixed(1)} px`);
      const controls = document.querySelector(".talk-dock") ?? composer;
      if (Math.abs(rect(controls).top - b.bottom - 8) > 0.5) fails.push(`gap: jump to controls ${(rect(controls).top - b.bottom).toFixed(1)}`);
    }
    for (const fx of [0.25, 0.5, 0.75]) for (const fy of [0.25, 0.5, 0.75]) {
      const x = b.left + b.width * fx, y = b.top + b.height * fy, at = document.elementFromPoint(x, y);
      if (y >= 0 && y < innerHeight && !at?.closest(layer)) fails.push(`layer: ${label(el)} shows ${at ? label(at) : "nothing"} at ${x.toFixed(0)},${y.toFixed(0)}`);
    }
  }
  const dock = document.querySelector(".talk-dock");
  if (dock) {
    const kind = dock.querySelector(".kind-label");
    if (kind && (!docked?.contains(kind) || rect(kind).top - rect(dock).top < 8)) fails.push("layer: the label needs 8 px inside the approval card");
  }
  if (phone) {
    if (dock) {
      const fade = getComputedStyle(dock, "::before");
      // The band above the dock: a fade of at least 12 px that ends in 8 px of the page, so the label never meets the cut.
      const [band, stop] = [parseFloat(fade.height), parseFloat(/\)\s+([\d.]+)px\)$/.exec(fade.backgroundImage)?.[1] ?? "NaN")];
      if (!fade.backgroundImage.includes("gradient") || !(stop >= 12) || band - stop < 8 - 0.5) fails.push(`fade: the docked card's top edge has ${fade.backgroundImage} over ${fade.height}`);
    }
    const under = getComputedStyle(composer, "::after");
    if (!under.backgroundImage.includes("gradient") || parseFloat(under.top) > -12) fails.push(`fade: the composer's top edge has ${under.backgroundImage} ${under.top}`);
  } else {
    const controls = rect(document.querySelector(".talk-controls")!);
    if (Math.abs(controls.top - view.bottom - 8) > 0.5) fails.push(`thread: it ends ${(controls.top - view.bottom).toFixed(1)} px above the controls`);
    if (Math.abs(p.bottom - k.bottom - 22) > 0.5) fails.push(`below: the composer is ${(p.bottom - k.bottom).toFixed(1)} px above the pane's bottom`);
  }
  const pinned = (el: Element) => el.matches(".agent-talk-form, .item-card.is-docked, .talk-dock .kind-label, .talk-jump");
  const boxes = [...document.querySelectorAll(".talk-group.is-agent .talk-turn.is-agent .md > *, .steps, .kind-label, .talk-time, .talk-reply-button, .talk-group.is-mine .talk-bubble, .item-card, .talk-day, .agent-talk-form, .talk-jump, .talk-group.is-agent > .mark, .talk-name")]
    .filter((el) => drawn(el) && (pinned(el) || (rect(el).bottom > view.top + 1 && rect(el).top < view.bottom - 1)))
    .map((el) => { const b = rect(el), fixed = pinned(el); return { node: el, el: label(el), fixed, x: b.left, r: b.right, y: fixed ? b.top : Math.max(b.top, view.top), b: fixed ? b.bottom : Math.min(b.bottom, view.bottom) }; });
  for (let i = 0; i < boxes.length; i += 1) for (let j = i + 1; j < boxes.length; j += 1) {
    const A = boxes[i], B = boxes[j], ox = Math.min(A.r, B.r) - Math.max(A.x, B.x), oy = Math.min(A.b, B.b) - Math.max(A.y, B.y);
    if (A.node === docked && B.node.matches(".kind-label") && docked.contains(B.node)) continue;
    if (ox > 0.5 && oy > 0.5 && !(scrolled && A.fixed !== B.fixed)) fails.push(`overlap: ${A.el} x ${B.el} (${ox.toFixed(0)}x${oy.toFixed(0)})`);
  }
  if (!scrolled) (window as JumpWindow).jumpTrace?.beforeCapture();
  return { fails, agent: agent.length, boxes: boxes.length, gap, column: c.width };
}

async function openLayout(page: Page, panel: boolean): Promise<void> {
  await gotoSynthetic(page, `#/talk/ag-1${panel ? "/me" : ""}`, "&chat=layout", null);
  if (!panel || page.viewportSize()!.width >= 1280) await expect(page.locator(".item-card.is-docked")).toBeVisible();
  if (panel) await expect(page.getByTestId("side-head")).toBeVisible();
  await settledAnimations(page);
  const scroller = page.locator((page.viewportSize()?.width ?? 0) < 900 ? ".phone-main" : ".agent-talk-turns");
  // The approval card makes the controls taller before the browser reports that size and the app makes room for it. Until
  // then the thread can stand at its end with its last lines under the card, so the end counts only with that room made.
  await expect.poll(() => scroller.evaluate((el) => {
    const controls = document.querySelector<HTMLElement>(".talk-controls"), room = document.documentElement.style.getPropertyValue("--chat-controls-height");
    return controls && room === `${controls.offsetHeight}px` ? Math.round(el.scrollHeight - el.scrollTop - el.clientHeight) : Infinity;
  })).toBeLessThanOrEqual(1);
}

type JumpWindow = typeof window & { jumpTrace: ReturnType<typeof traceJump> };

// CI publishes test-results. Keep page content and network data out of the timeline.
function traceJump() {
  let layoutFrameAt: number | null = null;
  let beforeCaptureAt: number | null = null;
  let measureFrameAt: number | null = null;
  const events: { at: number; event: string; top: number; height: number; viewport: number; present: boolean; visible: boolean }[] = [];
  function record(event: "layout" | "scroll" | "button" | "failure") {
    const pane = document.querySelector(".agent-talk-turns");
    if (!pane) return;
    const button = document.querySelector('[data-testid="talk-jump"]');
    const rect = button?.getBoundingClientRect();
    const visible = !!button && !!rect && rect.width > 0 && rect.height > 0 && getComputedStyle(button).visibility === "visible";
    events.push({ at: performance.now(), event, top: pane.scrollTop, height: pane.scrollHeight, viewport: pane.clientHeight, present: !!button, visible });
    if (event === "layout") requestAnimationFrame(() => { layoutFrameAt = performance.now(); });
  }
  document.addEventListener("scroll", e => {
    if (e.target instanceof Element && e.target.matches(".agent-talk-turns")) record("scroll");
  }, true);
  new MutationObserver(() => {
    if (!events.length) record("layout");
    else if (events.at(-1)?.present !== !!document.querySelector('[data-testid="talk-jump"]')) record("button");
  }).observe(document, { childList: true, subtree: true });
  const sample = () => ({ at: performance.now(), visibility: document.visibilityState });
  let frame: ReturnType<typeof sample> | null = null;
  let timer: ReturnType<typeof sample> | null = null;
  const trace = Object.freeze({
    beforeCapture() {
      beforeCaptureAt = performance.now();
      requestAnimationFrame(() => { measureFrameAt = performance.now(); });
    },
    afterScroll() {
      requestAnimationFrame(() => { frame = sample(); });
      setTimeout(() => { timer = sample(); }, 0);
      return measureFrameAt;
    },
    read() {
      record("failure");
      return { events, layoutFrameAt, beforeCaptureAt, measureFrameAt, frame, timer };
    },
  });
  Object.defineProperty(window, "jumpTrace", { value: trace });
  return trace;
}

test.describe("chat layout", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of SIZES) {
    for (const colorScheme of ["dark", "light"] as const) {
      for (const panel of [false, true]) {
        test(`${size.name} ${colorScheme} panel ${panel ? "open" : "closed"}: one column, one agent edge, no overlap, the approval card docked above the composer`, async ({ page }, info) => {
          const trace = info.project.name === "layout-webkit" && size.name === "1440" && colorScheme === "dark" && !panel;
          if (trace) await page.addInitScript(traceJump);
          await page.setViewportSize(size.viewport);
          await page.emulateMedia({ colorScheme });
          await openLayout(page, panel);
          if (panel && size.viewport.width === 390) {
            // The phone panel is a full page. Check its coverage, then measure the chat after returning to it.
            const side = page.getByTestId("side-panel");
            await expect(side).toHaveAttribute("data-form", "page");
            await expect(page.locator(".phone-main")).toHaveAttribute("inert", "");
            expect(await side.boundingBox()).toEqual({ x: 0, y: 0, ...size.viewport });
            await expect(page.locator(".phone-main")).toBeHidden();
            await expect(page.locator(".agent-talk-form")).toBeHidden();
            await expect(page.getByTestId("side-body")).toBeVisible();
            const position = await page.locator(".phone-main").evaluate(el => el.scrollTop);
            await page.screenshot({ path: info.outputPath(`chat-${size.name}-${colorScheme}-covered.png`) });
            await side.getByTestId("side-close").click();
            await expect(page.locator(".phone-main")).toBeVisible();
            expect(await page.locator(".phone-main").evaluate(el => el.scrollTop)).toBe(position);
            await expect(side).toHaveCount(0);
            // The way back covers the page until its view transition ends, also before its animations have started.
            await expect(page.locator("html")).not.toHaveAttribute("data-nav", /.+/);
            await settledAnimations(page);
          }
          const m = await page.evaluate(measure, false);
          const capturePath = info.outputPath(`chat-${size.name}-${colorScheme}-${panel ? "panel" : "closed"}.png`);
          const captureStartedAt = trace ? performance.now() : undefined;
          await page.screenshot({ path: capturePath });
          const captureReturnedAt = trace ? performance.now() : undefined;
          // Read up to the start: the thread passes under the docked card and the composer, which is the only overlap allowed.
          const { scroll, eventTop } = await page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns").evaluate(async (el, trace) => {
            // WebKit can return the screenshot with the bottom layout's scroll event still pending (lina#828).
            await new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
            const topBefore = el.scrollTop;
            if (el.scrollHeight <= el.clientHeight || topBefore <= 0) throw new Error("Expected an overflowing thread scrolled down before reading up");
            // WebKit can update scrollTop seconds before Thread receives the scroll event that shows the button.
            const scrolled = new Promise<number>(resolve => {
              el.addEventListener("scroll", () => resolve(el.scrollTop), { once: true });
            });
            const requestedAt = performance.now();
            el.scrollTo({ top: 0, behavior: "instant" });
            const scroll = trace ? {
              topBefore, requestedAt, returnedAt: performance.now(), topAfter: el.scrollTop, visibility: document.visibilityState,
              frameBeforeScroll: (window as JumpWindow).jumpTrace.afterScroll(),
            } : undefined;
            return { scroll, eventTop: await scrolled };
          }, trace);
          const evaluateReturnedAt = trace ? performance.now() : undefined;
          // Read up, the button back to the latest joins the floating layer and is measured with it.
          const assertionStartedAt = trace ? performance.now() : undefined;
          try {
            expect(eventTop, "scroll event at the top before checking the button").toBe(0);
            await expect(page.getByTestId("talk-jump")).toBeVisible();
            if (scroll) expect(scroll.frameBeforeScroll, "the measured bottom layout reached a frame before scrolling up").not.toBeNull();
          } catch (error) {
            if (trace) {
              const caughtAt = performance.now();
              try {
                const observations = await page.evaluate(() => (window as JumpWindow).jumpTrace.read());
                const runner = { captureStartedAt, captureReturnedAt, evaluateReturnedAt, assertionStartedAt, caughtAt };
                writeFileSync(info.outputPath("jump-trace.json"), JSON.stringify({ page: { ...scroll, ...observations }, runner }));
              } catch {
                console.warn("Could not save the jump timeline.");
              }
            }
            throw error;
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

test("goals, chat and settings use Pretendard and only the five sizes and four weights", async ({ page }) => {
  for (const { viewport } of [SIZES[0], SIZES[2]]) {
    // Start each layout independently. A mounted wide shell redirects #/threads to the first chat.
    await page.goto("about:blank");
    await page.setViewportSize(viewport);
    const phone = viewport.width === 390;
    const sizes = phone ? ["13px", "14px", "15px", "16px", "18px"] : ["12px", "13px", "14px", "15px", "17px"];
    for (const [route, selector] of [["#/threads", ".goal-agent-name"], ["#/talk/ag-1", ".talk-bubble"], ["#/settings", ".settings-index .title"]]) {
      await gotoSynthetic(page, route, "", null);
      const sample = page.locator(selector).first();
      await expect(sample).toBeVisible();
      await settledAnimations(page);
      const type = await page.evaluate(async () => {
        await document.fonts.ready;
        const sizes = new Set<string>(), weights = new Set<string>(), families = new Set<string>();
        const fields = new Set<string>();
        for (const el of document.querySelectorAll<HTMLElement>("#app *")) {
          if (!el.getClientRects().length || el.closest(".visually-hidden")) continue;
          if (!el.matches("input, textarea, select") && ![...el.childNodes].some(n => n.nodeType === Node.TEXT_NODE && n.textContent?.trim())) continue;
          const style = getComputedStyle(el);
          if (style.visibility !== "visible") continue;
          sizes.add(style.fontSize);
          weights.add(style.fontWeight);
          families.add(style.fontFamily.split(",")[0].replace(/['"]/g, ""));
          if (el.matches("input, textarea, select")) fields.add(style.fontSize);
        }
        // check() alone also succeeds for a family missing from the stylesheet.
        const font = '400 15px "Pretendard Variable"', text = "대화 LINA";
        const faces = await document.fonts.load(font, text);
        return { sizes: [...sizes], weights: [...weights], families: [...families], fields: [...fields], loaded: faces.length > 0 && document.fonts.check(font, text) };
      });
      const label = `${viewport.width} ${route}`;
      expect(type.sizes.length, label).toBeLessThanOrEqual(5);
      expect(sizes, label).toEqual(expect.arrayContaining(type.sizes));
      expect(["400", "500", "600", "700"], label).toEqual(expect.arrayContaining(type.weights));
      expect(type.families, label).toEqual(["Pretendard Variable"]);
      expect(type.loaded, label).toBe(true);
      if (phone) expect(type.fields.every(size => parseFloat(size) >= 16), label).toBe(true);
      if (selector === ".talk-bubble") {
        await expect(page.locator(".talk-name").first()).toHaveCSS("font-size", sizes[1]);
        await expect(page.locator(".talk-name").first()).toHaveCSS("font-weight", "600");
        await expect(page.locator(".talk-time").first()).toHaveCSS("font-variant-numeric", "tabular-nums");
        await expect(page.locator(".talk-head > h1").first()).toHaveCSS("font-size", sizes[4]);
        await expect(page.locator(".talk-head > h1").first()).toHaveCSS("font-weight", "700");
        await expect(sample).toHaveCSS("font-size", sizes[3]);
      } else {
        if (selector === ".goal-agent-name") {
          await expect(sample).toHaveCSS("font-size", sizes[3]);
          await expect(sample).toHaveCSS("font-weight", "600");
        }
        const label = selector === ".goal-agent-name" ? page.locator(".goal-row:not(:has([aria-current])) .wrap-line").first() : sample;
        await expect(label).toHaveCSS("font-size", sizes[2]);
        await expect(label).toHaveCSS("font-weight", selector === ".goal-agent-name" ? "500" : "400");
        await expect(label).toHaveCSS("line-height", phone ? "21px" : "20px");
      }
    }
  }
});

test.describe("reading text and rhythm (docs/design/chat.md, Spacing)", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of SIZES) {
    test(`${size.name}: messages use the body rhythm, and a turn keeps the 16, 8 and 4 px steps`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      const m = await page.evaluate(() => {
        const box = (el: Element) => el.getBoundingClientRect();
        const read = (el: Element) => { const s = getComputedStyle(el); return { size: s.fontSize, tracking: s.letterSpacing, leading: Math.round(parseFloat(s.lineHeight) * 100) / 100 }; };
        const parts = [...document.querySelectorAll("ol.talk > li")];
        // A question followed by an answer with a tool step, and an answer followed by a card of its own.
        const at = parts.findIndex((li, i) => li.matches(".talk-group.is-mine") && !!parts[i + 1]?.matches(".talk-group.is-agent") && !!parts[i + 1].querySelector(".steps"));
        const carded = parts.findIndex((li, i) => li.matches(".talk-group.is-agent") && !!parts[i + 1]?.matches(".talk-card") && !parts[i + 1].querySelector(":scope > .kind-label"));
        const [mine, agent] = [parts[at], parts[at + 1]], by = agent.querySelector(".talk-by")!, steps = agent.querySelector(".steps")!, words = steps.parentElement!.querySelector(".talk-bubble")!;
        const gap = (above: Element, below: Element) => Math.round((box(below).top - box(above).bottom) * 100) / 100;
        return {
          question: read(mine.querySelector(".talk-bubble")!), answer: read(words.querySelector(".md > *")!), field: getComputedStyle(document.querySelector(".agent-talk-form textarea")!).fontSize,
          speaker: gap(mine, agent), nameRow: box(by).height, nameToStep: gap(by, steps), stepToWords: gap(steps, words), toCard: gap(parts[carded], parts[carded + 1]),
          timeBesideName: by.querySelector(".talk-name + .talk-time + .talk-reply-button") !== null && mine.querySelector(".talk-time, .talk-reply-button") === null,
        };
      });
      const text = size.viewport.width < 900
        ? { size: "16px", tracking: "-0.16px", leading: 26 }
        : { size: "15px", tracking: "-0.15px", leading: 24 };
      expect(m).toEqual({ question: text, answer: text, field: text.size, speaker: 16, nameRow: size.viewport.width === 390 ? 44 : 28, nameToStep: 4, stepToWords: 4, toCard: 8, timeBesideName: true });
    });
  }
});

test.describe("the agent's face, the gutter and the controls (docs/design/chat.md, One left edge, Composer, Approval card)", () => {
  test.use({ serviceWorkers: "block" });
  // The pane is 800 px in a 1152 px window and 1088 px in a 1440 px one: the face hangs from 856 px.
  for (const [width, hangs] of [[1152, false], [1440, true]] as const) {
    test(`${width}: the face ${hangs ? "hangs in the gutter beside a full column" : "stands at the start of the name row"}, and the column keeps 32 px to the pane`, async ({ page }) => {
      await page.setViewportSize({ width, height: 800 });
      await openLayout(page, false);
      const m = await page.evaluate(() => {
        const box = (selector: string, root: ParentNode = document) => root.querySelector(selector)!.getBoundingClientRect();
        const turns = document.querySelector<HTMLElement>(".agent-talk-turns")!, bar = (turns.offsetWidth - turns.clientWidth) / 2;
        const group = [...document.querySelectorAll(".talk-group.is-agent")].find((g) => g.querySelector(":scope > .mark")!.getClientRects().length > 0 && g.querySelector(".steps") !== null)!;
        const [column, pane] = [box("ol.talk"), turns.getBoundingClientRect()];
        const at = (selector: string) => Math.round((box(selector, group).left - column.left) * 10) / 10;
        return { gutter: Math.round((column.left - pane.left - bar) * 10) / 10, column: Math.round(column.width), room: Math.round(((pane.width - 2 * bar - column.width) / 2) * 10) / 10, face: at(":scope > .mark"), name: at(".talk-name"), steps: at(".steps"), words: at(".talk-bubble") };
      });
      // The face is 26 px and stands 8 px from the name: in the row the name starts 34 px in, in the gutter the face starts 34 px out.
      if (hangs) expect(m).toEqual({ gutter: m.room, column: 760, room: m.room, face: -34, name: 0, steps: 0, words: 0 });
      else expect(m).toEqual({ gutter: 32, column: m.column, room: 32, face: 0, name: 34, steps: 0, words: 0 });
      if (hangs) expect(m.room).toBeGreaterThanOrEqual(48);
    });
  }

  test("834: in a phone layout wider than the column, the controls are as wide as the column and stand under it", async ({ page }) => {
    await page.setViewportSize({ width: 834, height: 1112 });
    await openLayout(page, false);
    const m = await page.evaluate(() => {
      const box = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
      const [column, controls] = [box("ol.talk"), box(".talk-controls")];
      return { phone: document.querySelector(".stack") !== null, column: column.width, controls: controls.width, composer: box(".agent-talk-form").width, card: box(".item-card.is-docked").width, left: Math.round((controls.left - column.left) * 10) / 10 };
    });
    const width = 834 - 72 - 10 - 32; // Rail, outer mat and two 16px insets
    expect(m).toEqual({ phone: true, column: width, controls: width, composer: width, card: width, left: 0 });
  });

  test("390: choosing a goal for the next message leaves the thread at its end", async ({ page }) => {
    await page.setViewportSize(SIZES[2].viewport);
    await openLayout(page, false);
    // The window follows a size change in the frame after it, so each reading waits for that frame to be drawn.
    const read = () => page.evaluate(async () => {
      await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
      const main = document.querySelector(".phone-main")!;
      return { fromEnd: Math.round(main.scrollHeight - main.clientHeight - main.scrollTop), jump: document.querySelector("[data-testid=talk-jump]") !== null };
    });
    expect(await read()).toEqual({ fromEnd: 0, jump: false });
    await page.getByTestId("choose-goal").click();
    await page.getByTestId("goal-options").getByRole("button").first().click();
    await expect(page.locator(".talk-target")).toBeVisible();
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
    expect(await read()).toEqual({ fromEnd: 0, jump: false });
  });

  for (const size of SIZES) {
    test(`${size.name}: the composer's top line is ruled off, and its tools, field and send button ${size.viewport.width < 900 ? "stand in two rows, the field above" : "share one row"}`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await gotoSynthetic(page, "#/talk/ag-1", "", null);
      await expect(page.getByTestId("doing-line")).toBeVisible();
      const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
      await expect(field).toHaveAttribute("placeholder", "Pesk에게 메시지");
      const m = await page.evaluate(() => {
        const form = document.querySelector(".agent-talk-form")!;
        const box = (selector: string) => { const r = form.querySelector(selector)!.getBoundingClientRect(); return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, mid: (r.top + r.bottom) / 2 }; };
        const [line, picture, text, send] = [box(".doing-line"), box("[data-testid=talk-attach]"), box("textarea"), box(".talk-send")];
        const tools = [...form.querySelectorAll(".talk-attach")].map((el) => { const r = el.getBoundingClientRect(); return [r.width, r.height]; });
        return {
          rule: getComputedStyle(form.querySelector(".doing-line")!).borderBottomWidth, lineAbove: line.bottom <= Math.min(picture.top, text.top) + 0.5,
          oneRow: picture.top < text.bottom && text.top < picture.bottom && send.top < text.bottom && text.top < send.bottom && picture.right <= text.left + 0.5 && text.right <= send.left + 0.5,
          fieldAbove: text.bottom <= picture.top + 0.5 && Math.abs(picture.mid - send.mid) <= 0.5, sendAtEnd: Math.round(form.getBoundingClientRect().right - send.right), tools,
        };
      });
      const phone = size.viewport.width < 900;
      expect(m).toEqual({ rule: "1px", lineAbove: true, oneRow: !phone, fieldAbove: phone, sendAtEnd: 9, tools: [[44, 44], [44, 44], [44, 44]] });
    });
  }

  function readApproval(page: Page) {
    return page.evaluate(() => {
      const card = document.querySelector(".item-card.is-docked")!, [row, tiles] = [card.querySelector(".item-card-row")!.getBoundingClientRect(), card.querySelector(".item-card-tiles")!.getBoundingClientRect()];
      const buttons = [...card.querySelectorAll(".item-card-tile")].map((b) => b.getBoundingClientRect()), cs = getComputedStyle(card);
      return { beside: row.right <= tiles.left + 0.5 && tiles.top >= row.top && tiles.bottom <= row.bottom, under: tiles.top >= row.bottom - 0.5, split: Math.abs(buttons[0].width - buttons[1].width) <= 0.5 && buttons[0].width > card.getBoundingClientRect().width / 3, radius: cs.borderTopLeftRadius, shadow: cs.boxShadow, tall: Math.round(buttons[0].height) };
    });
  }

  test("1280: the docked approval card is a flat panel with its words at the left and its two buttons at the right", async ({ page }) => {
    await page.setViewportSize(SIZES[1].viewport);
    await openLayout(page, false);
    expect(await readApproval(page)).toEqual({ beside: true, under: false, split: false, radius: "14px", shadow: "none", tall: 36 });
  });

  test("390: the docked approval card's buttons split its width", async ({ page }) => {
    await page.setViewportSize(SIZES[2].viewport);
    await openLayout(page, false);
    const phone = await readApproval(page);
    expect(phone).toMatchObject({ beside: false, under: true, split: true, radius: "14px" });
    expect(phone.tall).toBeGreaterThanOrEqual(44);
  });
});

test.describe("conversation surfaces", () => {
  test.use({ serviceWorkers: "block", viewport: SIZES[2].viewport });

  test("conversation controls reserve reading space and distinguish code from actions", async ({ page }) => {
    for (const width of [390, 768, 1024, 1440]) {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=many&finished=many&chat=long");
      const bar = page.getByTestId("talk-waiting"), dock = page.getByTestId("talk-dock");
      await expect(dock).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      const edges = await bar.evaluate(el => {
        const rect = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
        const style = (selector: string) => getComputedStyle(document.querySelector(selector)!);
        return {
          top: el.getBoundingClientRect().top - rect(".toolbar, .navbar").bottom,
          edge: getComputedStyle(el).borderBottomWidth,
          gap: rect(".agent-talk-form").top - rect(".talk-dock").bottom,
          code: style(".code-block").backgroundColor, card: style(".talk-card .item-card").backgroundColor,
          rim: getComputedStyle(document.querySelector(".agent-talk-form")!, "::before").borderColor,
          line: getComputedStyle(el).borderBottomColor,
        };
      });
      expect.soft(edges.top, String(width)).toBeCloseTo(12, 0);
      expect.soft(edges.edge).toBe("1px");
      expect.soft(edges.gap).toBe(12);
      expect.soft(edges.code).not.toBe(edges.card);
      expect.soft(edges.rim).toBe(edges.line);
      if (width === 390) expect.soft((await page.locator("button.steps-row").first().boundingBox())!.height).toBeGreaterThanOrEqual(44);
      const pane = page.locator(width < 900 ? ".phone-main" : ".agent-talk-turns");
      await pane.evaluate(el => { el.scrollTop = el.scrollHeight / 2; });
      const jump = page.getByTestId("talk-jump");
      await expect(jump).toBeVisible();
      await settledAnimations(page);
      const viewport = (await pane.boundingBox())!;
      expect.soft((await jump.boundingBox())!.y - viewport.y - viewport.height, String(width)).toBeGreaterThanOrEqual(8);
    }
  });

  test("the agent panel close button shares the identity row and the page's ground fills the panel", async ({ page }) => {
    for (const width of [1024, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      await gotoSynthetic(page, "#/talk/ag-1/me", "&chats=demo&todos=prepared");
      const panel = page.getByTestId("side-panel");
      await expect(panel.getByTestId("side-agent")).toBeVisible();
      const center = async (id: string) => panel.getByTestId(id).evaluate(el => {
        const box = el.getBoundingClientRect();
        return box.top + box.height / 2;
      });
      expect.soft(await center("side-close")).toBeCloseTo(await center("side-agent"), 0);
      await expect.soft(panel).toHaveCSS("background-color", await page.locator("body").evaluate(el => getComputedStyle(el).backgroundColor));
    }
  });

  for (const width of [390, 768, 1440]) {
    test(`${width}: transcript viewport ends at the first visible control`, async ({ page }) => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : width === 768 ? 1024 : 900 });
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=many&finished=many&chat=long");
      if (width === 390) await page.addStyleTag({ content: ":root { --safe-top: 47px; --safe-bottom: 34px }" });
      const dock = page.locator(".talk-dock"), pane = page.locator(width < 900 ? ".phone-main" : ".agent-talk-turns");
      await expect(dock.locator(".kind-label")).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      await pane.evaluate(el => { el.scrollTop = 0; });
      await expect(page.getByTestId("talk-jump")).toBeVisible();
      await settledAnimations(page);
      const spacing = await dock.evaluate(el => {
        const box = (selector: string) => el.querySelector(selector)!.getBoundingClientRect();
        const label = box(".kind-label"), card = box(".item-card");
        const title = el.querySelector(".item-card-title")!;
        return {
          top: label.top - card.top, left: label.left - card.left,
          title: title.getBoundingClientRect().top + parseFloat(getComputedStyle(title).paddingTop) - label.bottom,
          status: box(".item-card-status span").top - box(".item-card-command").bottom,
        };
      });
      expect.soft(spacing.top).toBe(spacing.left);
      expect.soft(spacing.title).toBe(8);
      expect.soft(spacing.status).toBeGreaterThanOrEqual(8);
      for (const fraction of [0, 0.5, 0.9]) {
        await pane.evaluate((el, at) => { el.scrollTop = (el.scrollHeight - el.clientHeight) * at; }, fraction);
        await settledAnimations(page);
        const viewport = await pane.boundingBox(), jump = await page.getByTestId("talk-jump").boundingBox();
        expect.soft(jump!.y - viewport!.y - viewport!.height, `jump at ${fraction}`).toBeCloseTo(8);
      }
      await page.getByTestId("talk-jump").click();
      await expect(page.getByTestId("talk-jump")).toBeHidden();
      await expect.poll(async () => {
        const viewport = (await pane.boundingBox())!;
        return (await dock.boundingBox())!.y - viewport.y - viewport.height;
      }).toBeCloseTo(8);
      const last = (await page.locator("ol.talk").boundingBox())!;
      expect(last.y + last.height).toBeLessThanOrEqual((await dock.boundingBox())!.y);
    });
  }

  for (const colorScheme of ["light", "dark"] as const) {
    test(`${colorScheme}: conversation choices keep one filled primary and a quiet alternative`, async ({ page }) => {
      await page.emulateMedia({ colorScheme });
      await page.setViewportSize(SIZES[0].viewport);
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared&chat=long");
      const dock = page.locator(".talk-dock");
      await expect(dock).toBeVisible();
      for (const group of [dock, page.locator(".talk-card:has(.item-card-pick)").first()]) {
        const buttons = group.locator(".item-card-tile");
        const primary = await buttons.first().evaluate(el => {
          const style = getComputedStyle(el);
          return [style.backgroundColor, style.borderTopColor];
        });
        expect.soft(primary[0]).toBe(primary[1]);
        await expect.soft(buttons.nth(1)).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
      }
    });
  }

  for (const width of [390, 1440]) {
    test(`${width}: conversation chrome separates the scrolling transcript from the waiting bar and input`, async ({ page }) => {
      await page.setViewportSize({ width, height: 844 });
      await page.emulateMedia({ colorScheme: "dark" });
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared");
      const bar = page.getByTestId("talk-waiting");
      await expect(bar).toBeVisible();
      const details = await bar.evaluate(el => {
        const box = el.getBoundingClientRect(), pane = el.parentElement!.getBoundingClientRect();
        const form = document.querySelector(".agent-talk-form")!;
        const bubble = getComputedStyle(document.querySelector(".is-mine .talk-bubble")!).backgroundColor;
        return {
          width: pane.width - box.width, inset: el.querySelector("strong")!.getBoundingClientRect().left - box.left,
          fade: getComputedStyle(el).boxShadow, date: getComputedStyle(document.querySelector(".talk-day")!, "::before").content,
          input: getComputedStyle(form, "::before").borderColor, bottom: parseFloat(getComputedStyle(form).paddingBottom),
          bubbleChannels: bubble.match(/\d+/g)!.map(Number),
        };
      });
      expect.soft(details.width).toBeCloseTo(0);
      expect.soft(details.inset).toBeGreaterThanOrEqual(16);
      expect.soft(details.fade).not.toBe("none");
      expect.soft(details.date).not.toBe("none");
      expect.soft(details.input).not.toBe("rgba(0, 0, 0, 0)");
      expect.soft(details.bottom).toBeGreaterThanOrEqual(8);
      const [red, , blue] = details.bubbleChannels;
      expect.soft(blue - red).toBeGreaterThanOrEqual(12);
    });
  }

  test("goal progress and to-dos share the agent conversation card surface and start lines", async ({ page }) => {
    function surface(card: Element) {
      const style = getComputedStyle(card), row = card.firstElementChild!;
      return {
        ground: getComputedStyle(card.closest(".agent-talk-turns, .goal-page")!).backgroundColor,
        background: style.backgroundColor, radius: style.borderRadius, shadow: style.boxShadow,
        left: card.getBoundingClientRect().left, inset: getComputedStyle(row).paddingLeft,
        text: row.querySelector(".item-card-title, strong")!.getBoundingClientRect().left,
      };
    }
    for (const [width, layout] of [[390, "phone"], [1440, "wide"]] as const) {
      await page.setViewportSize({ width, height: 900 });
      for (const colorScheme of ["light", "dark"] as const) {
        await page.emulateMedia({ colorScheme });
        await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared");
        const reference = await page.locator(`[data-layout="${layout}"] .talk-card .item-card.is-todo.is-row:has(.prepared)`).first().evaluate(surface);
        await gotoSynthetic(page, "#/threads/ag-1/G1", "&chats=demo&todos=prepared");
        const card = page.locator(`[data-layout="${layout}"] .thread-context > ul:first-child`), rows = card.locator(":scope > li").filter({ has: page.locator(".flat-row") });
        await expect(card.locator(":scope > li")).toHaveCount(3);
        await expect(rows).toHaveCount(2);
        await expect(rows.nth(1)).toContainText("할 일");
        // One card holds every row: the same surface and column as the agent conversation's card, its rows ruled apart.
        const { ground, background, radius, shadow, left } = await card.evaluate(surface);
        expect.soft({ ground, background, radius, shadow, left }, `${width} ${colorScheme}`).toEqual({ ground: reference.ground, background: reference.background, radius: reference.radius, shadow: reference.shadow, left: reference.left });
        const lines = await rows.evaluateAll((all) => all.map((row) => {
          const link = row.querySelector("a")!, box = row.getBoundingClientRect(), style = getComputedStyle(row);
          return { background: style.backgroundColor, rule: style.borderTopWidth, left: box.left, inset: getComputedStyle(link).paddingLeft,
            text: row.querySelector("strong")!.getBoundingClientRect().left, whole: link.getBoundingClientRect().width === box.width };
        }));
        expect.soft(lines.map(({ rule }) => rule), `${width} ${colorScheme}`).toEqual(["0px", "1px"]);
        const [{ rule: _rule, ...first }] = lines;
        expect.soft(first).toMatchObject({ background: "rgba(0, 0, 0, 0)", whole: true });
        for (const { rule: _each, ...line } of lines) expect.soft(line, `${width} ${colorScheme}`).toEqual(first);
        expect.soft(await rows.locator(":scope > a").evaluateAll((all) => all.map((a) => a.getAttribute("href")))).toEqual(["#/goals/G1", "#/items/T2"]);
      }
    }
  });

  test("conversation cards align marks, prepared details and actions on tablet", async ({ page }) => {
    await page.setViewportSize({ width: 768, height: 1024 });
    await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared");
    const rows = page.locator(".talk-card .item-card.is-row");
    await expect(rows.first()).toBeVisible();
    const offsets = await rows.evaluateAll(cards => cards.map(card =>
      card.querySelector(".item-card-title")!.getBoundingClientRect().left - card.getBoundingClientRect().left));
    expect.soft(new Set(offsets).size).toBe(1);
    const prepared = page.locator(".talk-card .item-card:has(.prepared-file)").last();
    const spaces = await prepared.evaluate(card => {
      const box = (selector: string) => card.querySelector(selector)!.getBoundingClientRect();
      return [box(".item-card-title").top - card.getBoundingClientRect().top, box(".prepared").top - box(".item-card-status").bottom];
    });
    expect.soft(Math.min(...spaces)).toBeGreaterThanOrEqual(8);
    await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared&chat=long");
    const button = page.locator(".talk-dock .item-card-tile").first();
    await expect(button).toBeVisible();
    expect.soft((await button.boundingBox())!.width).toBeLessThan((await page.locator(".talk-dock").boundingBox())!.width / 3);
    await expect.soft(page.locator(".talk-dock .item-card")).toHaveCSS("border-top-width", "0px");
    await expect.soft(page.locator(".talk-card .item-card-tiles").first()).toHaveCSS("padding-bottom", "16px");
  });

  test("conversation inspector aligns grouped cards and preserves narrow status text", async ({ page }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await gotoSynthetic(page, "#/talk/ag-1/me", "&chats=demo&todos=prepared");
    const body = page.getByTestId("side-body");
    await expect(body.locator(".item-card-ring.is-unknown")).toBeVisible();
    const panel = await body.evaluate(el => {
      const left = (selector: string) => el.querySelector(selector)!.getBoundingClientRect().left;
      const dash = el.querySelector(".item-card-ring-dash")!;
      return {
        ground: getComputedStyle(el.closest(".side-panel")!).backgroundColor, page: getComputedStyle(document.body).backgroundColor,
        edge: left(".rows.group-card") - left("h3"), inset: left(".row-mark") - left(".row"),
        dash: dash.getBoundingClientRect().width, ink: getComputedStyle(dash).stroke,
      };
    });
    expect.soft(panel.ground).toBe(panel.page);
    expect.soft(panel.edge).toBe(0);
    expect.soft(panel.inset).toBe(12);
    expect.soft(panel.dash).toBeGreaterThanOrEqual(12);
    expect.soft(panel.ink).not.toContain("rgba");
    for (const selector of [".talk-waiting button span", ".talk-card .item-card-status span"]) {
      const text = page.locator(selector);
      await expect(text.first()).toBeVisible();
      expect.soft(await text.evaluateAll(nodes => nodes.filter(n => n.scrollWidth > n.clientWidth + 1).map(n => n.textContent))).toEqual([]);
    }
  });

  for (const width of [390, 768, 1024, 1440]) {
    test(`${width}: the jump floats inside a stable column and the dock contains its label`, async ({ page }) => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=many&finished=many&chat=long");
      const label = page.locator(".talk-dock .kind-label");
      await expect(label).toBeVisible();
      await settledAnimations(page);
      const contained = await label.evaluate(el => {
        const card = document.querySelector(".item-card.is-docked")!.getBoundingClientRect(), pill = el.getBoundingClientRect();
        return pill.left >= card.left && pill.right <= card.right && pill.top >= card.top && pill.bottom <= card.bottom;
      });
      expect.soft(contained, "label inside the painted approval card").toBe(true);
      const pane = page.locator(width < 900 ? ".phone-main" : ".agent-talk-turns");
      const jump = page.getByTestId("talk-jump");
      const column = () => page.locator("ol.talk, .talk-dock, .agent-talk-form").evaluateAll(nodes => nodes.map(el => {
        const { left, right } = el.getBoundingClientRect();
        return { left, right };
      }));
      await expect(jump).toBeHidden();
      const atEnd = await column();
      expect(atEnd).toHaveLength(3);
      await pane.evaluate(el => { el.scrollTop = 0; });
      await expect(jump).toBeVisible();
      for (const fraction of [0, 0.25, 0.5, 0.75, 0.9]) {
        await pane.evaluate((el, at) => { el.scrollTop = (el.scrollHeight - el.clientHeight) * at; }, fraction);
        await settledAnimations(page);
        expect(await column(), `column at ${fraction}`).toEqual(atEnd);
        const b = (await jump.boundingBox())!;
        expect(b.width).toBeGreaterThanOrEqual(40);
        expect(b.width).toBeLessThanOrEqual(44);
        expect(b.height).toBe(b.width);
        expect(Math.abs(b.x + b.width - atEnd[0].right)).toBeLessThanOrEqual(1);
        expect((await page.locator(".talk-dock").boundingBox())!.y - b.y - b.height).toBeCloseTo(8);
      }
      await jump.click();
      await expect(jump).toBeHidden();
      await expect.poll(() => pane.evaluate(el => Math.abs(el.scrollHeight - el.clientHeight - el.scrollTop))).toBeLessThanOrEqual(1);
      expect(await column()).toEqual(atEnd);
      await expect(page.locator(".talk .talk-bubble").last()).toBeInViewport({ ratio: 1 });
    });
  }

  for (const colorScheme of ["light", "dark"] as const) {
    test(`${colorScheme}: transcript cards stand apart from the page and message bubbles`, async ({ page }) => {
      await page.emulateMedia({ colorScheme });
      // The scene's messages are minutes old: shortly after midnight a date line would part the two cards.
      await page.clock.setFixedTime(new Date(2026, 11, 20, 12));
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=many&finished=many&chat=long");
      const chat = page.getByTestId("agent-talk");
      await expect(chat.locator(".talk-card .is-question").first()).toBeVisible();
      const backgrounds = await chat.evaluate(el => [el.querySelector(".agent-talk-turns")!, el.querySelector(".is-mine .talk-bubble")!, el.querySelector(".is-agent .talk-bubble")!]
        .map(node => getComputedStyle(node).backgroundColor));
      for (const selector of [".talk-card .item-card.is-question", ".talk-card + .talk-card .item-card", ".md-table", ".code-block"]) {
        const card = chat.locator(selector).first();
        const style = await card.evaluate(el => {
          const { backgroundColor, boxShadow, borderRadius } = getComputedStyle(el);
          return { backgroundColor, boxShadow, borderRadius };
        });
        expect(backgrounds, selector).not.toContain(style.backgroundColor);
        expect(style.borderRadius, selector).toBe("14px");
        if (selector === ".code-block") expect(style.boxShadow).toContain("inset");
        expect(style.boxShadow, selector).not.toBe("none");
        if (colorScheme === "dark") expect(style.boxShadow, selector).toContain("inset");
      }
      for (const selector of [".talk-time", ".talk-card .item-card-title", ".code-lang", ".md-table td"]) {
        expect(await drawnContrast(chat.locator(selector).first(), { bare: true }), selector).toBeGreaterThanOrEqual(4.5);
      }
    });
  }

  for (const width of [390, 768]) {
    test(`${width}: long replies cannot paint through the dock, composer or bottom inset`, async ({ page }, info) => {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 1024 });
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=many&finished=many&chat=long");
      if (width === 390) await page.addStyleTag({ content: ":root { --safe-top: 47px; --safe-bottom: 34px }" });
      const controls = page.locator(".talk-controls"), pane = page.locator(".phone-main");
      await expect(controls.locator(".talk-dock .kind-label")).toBeVisible();
      await expect(controls.locator(".doing-line")).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      await pane.evaluate(el => { el.scrollTop = 0; });
      await settledAnimations(page);
      const { x, y, width: w } = (await controls.boundingBox())!;
      const clip = { x, y, width: w, height: page.viewportSize()!.height - y };
      const before = await page.screenshot({ clip, animations: "disabled", path: info.outputPath("dock.png") });
      const after = await page.screenshot({ clip, animations: "disabled", style: ".agent-talk-turns { visibility: hidden }" });
      expect.soft(before.equals(after)).toBe(true);
      await pane.evaluate(el => { el.scrollTop = el.scrollHeight; });
      await settledAnimations(page);
      const last = (await page.locator("ol.talk").boundingBox())!;
      expect((await controls.boundingBox())!.y - last.y - last.height).toBeGreaterThanOrEqual(24);
    });
  }

  test("compact PDF previews leave a frame around the page and clear the bottom bar", async ({ page }) => {
    await page.emulateMedia({ colorScheme: "dark" });
    await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
    await page.addStyleTag({ content: ":root { --safe-top: 47px; --safe-bottom: 34px }" });
    const preview = page.locator(".desk-pdf");
    await expect(preview.locator("canvas")).toBeVisible();
    const box = (await preview.boundingBox())!, paper = (await preview.locator("canvas").boundingBox())!;
    expect.soft(paper.x - box.x).toBeGreaterThanOrEqual(12);
    expect.soft((await page.getByTestId("tab-bar").boundingBox())!.y - paper.y - paper.height).toBeGreaterThanOrEqual(16);
  });

  // The personal to-do can fall on either side of yesterday's noon exchange. Both orders must fit.
  for (const hour of [8, 16]) {
    test(`the tablet question clears the waiting bar with the last prepared file in view at ${hour}:00`, async ({ page }) => {
      await page.setViewportSize({ width: 768, height: 1024 });
      await page.clock.setFixedTime(new Date(2026, 11, 20, hour));
      await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared");
      const file = page.locator(".agent-talk .prepared-file").last();
      await expect(file).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      await settledAnimations(page);
      const bar = (await page.locator(".talk-waiting").boundingBox())!;
      const question = (await page.locator(".talk-card .item-card.is-question").first().boundingBox())!;
      expect(question.y - bar.y - bar.height).toBeGreaterThanOrEqual(8);
      const last = (await file.boundingBox())!;
      expect(last.y + last.height).toBeLessThanOrEqual((await page.locator(".talk-controls").boundingBox())!.y);
    });
  }

  test("the two-line thread heading uses body size and retains its full rename target", async ({ page }) => {
    await gotoSynthetic(page, "#/threads/ag-1/G1");
    const title = page.locator(".thread-title .detail-title-edit");
    await expect(title).toBeVisible();
    expect(await title.evaluate(el => getComputedStyle(el).fontSize)).toBe("16px");
    expect((await title.boundingBox())!.height).toBeGreaterThanOrEqual(44);
  });

  test("the file list distinguishes the filter and active sort from inactive columns", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await gotoSynthetic(page, "#/desk");
    const filter = page.getByRole("button", { name: "필터", exact: true });
    await expect(filter).toBeVisible();
    const ink = (pressed: boolean) => page.locator(`.desk-columns [aria-pressed="${pressed}"]`).first().evaluate(el => getComputedStyle(el).color);
    expect.soft(await ink(true)).not.toBe(await ink(false));
    const fill = () => filter.evaluate(el => getComputedStyle(el).backgroundColor);
    await expect(filter).toHaveAttribute("aria-expanded", "false");
    const closed = await fill();
    await filter.click();
    await expect(filter).toHaveAttribute("aria-expanded", "true");
    expect(await fill()).not.toBe(closed);
    await expect(page.locator(".desk-filter").getByRole("combobox")).toHaveCount(2);
  });

  test("light table stripes, code header and kind labels keep text contrast", async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: "light" });
    await gotoSynthetic(page, "#/talk/ag-1", "&chat=long", null);
    const ratios: Record<string, number> = {};
    for (const selector of [".md-table th", ".md-table tr:nth-child(even) td", ".code-lang", ".code-copy", ".talk-dock .kind-label"]) {
      const ratio = await drawnContrast(page.locator(selector).first(), { bare: true });
      ratios[selector] = ratio;
      expect.soft(ratio, selector).toBeGreaterThanOrEqual(4.5);
    }
    writeFileSync(info.outputPath("contrast.json"), JSON.stringify(ratios));
  });

  test("phone replies, card actions and prepared files each have a full touch target", async ({ page }, info) => {
    await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&todos=prepared", null);
    const chat = page.getByTestId("agent-talk");
    const measurements: Record<string, number[][]> = {};
    for (const selector of [".talk-reply-button", "button.item-card-title", "button.item-card-mark", ".prepared-file"]) {
      const targets = chat.locator(selector);
      await expect(targets.first()).toBeVisible();
      const sizes = await targets.evaluateAll(els => els.map(el => {
        const { width, height } = el.getBoundingClientRect();
        return [width, height];
      }));
      measurements[selector] = sizes;
      expect.soft(Math.min(...sizes.flat()), `${selector} ${JSON.stringify(sizes)}`).toBeGreaterThanOrEqual(44);
    }
    const prepared = chat.getByTestId("item-card").filter({ has: page.locator(".prepared-file") }).first();
    const left = async (selector: string) => (await prepared.locator(selector).boundingBox())!.x;
    expect(await left(".prepared-file")).toBeCloseTo(await left(".item-card-title"), 0);
    const gaps = await prepared.evaluate(el => {
      const ink = (selector: string) => {
        const range = document.createRange();
        range.selectNodeContents(el.querySelector(selector)!);
        return range.getBoundingClientRect();
      };
      return [
        ink(".item-card-status > span").top - ink(".item-card-title").bottom,
        ink(".prepared-file").top - ink("[data-testid=prepared-needs]").bottom,
      ];
    });
    for (const gap of gaps) expect.soft(gap).toBeLessThanOrEqual(10);
    writeFileSync(info.outputPath("targets.json"), JSON.stringify(measurements));
    await page.screenshot({ path: info.outputPath("targets.png") });
  });

  test("tables and card text stay on the conversation grid", async ({ page }) => {
    await gotoSynthetic(page, "#/talk/ag-1", "&chat=long", null);
    for (const selector of [".talk-bubble .md-table", ".md-table + p", ".agent-talk .item-card.is-question .item-card-text > :not(:first-child)"]) {
      const items = page.locator(selector);
      await expect(items.first()).toBeVisible();
      const gaps = await items.evaluateAll(els => els.map(el => el.getBoundingClientRect().top - el.previousElementSibling!.getBoundingClientRect().bottom));
      expect.soft([...new Set(gaps)], selector).toEqual([selector.includes("item-card") ? 4 : 8]);
    }
  });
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

test.describe("lists that arrive after the chat is drawn (lina#2665)", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of [SIZES[0], SIZES[1], SIZES[2]]) for (const up of [false, true]) {
    test(`${size.name}: a chat ${up ? "read further up stays where the person reads" : "at its end stays there"} when the lists arrive and a card docks`, async ({ page }) => {
      const layout = new SyntheticSource({ layout: true }), history = await layout.agentTalkHistory("ag-1");
      if (history.kind !== "data") throw new Error("no history");
      const lists = new Map<string, unknown>();
      for (const [name, id] of LIST_ROUTES) { const read = await layout.read(name, id); if (read.kind === "data") lists.set(routePath(name, id), read.data); }
      let arrive = () => {};
      const arrived = new Promise<void>((done) => { arrive = done; });
      await serveCore(page, {
        talk: history.data as AgentTalkHistory,
        mutate: (_source, bodies) => { for (const [path, body] of lists) bodies.set(path, body); },
        onApi: async (_route, url) => { if (lists.has(`${url.pathname}${url.search}`)) await arrived; return false; },
      });
      await page.setViewportSize(size.viewport);
      await page.goto(`/app/#/talk/ag-1${size.viewport.width >= 1280 ? "/me" : ""}`);
      const scroller = page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns"), docked = page.locator(".item-card.is-docked");
      const fromEnd = () => scroller.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight));
      await expect(page.getByTestId("talk-mine").last()).toBeAttached();
      await expect.poll(fromEnd).toBeLessThanOrEqual(1);
      await expect(docked).toHaveCount(0);
      // Halfway up, so that there is thread above the place as well as below it. The message at the window's top edge is the
      // one that stays: a card further down is drawn empty until its item is read, and moves what follows it.
      const key = up ? await scroller.evaluate((el) => {
        el.scrollTo({ top: Math.round((el.scrollHeight - el.clientHeight) / 2), behavior: "instant" });
        const edge = el.getBoundingClientRect().top;
        return [...el.querySelectorAll(".talk-group")].find((group) => group.getBoundingClientRect().bottom > edge + 1)!.getAttribute("data-thread-key")!;
      }) : "";
      const top = () => scroller.evaluate((el, key) => el.querySelector(`[data-thread-key="${key}"]`)!.getBoundingClientRect().top - el.getBoundingClientRect().top, key);
      if (up) await expect(page.getByTestId("talk-jump")).toBeVisible();
      const before = up ? await top() : 0;
      arrive();
      await expect(docked).toBeVisible();
      await expect(page.getByTestId("talk-waiting")).toBeVisible();
      await settledAnimations(page);
      if (up) {
        await expect.poll(async () => Math.abs((await top()) - before)).toBeLessThanOrEqual(1);
        await expect(page.getByTestId("talk-jump")).toBeVisible();
      } else {
        await expect.poll(fromEnd).toBeLessThanOrEqual(1);
        await expect(page.getByTestId("talk-jump")).toHaveCount(0);
      }
    });
  }
});

test.describe("a thread that shrinks and grows again before the scroll event (lina#2043)", () => {
  test.use({ serviceWorkers: "block" });
  for (const size of [SIZES[1], SIZES[2]]) {
    test(`${size.name}: the chat stays at its end, and an owner who scrolled up stays where they are`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      const m = await page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns").evaluate(async (el) => {
        const frames = async () => { for (let i = 0; i < 4; i += 1) await new Promise((done) => requestAnimationFrame(done)); };
        const thread = document.querySelector<HTMLElement>("ol.talk")!, tall = thread.getBoundingClientRect().height;
        const left = () => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight);
        // Two changes with a layout between them and no frame, so the scroll event comes after both.
        const shrinkThenGrow = async (less: number) => {
          const before = el.scrollTop;
          Object.assign(thread.style, { height: `${tall - less}px`, overflow: "hidden" });
          await Promise.resolve();
          const lowered = before - el.scrollTop;
          thread.style.height = `${tall + 600}px`;
          await frames();
          const result = { lowered, left: left(), top: el.scrollTop };
          thread.style.height = thread.style.overflow = "";
          await frames();
          return result;
        };
        const part = await shrinkThenGrow(200), whole = await shrinkThenGrow(tall);
        const place = Math.round(el.scrollTop / 2);
        el.scrollTo({ top: place, behavior: "instant" });
        return { part, whole, place, up: await shrinkThenGrow(24) };
      });
      expect(m.part.lowered, JSON.stringify(m)).toBeGreaterThan(48);
      expect(m.whole.lowered, JSON.stringify(m)).toBeGreaterThan(48);
      expect([m.part.left, m.whole.left], JSON.stringify(m)).toEqual([0, 0]);
      expect(Math.abs(m.up.top - m.place), JSON.stringify(m)).toBeLessThanOrEqual(1);
      await expect(page.getByTestId("talk-jump")).toBeVisible();
    });

    test(`${size.name}: an owner who scrolls up slowly gets away from a thread that grows fast`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      await openLayout(page, false);
      const tops = await page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns").evaluate(async (el) => {
        const frame = () => new Promise((done) => requestAnimationFrame(done));
        const task = () => new Promise((done) => { const { port1, port2 } = new MessageChannel(); port1.onmessage = done; port2.postMessage(null); });
        const thread = document.querySelector<HTMLElement>("ol.talk")!, seen: number[] = [];
        let height = thread.getBoundingClientRect().height;
        // Less than the 48 px that still count as the end, after two growths in the same frame.
        for (let step = 0; step < 12; step += 1) {
          await frame();
          for (let grown = 0; grown < 2; grown += 1) { thread.style.minHeight = `${height += 60}px`; await task(); }
          el.scrollBy({ top: -20, behavior: "instant" });
          await task();
          await frame();
          seen.push(el.scrollTop);
        }
        return seen;
      });
      expect(tops.at(-1), JSON.stringify(tops)).toBeLessThan(tops[0]);
      await expect(page.getByTestId("talk-jump")).toBeVisible();
    });
  }

  for (const size of [SIZES[2], SIZES[1]]) {
    test(`${size.name}: reports that arrive on a goal's page leave the latest answer of its open conversation in view`, async ({ page }) => {
      await page.setViewportSize(size.viewport);
      const now = Math.floor(Date.now() / 1000), talk = longTalk("ag-1", now);
      const reports = Array.from({ length: 6 }, (_, i): CoreReportSummary => ({ id: `rep_${i}`, agent: "ag-1", item_id: "G1", private: false, title: `보고서 ${i + 1}`, summary: "변경 목록", version: 1, createdAt: now, updatedAt: now }));
      let release = () => {};
      const held = new Promise<void>((done) => { release = done; });
      await serveCore(page, {
        routes: [...LIST_ROUTES, ["item", "G1"]],
        onApi: async (route, url) => {
          if (url.pathname === "/api/lina/reports") { await held; await route.fulfill({ json: { reports } }); return true; }
          if (url.pathname !== talkPath("G1")) return false;
          await route.fulfill({ json: { ...talk, session_id: "conv-G1" } });
          return true;
        },
      });
      await page.goto("/app/#/threads/ag-1/G1/talk");
      const thread = page.getByTestId("goal-thread"), scroller = page.locator(size.viewport.width < 900 ? ".phone-main" : ".agent-talk-turns");
      await expect(thread.getByTestId("talk-reply")).toHaveCount(talk.messages.length / 2);
      await settledAnimations(page);
      const top = () => scroller.evaluate(async (el) => {
        for (let i = 0; i < 4; i += 1) await new Promise((done) => requestAnimationFrame(done));
        return el.scrollTop;
      });
      const before = await top();
      expect(before).toBeGreaterThan(2000);
      const read = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/lina/reports");
      release();
      await read;
      // Beside the conversation the page shows the newest report and folds the rest; a phone shows the conversation alone.
      const wide = size.viewport.width >= 900;
      await expect(thread.getByTestId("goal-outputs").getByRole("listitem")).toHaveCount(wide ? 1 : 0);
      await expect(thread.getByTestId("goal-earlier").locator("li")).toHaveCount(wide ? reports.length - 1 : 0);
      await settledAnimations(page);
      expect(await top()).toBeCloseTo(before, 0);
      await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    });
  }

  test("390: a phone chat at its end stays there when its waiting line or composer grows", async ({ page }) => {
    await page.setViewportSize(SIZES[2].viewport);
    await openLayout(page, false);
    const scroller = page.locator(".phone-main");
    const fromEnd = () => scroller.evaluate(async (el) => {
      for (let i = 0; i < 4; i += 1) await new Promise((done) => requestAnimationFrame(done));
      return Math.round(el.scrollHeight - el.scrollTop - el.clientHeight);
    });
    const waiting = page.getByTestId("talk-waiting"), field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
    await expect(waiting).toBeVisible();
    await expect.poll(fromEnd).toBeLessThanOrEqual(1);
    const waitHeightBefore = (await waiting.boundingBox())!.height;
    await waiting.getByRole("button").first().click();
    await expect.poll(async () => (await waiting.boundingBox())!.height).toBeGreaterThan(waitHeightBefore);
    await settledAnimations(page);
    expect(await fromEnd()).toBeLessThanOrEqual(1);
    await expect(page.getByTestId("talk-jump")).toHaveCount(0);
    const formHeightBefore = (await page.locator(".agent-talk-form").boundingBox())!.height;
    await field.fill(["첫째 줄", "둘째 줄", "셋째 줄", "넷째 줄", "다섯째 줄"].join("\n"));
    await expect.poll(async () => (await page.locator(".agent-talk-form").boundingBox())!.height).toBeGreaterThan(formHeightBefore);
    await settledAnimations(page);
    expect(await fromEnd()).toBeLessThanOrEqual(1);
    await expect(page.getByTestId("talk-jump")).toHaveCount(0);
  });

  test("390: a phone chat keeps the reading place and stays at its end when the waiting line disappears and reappears", async ({ page }) => {
    await page.setViewportSize(SIZES[2].viewport);
    const now = Math.floor(Date.now() / 1000), talk = longTalk("ag-1", now);
    const { socket, onSocket } = eventSocket();
    let showTodos = true;
    await serveCore(page, {
      routes: LIST_ROUTES,
      talk,
      onSocket,
      onApi: async (route, url, _source, bodies) => {
        if (`${url.pathname}${url.search}` !== routePath("items") || showTodos) return false;
        const data = bodies.get(routePath("items")) as { items: { kind: string }[] };
        await route.fulfill({ json: { ...data, items: data.items.filter((row) => row.kind !== "todo") } });
        return true;
      },
    });
    await page.goto("/app/#/talk/ag-1");
    const scroller = page.locator(".phone-main"), waiting = page.getByTestId("talk-waiting"), jump = page.getByTestId("talk-jump");
    const fromEnd = () => scroller.evaluate(async (el) => {
      for (let i = 0; i < 4; i += 1) await new Promise((done) => requestAnimationFrame(done));
      return Math.round(el.scrollHeight - el.scrollTop - el.clientHeight);
    });
    await expect(waiting).toBeVisible();
    await expect.poll(fromEnd).toBeLessThanOrEqual(1);
    const opened = await socket();
    // Scroll halfway up and anchor on the top visible group.
    const key = await scroller.evaluate((el) => {
      el.scrollTo({ top: Math.round((el.scrollHeight - el.clientHeight) / 2), behavior: "instant" });
      const edge = el.getBoundingClientRect().top;
      return [...el.querySelectorAll(".talk-group")].find((group) => group.getBoundingClientRect().bottom > edge + 1)!.getAttribute("data-thread-key")!;
    });
    const top = () => scroller.evaluate((el, key) => el.querySelector(`[data-thread-key="${key}"]`)!.getBoundingClientRect().top - el.getBoundingClientRect().top, key);
    await expect(jump).toBeVisible();
    const before = await top();
    showTodos = false;
    opened.send(JSON.stringify({ cursor: "c2", events: [{ source: "goals", kind: "item", id: "T1", at: now + 1 }] }));
    await expect(waiting).toHaveCount(0);
    await settledAnimations(page);
    expect(Math.abs((await top()) - before), "waiting line removed while reading up").toBeLessThanOrEqual(1);
    await expect(jump).toBeVisible();
    showTodos = true;
    opened.send(JSON.stringify({ cursor: "c3", events: [{ source: "goals", kind: "item", id: "T1", at: now + 2 }] }));
    await expect(waiting).toBeVisible();
    await settledAnimations(page);
    expect(Math.abs((await top()) - before), "waiting line restored while reading up").toBeLessThanOrEqual(1);
    await expect(jump).toBeVisible();
    await jump.click();
    await expect.poll(fromEnd).toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
    showTodos = false;
    opened.send(JSON.stringify({ cursor: "c4", events: [{ source: "goals", kind: "item", id: "T1", at: now + 3 }] }));
    await expect(waiting).toHaveCount(0);
    await settledAnimations(page);
    expect(await fromEnd(), "waiting line removed while at end").toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
    showTodos = true;
    opened.send(JSON.stringify({ cursor: "c5", events: [{ source: "goals", kind: "item", id: "T1", at: now + 4 }] }));
    await expect(waiting).toBeVisible();
    await settledAnimations(page);
    expect(await fromEnd(), "waiting line restored while at end").toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
  });

  test("390: after a goal's reports arrive, a new reply and composer growth keep the latest answer in view, and its page read at its end is not pulled back by a resize", async ({ page }) => {
    await page.setViewportSize(SIZES[2].viewport);
    const now = Math.floor(Date.now() / 1000), base = longTalk("ag-1", now);
    const messages: AgentTalkHistory["messages"] = base.messages.map((m, i) => ({ ...m, id: `m${i}` }));
    const reports = Array.from({ length: 6 }, (_, i): CoreReportSummary => ({ id: `rep_${i}`, agent: "ag-1", item_id: "G1", private: false, title: `보고서 ${i + 1}`, summary: "변경 목록", version: 1, createdAt: now, updatedAt: now }));
    const { socket, onSocket } = eventSocket();
    let release = () => {};
    const held = new Promise<void>((done) => { release = done; });
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["item", "G1"]],
      onSocket,
      onApi: async (route, url) => {
        if (url.pathname === "/api/lina/reports") { await held; await route.fulfill({ json: { reports } }); return true; }
        if (url.pathname !== talkPath("G1")) return false;
        await route.fulfill({ json: { ...base, session_id: "conv-G1", messages } });
        return true;
      },
    });
    await page.goto("/app/#/threads/ag-1/G1/talk");
    const thread = page.getByTestId("goal-thread"), scroller = page.locator(".phone-main"), jump = page.getByTestId("talk-jump");
    await expect(thread.getByTestId("talk-reply")).toHaveCount(base.messages.length / 2);
    await settledAnimations(page);
    const opened = await socket();
    const top = () => scroller.evaluate(async (el) => {
      for (let i = 0; i < 4; i += 1) await new Promise((done) => requestAnimationFrame(done));
      return el.scrollTop;
    });
    const below = () => scroller.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight));
    const before = await top();
    expect(before).toBeGreaterThan(2000);
    const read = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/lina/reports");
    release();
    await read;
    await settledAnimations(page);
    expect(await top()).toBeCloseTo(before, 0);
    await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    await expect(jump).toHaveCount(0);
    messages.push({ role: "assistant", content: "후속 답변이 도착했어요.\n\n- 첫째 항목\n- 둘째 항목", id: "later-reply", timestamp: now + 10 });
    opened.send(JSON.stringify({ cursor: "c2", events: [{ source: "talk", kind: "message", id: "ag-1", at: now + 10 }] }));
    await expect(thread.getByTestId("talk-reply").last()).toContainText("후속 답변이 도착했어요.");
    await settledAnimations(page);
    await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    expect(await below(), "at the end after a new reply").toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
    const field = thread.getByRole("textbox", { name: "메시지" });
    const formHeightBefore = (await thread.locator(".agent-talk-form").boundingBox())!.height;
    await field.fill(["첫째 줄", "둘째 줄", "셋째 줄", "넷째 줄", "다섯째 줄"].join("\n"));
    await expect.poll(async () => (await thread.locator(".agent-talk-form").boundingBox())!.height).toBeGreaterThan(formHeightBefore);
    await settledAnimations(page);
    await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    expect(await below(), "at the end after composer growth").toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
    // The page is over the conversation's place. Its newest report shows, and the earlier ones open to the end of the page.
    await page.getByTestId("back").click();
    await expect(thread.getByTestId("goal-outputs").getByRole("listitem")).toHaveCount(1);
    await thread.getByTestId("goal-earlier").locator("summary").click();
    const last = thread.getByTestId("goal-page").locator(":scope > :last-child");
    await scroller.evaluate((el) => { el.scrollTop = el.scrollHeight - el.clientHeight; });
    await expect.poll(below).toBeLessThanOrEqual(1);
    await expect(last).toBeInViewport();
    await page.setViewportSize({ width: 390, height: 780 });
    await field.fill(["첫째 줄", "둘째 줄", "셋째 줄", "넷째 줄", "다섯째 줄", "여섯째 줄"].join("\n"));
    await settledAnimations(page);
    await expect(last).toBeInViewport();
    await page.getByTestId("goal-talk-open").click();
    await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    await page.setViewportSize(SIZES[2].viewport);
    await scroller.evaluate((el) => { el.scrollTo({ top: Math.round(el.scrollHeight / 2), behavior: "instant" }); });
    await expect(jump).toBeVisible();
    await jump.click();
    await settledAnimations(page);
    await expect(thread.getByTestId("talk-reply").last()).toBeInViewport();
    expect(await below(), "the jump button lands at the end").toBeLessThanOrEqual(1);
    await expect(jump).toHaveCount(0);
  });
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
      const transition = document.activeViewTransition;
      if (!transition) throw new Error("The chat push did not start a view transition");
      // Snapshot capture precedes the first animated frame and can outlast a click-relative sample window.
      await transition.ready;
      const out: { group: number[] | null; next: number[] | null }[] = [];
      do {
        out.push({ group: matrix("::view-transition-group(phone-screen)"), next: matrix("::view-transition-new(phone-screen)") });
        await new Promise(requestAnimationFrame);
      } while (document.activeViewTransition === transition);
      await transition.finished;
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
          expect(line.tall).toBe(size.viewport.width === 390 ? 20 : 18);
          expect(line.right).toBeLessThanOrEqual(line.edge);
        }
        // A step's own line is one 22 px row however long what it was given is: that is cut, and the time stays beside it.
        const rows = await steps.locator(".step").evaluateAll((items) => items.map((li) => {
          const box = (part: string) => li.querySelector(part)!.getBoundingClientRect(), middle = (b: DOMRect) => (b.top + b.bottom) / 2;
          const [mark, words, time, edge] = [box(".step-icon"), box(".step-words"), box(".steps-time"), li.getBoundingClientRect()];
          return { tall: box(".step-found").top - edge.top, level: Math.abs(middle(mark) - middle(words)) < 1 && Math.abs(middle(words) - middle(time)) < 1, inOrder: mark.right <= words.left && words.right <= time.left, inside: time.right <= edge.right + 0.5 };
        }));
        expect(rows).toEqual([{ tall: 22, level: true, inOrder: true, inside: true }, { tall: 22, level: true, inOrder: true, inside: true }]);
        expect(await steps.locator(".step-words").evaluateAll((words) => words.map((w) => w.scrollWidth > w.clientWidth))).toEqual([false, true]);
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
        // Plain lines with grey marks: a failed step says so in words, on its row and on the summary row.
        await expect(many.locator(".step.is-failed")).toHaveText("명령 실행 · restic snapshots --host mail실패 · 1.3초");
        await expect(many.locator(":scope > button.steps-row")).toContainText("실패");
        // Only the summary row and the one step with a decision are buttons; the plain steps are not.
        await expect(many.getByRole("button")).toHaveCount(2);
        expect(await many.locator(".step").evaluateAll((rows) => rows.map((row) => row.querySelectorAll("button, [role=button]").length))).toEqual([0, 1, 0]);
        // The second step has a decision to open: on a phone its row keeps the full touch height.
        const opens = size.viewport.width < 900 ? 44 : 22;
        expect(await many.locator(".step").evaluateAll((rows) => rows.map((row) => [row.getBoundingClientRect().height, getComputedStyle(row).borderTopWidth, getComputedStyle(row.querySelector(".step-icon")!).color === getComputedStyle(row.querySelector(".steps-time")!).color]))).toEqual([[22, "0px", true], [opens, "0px", true], [22, "0px", true]]);
        // The code block: its language, numbered lines, and the numbers are not part of the text.
        const code = labelled.getByTestId("code-block");
        await expect(code.locator(".code-lang")).not.toBeEmpty();
        const lines = await code.locator(".code-line").count();
        expect(lines).toBeGreaterThan(1);
        expect(await code.locator("pre").evaluate((pre) => (pre as HTMLElement).innerText.split("\n")[0])).not.toMatch(/^\s*1/);
        if (browserName === "chromium") {
          await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
          await code.getByRole("button", { name: "코드 복사", exact: true }).click();
          await expect(code.getByRole("button", { name: "복사됨" })).toBeVisible();
          expect((await page.evaluate(() => navigator.clipboard.readText())).split("\n")).toHaveLength(lines);
        }
        // The question's options are round chips, the recommended one first and marked in words, with the reason under them.
        const chips = page.locator(".talk-card .item-card.is-question:not(.is-approval) .item-card-tile");
        await expect(chips.first().locator(".item-card-pick")).toBeVisible();
        await expect(chips.nth(1).locator(".item-card-pick")).toHaveCount(0);
        await expect(page.locator(".talk-card .item-card-tiles + .item-card-reason").first()).toBeVisible();
        // The docked approval keeps its label above it.
        await expect(page.getByTestId("talk-dock").getByTestId("kind-label")).toHaveText("처리하기");
        await labelled.scrollIntoViewIfNeeded();
        await page.screenshot({ path: info.outputPath(`parts-${size.name}-${colorScheme}.png`) });
      });
    }
  }
});

test.describe("glass on a phone's floating layer, solid panes on a wide window (lina#669)", () => {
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
        selector, filter: cs.backdropFilter, tintAlpha: tint.a, rim: pane.querySelector(".glass-rim") ? getComputedStyle(pane.querySelector(".glass-rim")!).display : "none",
        // Without any blur (a browser that draws none), text behind the pane through its tint, and the composer's progress row.
        behind: +ratio(over(tint, words), over(tint, ground)).toFixed(2), own: +ratio(over(faintest, over(tint, ground)), over(tint, ground)).toFixed(2),
        refraction: /url\(/.test(cs.backdropFilter) && document.querySelector(`${selector} .glass-defs feDisplacementMap`) !== null,
      };
    });
  }

  for (const colorScheme of ["light", "dark"] as const) {
    test(`${SIZES[0].name} ${colorScheme}: on a wide window the composer and the docked card are solid, and nothing is glass`, async ({ page }, info) => {
      await openScrolled(page, SIZES[0], colorScheme);
      const panes = await page.evaluate(readPanes, PANES);
      await page.screenshot({ path: info.outputPath(`solid-${SIZES[0].name}-${colorScheme}.png`) });
      for (const p of panes) expect([p.selector, p.filter, p.tintAlpha, p.rim, p.refraction]).toEqual([p.selector, "none", 1, "none", false]);
      expect(await page.locator(".glass").count()).toBe(0);
    });
  }

  for (const size of [SIZES[2]]) {
    for (const colorScheme of ["light", "dark"] as const) {
      test(`${size.name} ${colorScheme}: the composer and the docked card are glass, and text behind them never competes with their own`, async ({ page, browserName }, info) => {
        await openScrolled(page, size, colorScheme);
        await expect.poll(() => page.evaluate(readPanes, PANES).then((all) => all.every((p) => !p.refraction) === (browserName !== "chromium"))).toBe(true);
        const panes = await page.evaluate(readPanes, PANES);
        await page.screenshot({ path: info.outputPath(`glass-${size.name}-${colorScheme}.png`) });
        // Removing the scrolled text without reflow must not change a pixel of the controls.
        const controls = page.locator(".talk-controls");
        const before = await controls.screenshot({ animations: "disabled" });
        const after = await controls.screenshot({ animations: "disabled", style: ".agent-talk-turns { visibility: hidden }" });
        expect(before.equals(after)).toBe(true);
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

  test("on a phone more contrast, and in Chromium reduced transparency, turn the glass into the solid surface", async ({ page, browserName }) => {
    await page.emulateMedia({ contrast: "more" });
    await openScrolled(page, SIZES[2], "light");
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
