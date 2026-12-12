import { expect, test } from "@playwright/test";

// lina#828 diagnostic only (branch test/828-diag, never merged): a static page with one long scroller, no app code and
// no request, read up the way the chat layout test reads up. Twelve pages in one worker: the first is the new
// browser's first page, the rest are later pages of the same browser.
let nth = 0;
const RECORD = () => {
  const w = window as unknown as { rec: { raf: number[]; scroll: number[] } };
  w.rec = { raf: [], scroll: [] };
  const raf = (t: number) => { w.rec.raf.push(Math.round(t)); requestAnimationFrame(raf); };
  requestAnimationFrame(raf);
  document.addEventListener("scroll", () => w.rec.scroll.push(Math.round(performance.now())), true);
};
const PAGE = `<!doctype html><style>html,body{margin:0;height:100%;background:#111;color:#ddd;font:15px system-ui}#s{height:848px;overflow:auto}</style><div id="s">${Array.from({ length: 120 }, (_, i) => `<p>Line ${i}: a paragraph of synthetic text that wraps across the column.</p>`).join("")}</div>`;

for (let k = 1; k <= 12; k += 1) {
  test(`minimal page ${k}`, async ({ page }, info) => {
    nth += 1;
    const at = Date.now();
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.emulateMedia({ colorScheme: "dark" });
    await page.goto("about:blank");
    await page.setContent(PAGE);
    await page.evaluate(RECORD);
    const scroller = page.locator("#s");
    await scroller.evaluate((el) => el.scrollTo({ top: el.scrollHeight, behavior: "instant" }));
    await expect.poll(() => scroller.evaluate((el) => Math.round(el.scrollHeight - el.scrollTop - el.clientHeight))).toBeLessThanOrEqual(1);
    await page.screenshot({ path: info.outputPath("before.png") });
    const sent = await scroller.evaluate((el) => { const t = performance.now(); el.scrollTo({ top: 0, behavior: "instant" }); return Math.round(t); });
    const arrived = await expect
      .poll(() => page.evaluate((t) => (window as unknown as { rec: { scroll: number[] } }).rec.scroll.some((x) => x >= t), sent), { timeout: 15_000, intervals: [50] })
      .toBe(true)
      .then(() => true, () => false);
    const r = await page.evaluate((t) => {
      const { raf, scroll } = (window as unknown as { rec: { raf: number[]; scroll: number[] } }).rec;
      const after = raf.filter((x) => x >= t);
      return { scroll: scroll.filter((x) => x >= t).map((x) => x - t).slice(0, 2), raf: after.slice(0, 4).map((x) => x - t), rafCount: after.length, lastRafBefore: t - Math.max(0, ...raf.filter((x) => x < t)) };
    }, sent);
    console.log(`MINPAGE ${nth} ${JSON.stringify({ at, arrived, ...r })}`);
  });
}
