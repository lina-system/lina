import { writeFileSync } from "node:fs";
import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import type { AgentTalkHistory } from "../../client/src/api/client";
import { agentTalkPath } from "../../client/src/api/client";
import { REPORT_IDS } from "../src/fixtures/reports";
import { SyntheticSource } from "../src/data/synthetic-source";
import { serveCore, withToken } from "./helpers";

/**
 * Measures opening a long conversation with many report cards (lina#1769). It records and prints numbers and asserts none
 * of them. The mocked core answers every request after the same delay and, unlike a browser's connection to one host,
 * takes any number at once: `together` is the most requests that waited at the same time. A step ends after QUIET_MS
 * without a request, long enough for the second round of reads that follows the first; `settledMs` leaves that wait out.
 * A plain reconnect missed no event. The core asks for a resync only when it cannot replay what was missed: after a
 * restart, for a cursor it does not know or past 500 events (docs/core/events.md). `openedMs` runs inside the page, from
 * the click or the start of a direct link to the report's first line in the window. `sliding` says whether a
 * phone's report was still sliding in then.
 * LINA_REPORT_CARDS=1 runs it, after `npm run build`.
 */
test.use({ serviceWorkers: "block" });
test.describe.configure({ mode: "serial" });

const DELAY_MS = 100, QUIET_MS = 2000, RUNS = 3;
const idOf = (at: number) => `rep_${at.toString(16).padStart(12, "0")}`;

interface Step { readonly requests: number; readonly reports: number; readonly offScreen: number; readonly together: number; readonly settledMs: number; }

async function conversation(page: Page, cards: number) {
  const now = Math.floor(Date.now() / 1000), source = new SyntheticSource({ reports: true });
  const read = await source.read("report", REPORT_IDS.long);
  if (read.kind !== "data") throw new Error("the fixture report is missing");
  const messages: AgentTalkHistory["messages"] = Array.from({ length: cards }, (_, at) => ({
    id: `m${at}`, role: "assistant", timestamp: now - (cards - at) * 600,
    content: `가상 보고 ${at + 1}번을 올렸어요.\n[[report:${idOf(at)}|https://hub.invalid/reports/${idOf(at)}/page|가상 보고 ${at + 1}]]`,
  }));
  const log: { path: string; at: number }[] = [];
  let waiting = 0, together = 0, last = 0, socket: WebSocketRoute | null = null, opened = 0, resync = false;
  await serveCore(page, {
    onSocket: (next) => {
      socket = next;
      opened += 1;
      if (resync) next.send(JSON.stringify({ cursor: "c2", resync: true }));
      resync = false;
    },
    onApi: async (route, url) => {
      log.push({ path: url.pathname, at: Date.now() });
      together = Math.max(together, ++waiting);
      await new Promise((resolve) => setTimeout(resolve, DELAY_MS));
      waiting -= 1;
      last = Date.now();
      if (url.pathname === agentTalkPath("ag-1")) { await route.fulfill({ json: { agent: "ag-1", session_id: "app-ag-1", messages } }); return true; }
      const id = /\/reports\/(rep_[0-9a-f]{12})$/.exec(url.pathname)?.[1];
      if (id) { await route.fulfill({ json: { ...read.data, id } }); return true; }
      return false;
    },
  });
  const begin = () => { log.length = 0; together = waiting; last = Date.now(); return last; };
  const quiet = () => expect.poll(() => log.length > 0 && waiting === 0 && Date.now() - last >= QUIET_MS, { timeout: 60_000, intervals: [50] }).toBe(true);
  const step = async (from: number, opened?: string): Promise<Step> => {
    await quiet();
    const onScreen = new Set(await page.getByTestId("report-card").evaluateAll((all) => all.filter((el) => { const box = el.getBoundingClientRect(); return box.bottom > 0 && box.top < innerHeight; }).map((el) => (el as HTMLElement).dataset.report)));
    onScreen.add(opened);
    const asked = log.flatMap(({ path }) => /\/reports\/(rep_[0-9a-f]{12})$/.exec(path)?.[1] ?? []);
    return { requests: log.length, reports: asked.length, offScreen: asked.filter((id) => !onScreen.has(id)).length, together, settledMs: last - from };
  };
  return { begin, step, drop: (thenResync: boolean) => { resync = thenResync; return socket!.close(); }, sockets: () => opened, newest: idOf(cards - 1) };
}

test("report cards read only in view across open, reload, scroll and resync", async ({ page }) => {
  const core = await conversation(page, 20), cards = page.getByTestId("report-card");
  await withToken(page, "kept");
  let from = core.begin();
  await page.goto("/app/#/talk/ag-1");
  await expect(cards.last()).toContainText("Pesk");
  expect((await core.step(from)).offScreen).toBe(0);

  from = core.begin();
  await page.reload();
  await expect(cards.last()).toContainText("Pesk");
  expect((await core.step(from)).offScreen).toBe(0);
  await expect(cards.first()).not.toBeInViewport();
  await cards.first().scrollIntoViewIfNeeded();
  await expect(cards.first()).toContainText("차트, 흐름도, 확인 기록까지");
  await expect(cards.first()).toContainText("Pesk");

  from = core.begin();
  const before = core.sockets();
  await core.drop(true);
  await expect.poll(core.sockets).toBeGreaterThan(before);
  const resync = await core.step(from);
  expect(resync.reports).toBeGreaterThan(0);
  expect(resync.offScreen).toBe(0);
});

/** Page times, from the start of the navigation: the last click, and when a message and a report with words first stood in the window. */
interface Times { clicked?: number; firstMessage?: number; reportShown?: number; sliding?: boolean; }
async function watchTimes(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const times = window as unknown as Times;
    addEventListener("click", (event) => { times.clicked = event.timeStamp; }, true);
    const watch = (key: "firstMessage" | "reportShown", selector: string) => {
      const seen = () => {
        const shown = [...document.querySelectorAll<HTMLElement>(selector)].some((el) => { const box = el.getBoundingClientRect(); return el.innerText.trim() && box.bottom > 0 && box.top < innerHeight && box.right > 0 && box.left < innerWidth; });
        if (!shown) return void requestAnimationFrame(seen);
        times[key] = performance.now();
        if (key === "reportShown") times.sliding = document.getAnimations().some((one) => one instanceof CSSAnimation && one.animationName === "stack-in" && one.playState === "running");
      };
      requestAnimationFrame(seen);
    };
    watch("firstMessage", "[data-testid=talk-reply]");
    watch("reportShown", "[data-testid=report] [data-testid=report-lead]");
  });
}
const firstMessage = async (page: Page) => Math.round(await (await page.waitForFunction(() => (window as unknown as Times).firstMessage, null, { timeout: 60_000 })).jsonValue() as number);
const reportOpened = async (page: Page) => (await page.waitForFunction(() => {
  const { clicked = 0, reportShown, sliding } = window as unknown as Times;
  return reportShown && { openedMs: Math.round(reportShown - clicked), sliding };
}, null, { timeout: 60_000 })).jsonValue() as Promise<{ openedMs: number; sliding: boolean }>;

for (const width of [390, 1280]) for (const cards of [10, 50, 150]) {
  test(`${cards} report cards at ${width} px`, async ({ browser }, info) => {
    test.skip(process.env.LINA_REPORT_CARDS !== "1", "A measurement, run on request with LINA_REPORT_CARDS=1");
    test.setTimeout(300_000);
    const rows: Record<string, number | string | boolean>[] = [];
    for (let run = 1; run <= RUNS; run++) {
      const record = (step: string, values: object) => rows.push({ width, cards, run, step, ...values });
      const visit = async () => {
        const context = await browser.newContext({ baseURL: info.project.use.baseURL, locale: "ko-KR", serviceWorkers: "block", viewport: { width, height: width < 900 ? 844 : 800 } });
        const page = await context.newPage(), core = await conversation(page, cards);
        await withToken(page, "kept");
        await watchTimes(page);
        return { context, page, core };
      };
      const { context, page, core } = await visit();

      let from = core.begin();
      await page.goto("/app/#/talk/ag-1");
      const first = await firstMessage(page);
      record("open", { firstMessageMs: first, ...(await core.step(from)) });

      for (const resync of [false, true]) {
        const before = core.sockets();
        from = core.begin();
        await core.drop(resync);
        await expect.poll(core.sockets, { timeout: 60_000 }).toBeGreaterThan(before);
        record(resync ? "reconnect with a resync" : "plain reconnect", await core.step(from));
      }

      from = core.begin();
      await page.reload();
      const again = await firstMessage(page);
      await page.locator(`[data-testid=report-card][data-report="${core.newest}"]`).click();
      record("reload, then open the newest report at once", { firstMessageMs: again, ...(await reportOpened(page)), ...(await core.step(from)) });

      const direct = async (step: string, { page, core }: Pick<Awaited<ReturnType<typeof visit>>, "page" | "core">) => {
        const from = core.begin();
        await page.goto(`/app/#/reports/${core.newest}`);
        record(step, { ...(await reportOpened(page)), ...(await core.step(from, core.newest)) });
      };
      await page.goto("about:blank");
      await direct("direct link after a visit that opened this report", { page, core });
      await context.close();
      const fresh = await visit();
      await direct("direct link, first visit", fresh);
      await fresh.context.close();
    }
    const file = info.outputPath("report-cards.json");
    writeFileSync(file, JSON.stringify({ delayMs: DELAY_MS, rows }, null, 1));
    await info.attach("report-cards", { path: file, contentType: "application/json" });
    console.log(rows.map((row) => JSON.stringify(row)).join("\n"));
  });
}
