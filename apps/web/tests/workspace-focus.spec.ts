import { expect, test, type Locator, type Page, type WebSocketRoute } from "@playwright/test";
import { routePath, type AgentTalkHistory, type Items, type TodoItem } from "../../client/src/api/client";
import { approvalOf } from "../src/fixtures/approvals";
import { REPORT_IDS, syntheticReports } from "../src/fixtures/reports";
import { eventSocket, gotoSynthetic, LIST_ROUTES, serveCore, settledAnimations, type ServeCoreOptions } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });
test.beforeEach(({}, info) => { test.skip(!["wide", "wide-dark"].includes(info.project.name), "sets its own widths"); });

const LONG_NAME = "분기결산자료검토와거래처별입금확인을함께맡은에이전트";
const byId = (page: Page, id: string) => page.getByTestId(id);
const side = (page: Page) => byId(page, "side-panel");
const sideId = (page: Page, id: string) => side(page).getByTestId(id);
const field = (page: Page) => byId(page, "agent-talk").getByRole("textbox", { name: "메시지" });
const goalCard = (page: Page) => page.locator('.agent-talk-turns [data-item="G1"] .item-card-title');

type Core = { socket: () => Promise<WebSocketRoute>; talk: AgentTalkHistory; bodies: () => Map<string, unknown> };
/** One chat long enough to scroll that holds the goal G1, which keeps the long report. */
async function openCore(page: Page, hash = "#/talk/ag-1", options: ServeCoreOptions = {}): Promise<Core> {
  const at = Math.floor(Date.now() / 1000) - 3_600;
  const turns = Array.from({ length: 24 }, (_, i) => ({ id: `m-${i}`, role: i % 2 ? "assistant" : "user", content: i % 2 ? `${i}번째 답이에요. 변경 목록을 모으고 순서대로 확인하는 중이에요.` : `[LINA app]\n\n${i}번째 질문이에요.`, timestamp: at + i * 60 }));
  const talk = { agent: "ag-1", session_id: "s", messages: [...turns, { id: "m-goal", role: "assistant", content: "", timestamp: at + 1_500, ref: { kind: "item", id: "G1" } }] } as AgentTalkHistory;
  const { socket, onSocket } = eventSocket();
  let served = new Map<string, unknown>();
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"], ["settings"], ["item", "G1"], ["item", "k-101"], ["reports", "G1"], ["report", REPORT_IDS.long]],
    prepare: (source) => { Object.assign(source.scene.reports, syntheticReports(source.scene.now, source.scene.agents.agents.map((a) => a.id), { item: "G1" })); },
    talk, onSocket, ...options,
    mutate: (source, bodies) => { served = bodies; options.mutate?.(source, bodies); },
  });
  await page.goto(`/app/${hash}`);
  await expect(byId(page, "freshness-line")).toHaveText("");
  return { socket, talk, bodies: () => served };
}

async function followReport(page: Page): Promise<void> {
  await goalCard(page).click();
  await expect(sideId(page, "side-title")).toHaveText("목표");
  await side(page).getByRole("tab", { name: "결과" }).click();
  await sideId(page, "report-card").first().click();
  await expect(page).toHaveURL(new RegExp(`#/talk/ag-1/reports/${REPORT_IDS.long}$`));
  await expect(byId(page, "report-lead")).toBeVisible();
}

const history = (page: Page) => page.evaluate(() => ({ hash: location.hash, length: window.history.length, depth: window.history.state?.i as number }));
const focused = (page: Page) => page.evaluate(() => { const el = document.activeElement as HTMLElement | null; return !el || el === document.body ? "body" : el.dataset.testid ?? el.getAttribute("aria-label") ?? el.className; });
const sideways = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
const heading = (page: Page) => page.locator(".report-body :is(h2, h3)", { hasText: "추이" });
/** How far the heading being read stands under the report's own bar, which stays at the top of what scrolls. */
const readingGap = (page: Page) => heading(page).evaluate((el) => Math.round(el.getBoundingClientRect().top - el.closest(".report")!.querySelector(".report-bar, .report-tools")!.getBoundingClientRect().bottom));
async function readHeading(page: Page): Promise<void> {
  await heading(page).evaluate((el) => {
    let scroller = el.parentElement!;
    while (!/auto|scroll/.test(getComputedStyle(scroller).overflowY) || scroller.scrollHeight <= scroller.clientHeight) scroller = scroller.parentElement!;
    const under = () => el.getBoundingClientRect().top - el.closest(".report")!.querySelector(".report-bar, .report-tools")!.getBoundingClientRect().bottom;
    for (let pass = 0; pass < 3; pass += 1) scroller.scrollTop += under() - 8;
  });
  await expect.poll(() => readingGap(page)).toBe(8);
}
const PICKED = "변경 42건을 묶음 14개로";
const reportWords = (page: Page) => page.locator(".report-body p", { hasText: "변경 42건을" });
const selected = (page: Page) => page.evaluate(() => String(getSelection()));
async function select(within: Locator, words: string): Promise<void> {
  await within.evaluate((root, text) => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT), nodes: Text[] = [];
    for (let node = walker.nextNode(); node; node = walker.nextNode()) nodes.push(node as Text);
    const full = nodes.map((n) => n.data).join(""), from = full.indexOf(text);
    const at = (offset: number): [Text, number] => { let left = offset; for (const node of nodes) { if (left <= node.data.length) return [node, left]; left -= node.data.length; } throw new Error("past the text"); };
    getSelection()!.setBaseAndExtent(...at(from), ...at(from + text.length));
  }, words);
}

for (const width of [1440, 1280]) {
  test(`${width}: a chat, its goal and the goal's report open one detail, and each Back returns one step`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await openCore(page, "#/talk");
    await page.getByRole("link", { name: "Pesk 대화", exact: true }).click();
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
    const column = () => page.evaluate(() => {
      const mid = (selector: string) => { const r = document.querySelector(selector)!.getBoundingClientRect(); return r.left + r.width / 2; };
      return { list: mid(".agent-talk .talk"), composer: mid(".agent-talk-form"), pane: mid(".talk-pane") };
    });
    const aligned = async (when: string) => {
      await settledAnimations(page);
      const at = await column();
      expect(Math.abs(at.list - at.composer), `${when}: the composer stands under the messages`).toBeLessThanOrEqual(1);
      expect(Math.abs(at.list - at.pane), `${when}: the column is centred in its pane`).toBeLessThanOrEqual(1);
      return at.list;
    };
    const alone = await aligned("no detail");
    await expect(side(page)).toHaveCount(0);
    await goalCard(page).click();
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G1$/);
    const opened = await history(page);
    await goalCard(page).click();
    await expect(side(page)).toHaveCount(1);
    expect(await history(page), "the same link again adds no visit").toEqual(opened);
    expect(await aligned("beside its goal")).toBeLessThan(alone);
    await followReport(page);
    await expect(page.locator("[data-testid=side-panel], [data-testid=detail-pane], [data-testid=todo-panel]")).toHaveCount(1);
    await expect(byId(page, "report")).toHaveCount(1);
    expect((await history(page)).length, "a step inside the detail replaces it").toBe(opened.length);
    await sideId(page, "side-back").click();
    await expect(sideId(page, "side-title")).toHaveText("목표");
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G1$/);
    await sideId(page, "side-close").click();
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
    await expect(side(page)).toHaveCount(0);
    expect(Math.abs((await aligned("closed again")) - alone)).toBeLessThanOrEqual(1);
  });
}

test("an open report keeps its object, visits, place, selection and focus at every width and back", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await openCore(page);
  await field(page).fill("이어서 쓸 말");
  await followReport(page);
  await readHeading(page);
  await sideId(page, "side-back").focus();
  await select(reportWords(page), PICKED);
  const start = await history(page);
  for (const width of [1024, 900, 899, 390, 899, 900, 1024, 1440]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(side(page)).toHaveAttribute("data-form", width < 900 ? "page" : "aside");
    await expect.soft.poll(async () => Math.abs((await readingGap(page)) - 8), { message: `${width}: the heading being read` }).toBeLessThanOrEqual(2);
    expect.soft(await selected(page), `${width}: selected text`).toBe(PICKED);
    expect.soft(await focused(page), `${width}: focus`).toBe("side-back");
    expect.soft(await history(page), `${width}: visits`).toEqual(start);
    expect.soft(await sideways(page), `${width}: the page does not scroll sideways`).toBe(0);
    await expect(side(page)).toHaveCount(1);
  }
  await sideId(page, "side-close").click();
  await expect(page).toHaveURL(/#\/talk\/ag-1$/);
  await expect(field(page)).toHaveValue("이어서 쓸 말");
});

test("a report opened from a goal's own conversation keeps the way back through it on a phone width", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await openCore(page, "#/threads/ag-1/G1");
  await byId(page, "thread-menu").click();
  await byId(page, "thread-detail").click();
  await page.getByRole("tab", { name: "결과" }).click();
  await byId(page, "detail-pane").getByTestId("report-card").first().click();
  await expect(page).toHaveURL(new RegExp(`#/reports/${REPORT_IDS.long}$`));
  await expect(byId(page, "report-lead")).toBeVisible();
  await readHeading(page);
  const start = await history(page);
  for (const width of [899, 390, 900, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(byId(page, "report-lead")).toBeVisible();
    await expect.soft.poll(async () => Math.abs((await readingGap(page)) - 8), { message: `${width}: the heading being read` }).toBeLessThanOrEqual(2);
    expect.soft(await history(page), `${width}: visits`).toEqual(start);
  }
  await page.setViewportSize({ width: 390, height: 900 });
  await expect(page.locator(".phone-main").getByTestId("report")).toBeVisible();
  await byId(page, "back").click();
  await expect(page).toHaveURL(/#\/goals\/G1$/);
  await byId(page, "back").click();
  await expect(page).toHaveURL(/#\/threads\/ag-1\/G1$/);
});

test("a scroll whose event comes only after the width has changed keeps the heading being read", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await openCore(page, "#/threads/ag-1/G1");
  await byId(page, "thread-menu").click();
  await byId(page, "thread-detail").click();
  await page.getByRole("tab", { name: "결과" }).click();
  await byId(page, "detail-pane").getByTestId("report-card").first().click();
  await expect(byId(page, "report-lead")).toBeVisible();
  await expect(page.locator(".report-diagram[aria-busy], .report-image.is-loading")).toHaveCount(0);
  // The browser may announce a scroll in the frame that already has the new width: here it always does.
  await page.evaluate(() => {
    const seen = { bars: [] as number[] }, bar = () => document.querySelector(".report-bar, .report-tools")!.getBoundingClientRect().height;
    (window as unknown as { __late: typeof seen }).__late = seen;
    let late: EventTarget | null = null;
    const hold = (event: Event) => { if (!(event.target as Node).contains(document.querySelector(".report"))) return; late = event.target; seen.bars[0] = bar(); event.stopImmediatePropagation(); };
    window.addEventListener("scroll", hold, true);
    window.addEventListener("resize", () => { window.removeEventListener("scroll", hold, true); seen.bars[1] = bar(); late!.dispatchEvent(new Event("scroll")); }, { once: true });
  });
  await readHeading(page);
  await expect.poll(() => page.evaluate(() => (window as unknown as { __late: { bars: number[] } }).__late.bars.length), { message: "the scroll's event is held back" }).toBe(1);
  await page.setViewportSize({ width: 899, height: 900 });
  await expect(page.locator(".stack").getByTestId("report-lead")).toBeVisible();
  const [before, after] = await page.evaluate(() => (window as unknown as { __late: { bars: number[] } }).__late.bars);
  expect(after - before, "the report's bar is taller at the new width").toBeGreaterThan(2);
  await expect.poll(async () => Math.abs((await readingGap(page)) - 8)).toBeLessThanOrEqual(2);
});

for (const [from, widths] of [[1280, [899, 390, 900, 1280]], [899, [900, 899]]] as const) {
  test(`${from}: words selected in a report at its own address stay selected across widths`, async ({ page }) => {
    await page.setViewportSize({ width: from, height: 900 });
    await openCore(page, `#/reports/${REPORT_IDS.long}`);
    await expect(byId(page, "report-lead")).toBeVisible();
    await select(reportWords(page), PICKED);
    for (const width of widths) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.locator(width < 900 ? ".stack" : ".split")).toBeVisible();
      await expect.poll(() => selected(page), { message: `${width}` }).toBe(PICKED);
    }
  });
}

test("words selected in a chat stay selected, and the keyboard stays in its field, across widths", async ({ page }) => {
  const words = CHAT_WORDS;
  await page.setViewportSize({ width: 1280, height: 900 });
  await openCore(page);
  await expect(goalCard(page)).toBeVisible();
  await expect(field(page)).toBeFocused();
  await select(page.locator(".agent-talk-turns"), words);
  for (const width of [899, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.locator(width < 900 ? ".stack" : ".split")).toBeVisible();
    await expect.poll(() => selected(page), { message: `${width}` }).toBe(words);
    await expect(field(page)).toBeFocused();
  }
  await byId(page, "talk-panel").click();
  await select(page.locator(".agent-talk-turns"), words);
  for (const width of [899, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(side(page)).toHaveAttribute("data-form", width < 900 ? "page" : "aside");
    // A chat that its panel covers is inert, and the browser reads no selected words there until it is uncovered.
    if (width >= 900) await expect.poll(() => selected(page), { message: `${width}, beside its panel` }).toBe(words);
  }
});

/** A chat whose words are selected at 1280 px and whose messages are held back once it is drawn anew at 899 px, with or without this device's copy. */
async function holdChatAnew(page: Page, copy = false): Promise<() => Promise<void>> {
  let held: Promise<void> | null = null, release = () => {}, core: Core | null = null;
  core = await openCore(page, "#/talk/ag-1", {
    onApi: async (route, url) => {
      if (core && url.pathname === "/api/lina/agents/ag-2/talk") { await route.fulfill({ json: { ...core.talk, agent: "ag-2" } }); return true; }
      if (url.pathname === "/api/lina/agents/ag-1/talk") await held;
      return false;
    },
    // Each message says its agent's name, so a name as long as Pesk's puts the same words at the same place.
    mutate: (_source, bodies) => { (bodies.get(routePath("agents")) as { agents: { id: string; name: string }[] }).agents.find((agent) => agent.id === "ag-2")!.name = "Mira"; },
  });
  await expect(goalCard(page)).toBeVisible();
  await field(page).fill("이어서 쓸 말");
  await select(page.locator(".agent-talk-turns"), CHAT_WORDS);
  held = new Promise((resolve) => { release = resolve; });
  if (!copy) await page.evaluate(() => { for (const key of Object.keys(localStorage)) if (key.endsWith(":talks")) localStorage.removeItem(key); });
  await page.setViewportSize({ width: 899, height: 900 });
  await expect(byId(page, copy ? "talk-copy" : "talk-loading")).toBeVisible();
  return async () => { release(); await chatDrawn(page); };
}
const CHAT_WORDS = "21번째 답이에";
/** The messages stand on the screen and the effects of that drawing have run. */
async function chatDrawn(page: Page): Promise<void> {
  await expect(page.locator(".agent-talk-turns")).toContainText(CHAT_WORDS);
  await page.evaluate(() => new Promise<void>((done) => { let left = 4; const next = () => { left -= 1; if (left) requestAnimationFrame(next); else done(); }; next(); }));
}

test("words waiting for their chat are not selected in another agent's chat with the same words", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  const release = await holdChatAnew(page);
  await page.goto("/app/#/talk/ag-2");
  await expect(byId(page, "agent-talk")).toHaveAttribute("aria-label", /Mira /);
  await chatDrawn(page);
  expect(await selected(page)).toBe("");
  await release();
  expect(await selected(page), "the first chat's late answer").toBe("");
});

test("words selected in a chat stay selected in this device's copy and when the latest messages replace it", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  const release = await holdChatAnew(page, true);
  await expect.poll(() => selected(page), { message: "in the copy" }).toBe(CHAT_WORDS);
  await release();
  await expect(byId(page, "talk-copy")).toHaveCount(0);
  await chatDrawn(page);
  expect(await selected(page), "in the latest messages").toBe(CHAT_WORDS);
});

test("words selected in a chat come back when the width crosses the layout switch twice before the next frame", async ({ page }) => {
  await page.addInitScript((wide) => {
    const real = window.matchMedia.bind(window), lists: MediaQueryList[] = [];
    window.matchMedia = (query) => { const list = real(query); if (query === wide) lists.push(list); return list; };
    (window as unknown as { __cross: (to: boolean) => void }).__cross = (to) => {
      for (const list of lists) { Object.defineProperty(list, "matches", { configurable: true, value: to }); list.dispatchEvent(new Event("change")); }
    };
  }, "(min-width: 900px)");
  let held: Promise<void> | null = null, release = () => {};
  await page.setViewportSize({ width: 1280, height: 900 });
  await openCore(page, "#/talk/ag-1", { onApi: async (_route, url) => { if (url.pathname === "/api/lina/agents/ag-1/talk") await held; return false; } });
  await expect(goalCard(page)).toBeVisible();
  await select(page.locator(".agent-talk-turns"), CHAT_WORDS);
  held = new Promise((resolve) => { release = resolve; });
  const shells = await page.evaluate(async () => {
    for (const key of Object.keys(localStorage)) if (key.endsWith(":talks")) localStorage.removeItem(key);
    const cross = (window as unknown as { __cross: (to: boolean) => void }).__cross, seen: string[] = [];
    // Each shell is drawn in a microtask, and the effects of a drawing wait for the frame.
    for (const to of [false, true]) { cross(to); for (let i = 0; i < 5; i += 1) await Promise.resolve(); seen.push(document.querySelector(".stack") ? "phone" : "wide"); }
    return seen;
  });
  expect(shells).toEqual(["phone", "wide"]);
  await expect(byId(page, "talk-loading")).toBeVisible();
  // The effects of the second drawing have run before the messages come.
  await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
  release();
  await chatDrawn(page);
  expect(await selected(page)).toBe(CHAT_WORDS);
});

test("words waiting for their chat give way to what the person selects meanwhile", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  const release = await holdChatAnew(page);
  await expect(field(page)).toBeFocused();
  // Words selected by script leave the field focused without its caret, which a person's own selection never does.
  await field(page).evaluate((el) => { const area = el as HTMLTextAreaElement; area.setSelectionRange(area.value.length, area.value.length); });
  await page.keyboard.press("Shift+ArrowLeft");
  await release();
  expect(await selected(page)).not.toBe(CHAT_WORDS);
  await page.keyboard.type("글");
  await expect(field(page)).toHaveValue("이어서 쓸 글");
});

/** Sends a new version of the long report with paragraphs added at its top, and waits until it is drawn. */
async function addAbove(page: Page, core: Core, added: number): Promise<void> {
  const socket = await core.socket();
  const key = routePath("report", REPORT_IDS.long), was = core.bodies().get(key) as { version: number; body: string; versions: { version: number; at: number }[] }, version = was.version + 1;
  core.bodies().set(key, { ...was, version, shownVersion: version, versions: [...was.versions, { ...was.versions.at(-1)!, version }], body: `${Array.from({ length: added }, (_, i) => `${version}판에 새로 넣은 ${i + 1}번째 문단입니다.`).join("\n\n")}\n\n${was.body}` });
  socket.send(JSON.stringify({ cursor: `c${version}`, events: [{ source: "reports", kind: "updated", id: REPORT_IDS.long, at: Math.floor(Date.now() / 1000) }] }));
  await expect(page.locator(".report-body")).toContainText(`${version}판에 새로 넣은 ${added}번째`);
}

test("a scroll just before a new version is drawn keeps the place it reached", async ({ page }) => {
  // The page scrolls as the new version's answer is read, so the scroll's own event comes after the drawing.
  await page.addInitScript((id) => {
    const real = window.fetch.bind(window);
    window.fetch = async (...args) => {
      const answer = await real(...args), scroll = (window as unknown as { __scroll?: () => void }).__scroll;
      if (!scroll || !answer.url.includes(`/reports/${id}`) || answer.url.includes("/images/")) return answer;
      const body = await answer.arrayBuffer();
      scroll();
      return new Response(body, { status: answer.status, headers: answer.headers });
    };
  }, REPORT_IDS.long);
  await page.setViewportSize({ width: 390, height: 900 });
  const core = await openCore(page, `#/talk/ag-1/reports/${REPORT_IDS.long}`);
  await expect(byId(page, "report-lead")).toBeVisible();
  await expect(page.locator(".report-diagram[aria-busy], .report-image.is-loading")).toHaveCount(0);
  await readHeading(page);
  await core.socket();
  await heading(page).evaluate((el) => {
    let scroller = el.parentElement!;
    while (!/auto|scroll/.test(getComputedStyle(scroller).overflowY) || scroller.scrollHeight <= scroller.clientHeight) scroller = scroller.parentElement!;
    const hook = window as unknown as { __scroll?: () => void };
    hook.__scroll = () => { delete hook.__scroll; scroller.scrollTop -= 40; };
  });
  await addAbove(page, core, 1);
  await expect.poll(async () => Math.abs((await readingGap(page)) - 48)).toBeLessThanOrEqual(2);
});

for (const [width, place] of [[1280, "talk/ag-1/reports"], [1280, "reports"], [390, "talk/ag-1/reports"]] as const) {
  for (const [change, scroll] of [["a scroll, then an image", -40], ["a scroll, then an image and a notice", -40], ["a scroll, then a new width", 6], ["an image, then a scroll", -40], ["an image that loads, then a scroll", -40]] as const) test(`${width}: ${change} in one frame in ${place} keeps the place the scroll reached`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await openCore(page, `#/${place}/${REPORT_IDS.long}`);
    await expect(byId(page, "report-lead")).toBeVisible();
    await expect(page.locator(".report-diagram[aria-busy], .report-image.is-loading")).toHaveCount(0);
    await readHeading(page);
    await heading(page).evaluate(async (el, [change, scroll]) => {
      let scroller = el.parentElement!;
      while (!/auto|scroll/.test(getComputedStyle(scroller).overflowY) || scroller.scrollHeight <= scroller.clientHeight) scroller = scroller.parentElement!;
      const report = el.closest<HTMLElement>(".report")!, image = document.createElement("div");
      image.style.height = "220px";
      const reach = () => { scroller.scrollTop += el.getBoundingClientRect().top - report.querySelector(".report-bar, .report-tools")!.getBoundingClientRect().bottom - (8 - scroll); };
      if (change === "an image, then a scroll") {
        report.querySelector(".report-body")!.prepend(image);
        await Promise.resolve();
        reach();
        return;
      }
      if (change === "an image that loads, then a scroll") {
        const picture = document.createElement("img");
        picture.style.display = "block";
        await new Promise<void>((done, fail) => {
          picture.onload = () => { reach(); done(); };
          picture.onerror = () => fail(new Error("the picture did not load"));
          picture.src = "data:image/svg+xml," + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="40" height="220"/>');
          report.querySelector(".report-body")!.prepend(picture);
        });
        if (picture.offsetHeight < 200) throw new Error("the picture has no height");
        return;
      }
      scroller.scrollTop += scroll;
      if (change === "a scroll, then a new width") report.style.width = `${Math.round(report.offsetWidth * 0.8)}px`;
      else report.querySelector(".report-body")!.prepend(image);
      // A notice above the panes moves the whole scroller down.
      if (change === "a scroll, then an image and a notice") { scroller.style.position = "relative"; scroller.style.top = "60px"; }
    }, [change, scroll] as const);
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
    expect(Math.abs((await readingGap(page)) - (8 - scroll))).toBeLessThanOrEqual(2);
  });
}

for (const [width, place] of [[1280, "talk/ag-1/reports"], [1280, "reports"], [390, "talk/ag-1/reports"]] as const) {
  test(`${width}: a new version of the report in ${place} keeps the block being read, whatever it adds above`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    const core = await openCore(page, `#/${place}/${REPORT_IDS.long}`);
    await expect(byId(page, "report-lead")).toBeVisible();
    await expect(page.locator(".report-diagram[aria-busy], .report-image.is-loading")).toHaveCount(0);
    await readHeading(page);
    for (const added of [1, 3]) {
      await addAbove(page, core, added);
      await expect.poll(async () => Math.abs((await readingGap(page)) - 8), { message: `${added} added above` }).toBeLessThanOrEqual(2);
    }
  });
}

test("a wide table scrolls in its own box and never moves the page", async ({ page }) => {
  for (const width of [1440, 1024, 900, 899, 640, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await openCore(page, `#/reports/${REPORT_IDS.long}`);
    const table = page.locator(".report-table").first();
    await expect(table).toBeVisible();
    const at = await table.evaluate((el) => ({ over: el.scrollWidth - el.clientWidth, right: Math.round(el.getBoundingClientRect().right), edge: Math.round(el.closest(".report")!.getBoundingClientRect().right), cards: getComputedStyle(el.querySelector("tr")!).display === "block" }));
    expect(at.right, `${width}`).toBeLessThanOrEqual(at.edge);
    expect(at.over === 0 || !at.cards, `${width}: ${JSON.stringify(at)}`).toBe(true);
    expect(await sideways(page), `${width}`).toBe(0);
  }
});

test("a fold the person chose and a fold made for room stay apart across widths", async ({ page }) => {
  const list = byId(page, "goal-list"), strip = byId(page, "goal-strip"), at = (width: number) => page.setViewportSize({ width, height: 900 });
  await at(1024);
  await openCore(page);
  await byId(page, "talk-panel").click();
  await expect(strip).toBeVisible();
  await at(390);
  await at(1280);
  await expect(list, "a fold made for room ends with the room").toBeVisible();
  await at(1024);
  await expect(strip).toBeVisible();
  await sideId(page, "side-close").click();
  await expect(list).toBeVisible();
  await byId(page, "toggle-goals").click();
  await expect(strip).toBeVisible();
  for (const width of [390, 1280, 1024]) await at(width);
  await expect(strip, "a chosen fold outlives every width").toBeVisible();
  await byId(page, "talk-panel").click();
  await sideId(page, "side-close").click();
  await page.reload();
  await expect(strip).toBeVisible();
});

for (const [name, count] of [["no agents", 0], ["sixty agents", 60]] as const) {
  for (const [width, height] of [[1280, 600], [1024, 480], [390, 700]] as const) {
    test(`${width}: with ${name} the to-dos, Search, Desk and Settings are reached directly`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await openCore(page, "#/talk", {
        mutate: (_source, bodies) => {
          const body = bodies.get(routePath("agents")) as { agents: { id: string; name: string }[] }, [first] = body.agents;
          bodies.set(routePath("agents"), { ...body, agents: Array.from({ length: count }, (_, i) => ({ ...first, id: `ag-${i + 1}`, name: `${LONG_NAME} ${i + 1}` })) });
        },
      });
      const reached: Record<string, () => Locator> = { "home-todos": () => byId(page, "screen-todos"), "chat-search": () => byId(page, "search-palette"), "nav-desk": () => byId(page, "screen-desk"), [width < 900 ? "nav-settings" : "nav-preferences"]: () => byId(page, width < 900 ? "screen-me" : "screen-settings") };
      for (const [id, screen] of Object.entries(reached)) {
        await page.goto("/app/#/talk");
        await expect(byId(page, id), `${width} ${id}`).toBeInViewport({ ratio: 1 });
        await byId(page, id).click();
        await expect(screen(), `${width} ${id}`).toBeVisible();
        if (id === "chat-search") await byId(page, "search-close").click();
      }
      if (width < 900) {
        await byId(page, "me-settings").getByRole("link").click();
        await expect(byId(page, "screen-settings")).toBeVisible();
      }
      expect(await sideways(page), `${width}`).toBe(0);
    });
  }
}

test("a new message and a work update move neither the reader, the focus nor the destination", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const core = await openCore(page);
  const thread = page.locator(".agent-talk-turns"), top = () => thread.evaluate((el) => Math.round(el.scrollTop));
  await expect(goalCard(page)).toBeVisible();
  await thread.hover();
  await page.mouse.wheel(0, -500);
  await expect(byId(page, "talk-jump")).toBeVisible();
  const other = page.getByRole("link", { name: "Quenna 대화" });
  await other.focus();
  const socket = await core.socket(), [place, before] = [await top(), await history(page)];
  core.talk.messages.push({ id: "m-new", role: "assistant", content: "방금 도착한 말이에요.", timestamp: Math.floor(Date.now() / 1000) } as AgentTalkHistory["messages"][number]);
  const read = page.waitForResponse((r) => r.url().includes("/agents/ag-1/talk") && r.request().method() === "GET"), items = page.waitForResponse((r) => new URL(r.url()).pathname === routePath("items"));
  socket.send(JSON.stringify({ cursor: "c2", events: [{ source: "talk", kind: "message", id: "ag-1", at: Math.floor(Date.now() / 1000) }, { source: "goals", kind: "updated", id: "G2", at: Math.floor(Date.now() / 1000) }] }));
  await Promise.all([read, items]);
  await expect(thread.getByText("방금 도착한 말이에요.")).toHaveCount(1);
  expect(await top()).toBe(place);
  await expect(other).toBeFocused();
  expect(await history(page)).toEqual(before);
});

test("Tab walks the named regions in order and Shift+Tab walks them back", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openCore(page);
  await byId(page, "talk-panel").click();
  await expect(sideId(page, "side-agent")).toBeVisible();
  const region = () => page.evaluate(() => {
    const el = document.activeElement!, box = el.closest("nav, .toolbar, .talk-pane, aside.side-panel");
    return box ? `${box.classList.contains("toolbar") ? "toolbar" : box.getAttribute("aria-label")}` : "";
  });
  const walk = async (key: string) => {
    const seen: string[] = [];
    for (let i = 0; i < 160; i += 1) {
      await page.keyboard.press(key);
      const now = await region();
      if (!now) break;
      if (now !== seen.at(-1)) seen.push(now);
    }
    return seen;
  };
  await byId(page, "nav-home").focus();
  await page.keyboard.press("Shift+Tab");
  const forward = await walk("Tab");
  expect(forward).toEqual(["메뉴", "목표", "toolbar", "Pesk"]);
  await sideId(page, "side-body").locator("button, a").last().focus();
  expect((await walk("Shift+Tab")).reverse()).toEqual(forward);
});

test("a destination chosen by keyboard and a step inside the detail keep the focus in place", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openCore(page);
  await goalCard(page).focus();
  await page.keyboard.press("Enter");
  await side(page).getByRole("tab", { name: "결과" }).click();
  await sideId(page, "report-card").first().focus();
  await page.keyboard.press("Enter");
  await expect(byId(page, "report-lead")).toBeVisible();
  const inside = () => page.evaluate(() => Boolean(document.activeElement?.closest("[data-testid=side-panel]")));
  expect.soft(await inside(), "the report took the place of the goal that held the focus").toBe(true);
  for (const title of ["목표", null]) {
    await sideId(page, "side-back").focus();
    await page.keyboard.press("Enter");
    if (title) await expect(sideId(page, "side-title")).toHaveText(title); else await expect(sideId(page, "side-agent")).toBeVisible();
    expect.soft(await inside(), `back to ${title ?? "the agent's page"}`).toBe(true);
  }
  for (const [id, screen] of [["nav-desk", "screen-desk"], ["nav-preferences", "screen-settings"]] as const) {
    await byId(page, id).focus();
    await page.keyboard.press("Enter");
    await expect(byId(page, screen)).toBeVisible();
    await expect.soft(byId(page, id)).toBeFocused();
  }
});

test("a folded control says its name beside itself while the keyboard is on it", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 800 });
  await openCore(page);
  await byId(page, "talk-panel").click();
  await expect(byId(page, "goal-strip")).toBeVisible();
  await byId(page, "nav-home").focus();
  await page.keyboard.press("Shift+Tab");
  for (const target of [byId(page, "nav-feed"), byId(page, "nav-preferences"), byId(page, "toggle-goals"), byId(page, "home-todos"), byId(page, "goal-strip").getByRole("link", { name: /^Quenna/ })]) {
    await target.focus();
    const at = await target.evaluate((el) => {
      const own = getComputedStyle(el), label = getComputedStyle(el, "::after"), box = el.getBoundingClientRect();
      return { name: el.getAttribute("aria-label"), ring: own.outlineStyle !== "none" && parseFloat(own.outlineWidth) >= 2, label: label.content.replace(/^"|"( \/ "")?$/g, ""), shown: label.display !== "none" && label.position === "fixed", left: parseFloat(label.left), right: box.right };
    });
    expect.soft(at.name).toBeTruthy();
    expect.soft(at.ring, `${at.name}: ring`).toBe(true);
    expect.soft(at.label, `${at.name}: label`).toBe(at.name);
    expect.soft(at.shown, `${at.name}: outside the strip's clip`).toBe(true);
  }
  await byId(page, "nav-feed").evaluate((el) => (el as HTMLElement).blur());
  expect(await byId(page, "nav-feed").evaluate((el) => getComputedStyle(el, "::after").content)).toBe("none");
  await expect(byId(page, "nav-home")).toHaveAttribute("aria-current", "page");
});

for (const width of [1280, 1024, 390]) {
  test(`${width}: Escape closes the top layer alone and gives the focus back`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await openCore(page);
    const opener = goalCard(page);
    await opener.focus();
    await page.keyboard.press("Enter");
    await expect(sideId(page, "side-title")).toHaveText("목표");
    if (width < 900) expect.soft(await page.evaluate(() => Boolean(document.activeElement?.closest("[data-testid=side-panel]"))), "a page that covers the chat takes the focus").toBe(true);
    if (width >= 900) {
      const search = byId(page, "chat-search");
      await search.focus();
      await page.keyboard.press("Enter");
      await expect(byId(page, "search-palette").getByRole("textbox")).toBeFocused();
      await page.keyboard.press("Escape");
      await expect(byId(page, "search-palette")).toHaveCount(0);
      await expect(side(page), "the detail under the search stays").toBeVisible();
      await expect.soft(search, "the search gives the focus back").toBeFocused();
    }
    await side(page).getByRole("tab", { name: "결과" }).focus();
    await page.keyboard.press("Escape");
    await expect(side(page)).toHaveCount(0);
    await expect.soft(opener, "the opener has the focus again").toBeFocused();
    // A detail opened by its address has no opener: the control that opens it stands in.
    await page.goto("/app/#/talk/ag-1/items/G1");
    await page.reload();
    await expect(sideId(page, "side-title")).toHaveText("목표");
    await sideId(page, "side-close").focus();
    await page.keyboard.press("Escape");
    await expect(side(page)).toHaveCount(0);
    await expect.soft(byId(page, "talk-panel"), "the surviving neighbour").toBeFocused();
  });
}

const panelRow = (page: Page) => sideId(page, "side-body").getByRole("button").first();
for (const width of [899, 390]) {
  for (const [name, held, next] of [
    ["the composer", field, (page: Page) => sideId(page, "side-close")],
    ["the panel button", (page: Page) => byId(page, "talk-panel"), (page: Page) => sideId(page, "side-close")],
    ["a row inside the panel", panelRow, panelRow],
  ] as const) {
    test(`${width}: a panel that comes to cover the chat holds the keyboard that was on ${name}`, async ({ page }) => {
      const errors: string[] = [];
      page.on("pageerror", (error) => errors.push(error.message));
      await page.setViewportSize({ width: 1280, height: 900 });
      await openCore(page, "#/talk/ag-1/me");
      await expect(side(page)).toHaveAttribute("data-form", "aside");
      await held(page).focus();
      for (const [to, form] of [[width, "page"], [1280, "aside"]] as const) {
        await page.setViewportSize({ width: to, height: 900 });
        await expect(side(page)).toHaveAttribute("data-form", form);
        await expect(next(page), `${to}`).toBeFocused();
      }
      expect(errors).toEqual([]);
    });
  }
}

async function holdForRecent(page: Page, id: string): Promise<void> {
  await byId(page, id).hover();
  await page.mouse.down();
  await expect(page.locator(".recent-tabs")).toBeVisible();
  await page.mouse.up();
}

for (const [opener, visit] of [["nav-home", "#/talk/ag-1"], ["nav-desk", "#/desk/notes/plan.md"], ["nav-feed", "#/feed/a/first"]] as const) {
  test(`Escape in the recent screens of ${opener} gives the focus back to it`, async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await openCore(page);
    await page.goto(`/app/${visit}`);
    await expect(byId(page, opener)).toHaveAttribute("aria-current", "page");
    await holdForRecent(page, opener);
    await page.locator(".recent-tabs a").first().focus();
    await page.keyboard.press("Escape");
    await expect(page.locator(".recent-tabs")).toHaveCount(0);
    await expect(byId(page, opener)).toBeFocused();
  });
}

test("mouse-opened recent screens stay available until selection, Close or focus leaving the rail", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openCore(page, "#/talk/ag-1");
  const list = page.locator(".recent-tabs");
  await holdForRecent(page, "nav-home");
  await list.getByRole("button").click();
  await expect(list).toHaveCount(0);
  await holdForRecent(page, "nav-home");
  await list.getByRole("link").first().click();
  await expect(list).toHaveCount(0);
  await holdForRecent(page, "nav-home");
  await field(page).click();
  await expect(field(page)).toBeFocused();
  await expect(list).toHaveCount(0);
});

test("a recent screen that is chosen keeps the focus it takes, away from the rail", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openCore(page);
  await page.goto("/app/#/settings/history");
  await expect(byId(page, "setting-page")).toBeVisible();
  await byId(page, "nav-desk").click();
  await expect(byId(page, "screen-desk")).toBeVisible();
  await holdForRecent(page, "nav-settings");
  await page.locator(".recent-tabs a").first().focus();
  await page.keyboard.press("Enter");
  await expect(byId(page, "setting-page")).toBeVisible();
  await expect(page.locator(".recent-tabs")).toHaveCount(0);
  await expect(byId(page, "nav-settings")).not.toBeFocused();
  await holdForRecent(page, "nav-home");
  await page.locator(".recent-tabs a", { hasText: "Pesk" }).focus();
  await page.keyboard.press("Enter");
  await expect(page.locator(".recent-tabs")).toHaveCount(0);
  await expect(field(page)).toBeFocused();
});

test("Escape over a goal's detail closes the search first, then the recent screens, then the detail", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openCore(page, "#/threads/ag-1/G1");
  await byId(page, "thread-menu").click();
  await byId(page, "thread-detail").click();
  await expect(byId(page, "detail-pane")).toBeVisible();
  await page.keyboard.press("Control+k");
  await expect(byId(page, "search-palette")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(byId(page, "search-palette")).toHaveCount(0);
  await expect(byId(page, "detail-pane")).toBeVisible();
  const home = (await byId(page, "nav-home").boundingBox())!;
  await page.mouse.move(home.x + 10, home.y + 10);
  await page.mouse.down();
  await expect(page.locator(".recent-tabs")).toBeVisible();
  await page.mouse.up();
  await page.keyboard.press("Escape");
  await expect(page.locator(".recent-tabs")).toHaveCount(0);
  await expect(byId(page, "detail-pane")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(byId(page, "detail-pane")).toHaveCount(0);
});

test("the recent screens list has a visible edge in the dark and light themes at 390 and 1440", async ({ page }) => {
  const dark = await page.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches);
  for (const [width, height] of [[390, 844], [1440, 900]] as const) {
    await page.setViewportSize({ width, height });
    await openCore(page, "#/talk/ag-1");
    if (width < 900) {
      await byId(page, "chat-back").click();
      await expect(byId(page, "agent-talk")).toBeHidden();
      await expect(byId(page, "nav-home")).toBeVisible();
    }
    await holdForRecent(page, "nav-home");
    const menu = page.locator(".recent-tabs");
    const m = await menu.evaluate((el) => {
      const style = getComputedStyle(el);
      const behind = document.querySelector(".goal-list, .phone-main, .content") ?? document.body;
      const borderAlpha = (() => {
        const match = /rgba?\(([^)]+)\)/.exec(style.borderTopColor);
        if (!match) return 0;
        const parts = match[1].split(",").map((s) => Number(s.trim()));
        return parts.length === 4 ? parts[3] : 1;
      })();
      return {
        bg: style.backgroundColor,
        behindBg: getComputedStyle(behind).backgroundColor,
        borderWidth: parseFloat(style.borderTopWidth),
        borderAlpha,
        shadow: style.boxShadow,
      };
    });
    const label = `${dark ? "dark" : "light"} ${width} ${JSON.stringify(m)}`;
    expect(m.bg !== m.behindBg || (m.borderWidth >= 1 && m.borderAlpha > 0), label).toBe(true);
    if (dark) {
      expect(m.bg, label).not.toBe(m.behindBg);
      expect(m.borderWidth >= 1 && m.borderAlpha > 0, label).toBe(true);
    } else {
      expect(m.borderWidth >= 1 && m.borderAlpha > 0, label).toBe(true);
      expect(m.shadow, label).not.toBe("none");
    }
    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
    await expect(byId(page, "nav-home")).toBeFocused();
  }
});

test("the Home label is not drawn over the recent screens list at 1280 and 1440", async ({ page }) => {
  const dark = await page.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches);
  for (const [width, height] of [[1280, 800], [1440, 900]] as const) {
    await page.setViewportSize({ width, height });
    await openCore(page, "#/talk/ag-1");
    await holdForRecent(page, "nav-home");
    await page.keyboard.press("Escape");
    await expect(page.locator(".recent-tabs")).toHaveCount(0);
    await expect(byId(page, "nav-home")).toBeFocused();
    const shown = await byId(page, "nav-home").evaluate((el) => getComputedStyle(el, "::after").content);
    expect(shown, `${dark ? "dark" : "light"} ${width} after Escape`).not.toBe("none");
    await holdForRecent(page, "nav-home");
    await expect(page.locator(".recent-tabs")).toBeVisible();
    const over = await byId(page, "nav-home").evaluate((el) => getComputedStyle(el, "::after").content);
    expect(over, `${dark ? "dark" : "light"} ${width} while the list is open`).toBe("none");
    await page.keyboard.press("Escape");
    await expect(page.locator(".recent-tabs")).toHaveCount(0);
  }
});

// A shadow behind a round corner can show through. Compare only pixels wholly on the list.
async function listUnchanged(page: Page, list: Locator): Promise<boolean> {
  const box = (await list.boundingBox())!, radius = await list.evaluate((el) => parseFloat(getComputedStyle(el).borderTopLeftRadius));
  const clip = { x: box.x, y: box.y, width: Math.ceil(box.width), height: Math.ceil(box.height) };
  const shown = await page.screenshot({ clip, animations: "disabled" });
  const bare = await page.screenshot({ clip, animations: "disabled", style: ":focus-visible::before, :focus-visible::after { visibility: hidden !important; }" });
  if (shown.equals(bare)) return true;
  return page.evaluate(async ({ images, box, radius }) => {
    const pixels = await Promise.all(images.map(async (png) => {
      const image = await createImageBitmap(new Blob([Uint8Array.from(atob(png), (c) => c.charCodeAt(0))], { type: "image/png" }));
      const ctx = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
      ctx.drawImage(image, 0, 0);
      return new Uint32Array(ctx.getImageData(0, 0, image.width, image.height).data.buffer);
    }));
    return pixels[0].every((pixel, i) => {
      if (pixel === pixels[1][i]) return true;
      const x = i % Math.ceil(box.width), y = Math.floor(i / Math.ceil(box.width));
      const dx = Math.max(0, radius - x, x + 1 - box.width + radius);
      const dy = Math.max(0, radius - y, y + 1 - box.height + radius);
      return Math.hypot(dx, dy) > radius;
    });
  }, { images: [shown.toString("base64"), bare.toString("base64")], box, radius });
}

for (const [width, height] of [[1280, 800], [1440, 900]] as const) {
  test(`${width}: Tab through recent screens uncovers the folded goal controls`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await openCore(page, "#/threads/ag-1/G1");
    await byId(page, "toggle-goals").click();
    await holdForRecent(page, "nav-home");
    const list = page.locator(".recent-tabs");
    for (const id of ["nav-feed", "nav-desk", "chat-search", "nav-preferences", "nav-settings"]) {
      await page.keyboard.press("Tab");
      await expect(byId(page, id)).toBeFocused();
      await expect(list).toBeVisible();
    }
    await page.keyboard.press("Tab");
    await expect(list.getByRole("link").first()).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(list.getByRole("button")).toBeFocused();
    for (const id of ["toggle-goals", "home-todos"]) {
      await page.keyboard.press("Tab");
      const icon = byId(page, id);
      await expect(icon).toBeFocused();
      await expect(list).toHaveCount(0);
      await expect(icon.and(page.locator(":focus-visible"))).toHaveCount(1);
      expect(await icon.evaluate(el => {
        const { x, y, width, height } = el.getBoundingClientRect();
        const cx = x + width / 2, cy = y + height / 2;
        const points = [[cx, cy], [x + 1, cy], [x + width - 1, cy], [cx, y + 1], [cx, y + height - 1]];
        return parseFloat(getComputedStyle(el).outlineWidth) > 0 &&
          points.every(([px, py]) => el.contains(document.elementFromPoint(px, py)));
      })).toBe(true);
    }
  });

  test(`${width}: Shift+Tab out of recent screens leaves focus on the last rail button`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await openCore(page, "#/threads/ag-1/G1");
    await holdForRecent(page, "nav-home");
    const list = page.locator(".recent-tabs");
    await list.getByRole("link").first().focus();
    await page.keyboard.press("Shift+Tab");
    await expect(byId(page, "nav-settings")).toBeFocused();
    await expect(list).toHaveCount(0);
  });

  test(`${width}: names leave recent screens clear and stay readable beside unobstructed icons`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await page.clock.setFixedTime(Date.now());
    const core = await openCore(page, "#/threads/ag-1/G1");
    await core.socket();
    await byId(page, "toggle-goals").click();
    const strip = byId(page, "goal-strip"), list = page.locator(".recent-tabs");
    const agents = strip.locator('a[href^="#/talk/"]');
    await expect(agents).toHaveCount(3);
    const rail = ["brand-home", "nav-home", "nav-feed", "nav-desk", "chat-search", "nav-preferences", "nav-settings"].map((id) => byId(page, id));
    const icons = [...rail, byId(page, "toggle-goals"), byId(page, "home-todos"), ...await agents.all()];
    await holdForRecent(page, "nav-home");
    await page.mouse.move(width - 1, height - 1);
    await expect(list.getByRole("link", { name: "릴리스 노트 정리" })).toBeVisible();
    await page.evaluate(async () => { await document.fonts.ready; });
    await page.keyboard.press("Tab");
    const seen = new Set<string>();
    for (const open of [true, false]) {
      if (!open) {
        await page.keyboard.press("Escape");
        await expect(list).toHaveCount(0);
      }
      for (const icon of open ? rail : icons) {
        await icon.focus();
        await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => done())));
        await settledAnimations(page);
        await expect(icon.and(page.locator(":focus-visible"))).toHaveCount(1);
        await expect(icon).toHaveAttribute("aria-label", /\S/);
        const name = await icon.getAttribute("aria-label"), at = (await icon.boundingBox())!;
        const when = `${name} ${open ? "with recent screens" : "after Escape"}`;
        if (open) {
          await expect(list).toBeVisible();
          const box = (await list.boundingBox())!;
          expect.soft(await listUnchanged(page, list), `${when} leaves the list alone`).toBe(true);
          const clear = at.y >= box.y + box.height || at.y + at.height <= box.y;
          seen.add(clear ? "clear" : "beside");
          if (!clear) continue;
        }
        const label = await icon.evaluate((el) => getComputedStyle(el, "::after").content.replace(/^"|"( \/ "")?$/g, ""));
        expect.soft(label, when).toBe(name);
        const clip = { x: Math.ceil(at.x + at.width), y: Math.floor(at.y), width: 260, height: Math.ceil(at.height) };
        const shown = await page.screenshot({ clip, animations: "disabled" });
        const blank = await page.screenshot({ clip, animations: "disabled", style: ":focus-visible::after { color: transparent !important; }" });
        expect.soft(shown.equals(blank), `${when} shows its name beside itself`).toBe(false);
      }
    }
    expect(seen).toEqual(new Set(["clear", "beside"]));
  });
}

test("the status strip stays over the composer while one of its lists is open beside the rail", async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 800 });
  await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&cards=demo&live=down", "연결 중");
  const list = page.locator(".talk-mention"), text = byId(page, "agent-talk").getByRole("textbox", { name: "메시지" });
  const strip = page.locator(".bottombar"), words = strip.getByTestId("freshness-line");
  const checkStrip = async (state: string, pushed = false) => {
    await expect(words).toBeVisible();
    await expect(words).toHaveText("연결 중", { useInnerText: true });
    const { samples, unexpected } = await strip.evaluate((bar, pushed) => {
      const box = bar.getBoundingClientRect(), style = getComputedStyle(bar);
      const front = pushed ? document.querySelector(".stack[data-rail] > .phone-page") : bar;
      const misses = new Set<string>();
      let samples = 0;
      // Stay inside the straight sides, clear of both rounded bottom corners.
      const left = box.left + parseFloat(style.borderBottomLeftRadius), right = box.right - parseFloat(style.borderBottomRightRadius);
      for (let x = left + 2; x < right; x += 8) for (let y = box.top + 2; y < box.bottom; y += 8) {
        samples++;
        const hit = document.elementFromPoint(x, y);
        if (!front?.contains(hit)) misses.add(hit?.className ?? "no hit");
      }
      return { samples, unexpected: [...misses] };
    }, pushed);
    expect(samples, state).toBeGreaterThan(0);
    expect(unexpected, state).toEqual([]);
  };
  await expect(list).toHaveCount(0);
  await checkStrip("closed");
  for (const opener of ["choose-goal", "talk-quote-open"]) {
    await byId(page, opener).click();
    await expect(list).toBeVisible();
    await checkStrip(opener);
    await byId(page, opener).click();
    await expect(list).toHaveCount(0);
  }
  await text.pressSequentially("@");
  await expect(list).toBeVisible();
  await checkStrip("@");
  await byId(page, "talk-panel").click();
  await expect(byId(page, "side-panel")).toBeVisible();
  await expect(page.locator(".phone-main[inert]").getByTestId("mention-list")).toHaveCount(1);
  await checkStrip("pushed page", true);
});

test("a resize across the layout switch keeps the keyboard on the LINA symbol", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await openCore(page);
  const symbol = byId(page, "brand-home");
  await symbol.focus();
  for (const width of [899, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.locator(width < 900 ? ".stack" : ".split")).toBeVisible();
    await expect(symbol, `${width}`).toBeFocused();
  }
});

test("a side panel opens in its final form at once, near the narrowest room", async ({ page }) => {
  for (const width of [900, 1024, 1042, 1058]) {
    await page.setViewportSize({ width, height: 900 });
    await openCore(page);
    await page.evaluate(() => {
      const seen: string[] = [];
      (window as unknown as { __forms: string[] }).__forms = seen;
      new MutationObserver((records) => {
        for (const record of records) {
          for (const node of record.addedNodes) if (node instanceof HTMLElement) { const panel = node.matches("[data-testid=side-panel]") ? node : node.querySelector("[data-testid=side-panel]"); if (panel) seen.push(`added ${panel.getAttribute("data-form")}`); }
          if (record.type === "attributes") { const el = record.target as HTMLElement; if (record.attributeName === "inert" ? el.matches(".talk-pane") : el.matches("[data-testid=side-panel]")) seen.push(`${record.attributeName} ${el.getAttribute(record.attributeName!)}`); }
        }
      }).observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["inert", "data-form"] });
    });
    await goalCard(page).focus();
    await page.keyboard.press("Enter");
    await expect(side(page)).toHaveAttribute("data-form", "aside");
    await expect(sideId(page, "side-title")).toHaveText("목표");
    expect.soft(await page.evaluate(() => (window as unknown as { __forms: string[] }).__forms), `${width}`).toEqual(["added aside"]);
    await expect.soft(goalCard(page), `${width}: the opener keeps the focus`).toBeFocused();
  }
});

test("the list and its strip hand the focus to each other when room decides", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await openCore(page, "#/talk/ag-1/items/G1");
  const strip = byId(page, "goal-strip"), list = byId(page, "goal-list");
  await expect(strip).toBeVisible();
  await strip.getByRole("link", { name: /^Quenna/ }).focus();
  await page.keyboard.press("Escape");
  await expect(list).toBeVisible();
  await expect.soft(list.getByRole("link", { name: "Quenna 대화" })).toBeFocused();
  await page.setViewportSize({ width: 1280, height: 900 });
  await byId(page, "talk-panel").click();
  const row = list.locator('.goal-row[data-goal="G2"] a');
  await row.focus();
  await page.setViewportSize({ width: 1024, height: 900 });
  await expect(strip).toBeVisible();
  await expect.soft(strip.getByRole("link", { name: /^Mirel/ }), "a goal's row gives way to its agent").toBeFocused();
  await byId(page, "home-todos").focus();
  await page.setViewportSize({ width: 1280, height: 900 });
  await expect(list).toBeVisible();
  await expect.soft(byId(page, "home-todos")).toBeFocused();
});

test("at 200% zoom the page and its primary controls fit", async ({ page }) => {
  // Zoom halves the layout viewport: 1440 x 900, 1280 x 800 and 1024 x 768 as the page sees them.
  for (const [width, height] of [[720, 450], [640, 400], [512, 384]] as const) {
    await page.setViewportSize({ width, height });
    for (const [hash, controls] of [["#/talk", ["home-todos", "chat-search", "nav-desk", "nav-settings"]], ["#/talk/ag-1", ["chat-back", "talk-panel"]], ["#/talk/ag-1/items/G1", ["side-back", "side-close"]], [`#/reports/${REPORT_IDS.long}`, ["back"]], ["#/todos", [width < 600 ? "nav-todos" : "back"]]] as const) {
      await openCore(page, hash);
      for (const id of controls) await expect(byId(page, id).first(), `${width} ${hash} ${id}`).toBeInViewport({ ratio: 1 });
      if (hash === "#/talk/ag-1") await expect(field(page), `${width} composer`).toBeInViewport({ ratio: 1 });
      expect(await sideways(page), `${width} ${hash}`).toBe(0);
    }
  }
});

const LONG_WORD = "분기결산첨부자료최종확인본공유대상거래처담당자목록";
const APPROVAL = {
  id: "ap-long", kind: "todo", state: "not_started", title: "secret_share", detail: [], since: 0, line: "", agent: "ag-1", doer: null, on_person: true, goal_id: null, task_id: null, conversation_id: null, due: null,
  todo: { answer: null, answered_by: null, answer_source: null, note: null, opened_by: "agent", judgement: true, shown: true, went_ahead: false, endable: false, assignedAgent: null, prepared: null, material: "", options: ["approve", "reject"], reason: "", recommend: "", accepts: { options: ["approve", "reject"], reason: null }, reopen: { allowed: false, reason: "not_reopenable" } },
} as unknown as TodoItem;

for (const width of [390, 1280]) {
  for (const place of ["talk/ag-1", "todos"]) {
    test(`${width}: with the text alone doubled an approval in ${place} shows every word and both choices`, async ({ page }, info) => {
      await page.setViewportSize({ width, height: 844 });
      const base = approvalOf("secret-share");
      const approval = { ...base, target: LONG_WORD, data: { ...base.data, title: LONG_WORD, valid_until: Math.floor(Date.now() / 1000) + 3_000 }, words: { ...base.words, action: "분기결산첨부자료공유승인", about: LONG_WORD, beside: ["1,250,000원", LONG_WORD, "7일 유효"], text: LONG_WORD } };
      const item = { ...APPROVAL, todo: { ...APPROVAL.todo, approval } } as TodoItem;
      await openCore(page, `#/${place}`, {
        mutate: (_source, bodies) => { (bodies.get(routePath("items")) as Items).items.push(item); },
        talk: { agent: "ag-1", session_id: "s", messages: [{ id: "m", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: item.id } }] },
      });
      if (place === "todos") await page.locator(`[data-id="${item.id}"] .todo-decision`).click();
      const card = page.locator(`[data-testid=item-card][data-item="${item.id}"]:visible`);
      await expect(card.locator(".item-card-tile")).toHaveText(["승인", "거절"]);
      // Every size doubles as drawn and nothing else does, as an enlarged-text setting leaves the layout width alone.
      await page.evaluate(() => { for (const [el, size] of [...document.querySelectorAll<HTMLElement>("#app *")].map((el) => [el, parseFloat(getComputedStyle(el).fontSize)] as const)) el.style.fontSize = `${size * 2}px`; });
      await settledAnimations(page);
      await expect(card).toContainText("1,250,000원");
      const cut = await card.evaluate((root) => {
        const outer = root.getBoundingClientRect(), out: string[] = [];
        for (const el of root.querySelectorAll<HTMLElement>(".item-card-title, .item-card-command, .item-card-status > span, .item-card-word")) {
          const style = getComputedStyle(el), range = document.createRange();
          range.selectNodeContents(el);
          const rects = [...range.getClientRects()].filter((r) => r.width), lines = new Set(rects.map((r) => Math.round(r.top))).size;
          // The ink of a line takes the face's ascent and descent, whatever line height it was given.
          const needs = lines * parseFloat(style.fontSize) * 1.17, gets = Math.min(el.getBoundingClientRect().height, lines * parseFloat(style.lineHeight)), name = el.textContent!.slice(0, 12);
          if (gets + 1 < needs) out.push(`${name}: ${lines} lines need ${Math.round(needs)} and get ${Math.round(gets)}`);
          for (const r of rects) if (r.left < outer.left - 1 || r.right > outer.right + 1 || r.top < outer.top - 1 || r.bottom > outer.bottom + 1) { out.push(`${name}: outside the card`); break; }
        }
        for (const tile of root.querySelectorAll<HTMLElement>(".item-card-tile")) { const box = tile.getBoundingClientRect(), word = tile.querySelector(".item-card-word")!.getBoundingClientRect(); if (word.height > box.height + 1 || word.width > box.width + 1) out.push(`${tile.textContent}: ${Math.round(word.width)}x${Math.round(word.height)} in ${Math.round(box.width)}x${Math.round(box.height)}`); }
        return out;
      });
      await page.screenshot({ path: info.outputPath("doubled.png") });
      expect.soft(cut).toEqual([]);
      for (const part of [".item-card-title", ".item-card-command", ".item-card-status", ".item-card-tile >> nth=0", ".item-card-tile >> nth=1"]) {
        const target = card.locator(part);
        await target.scrollIntoViewIfNeeded();
        await expect.soft(target, `${part} can be brought into view whole`).toBeInViewport({ ratio: 0.99 });
      }
      expect.soft(await sideways(page)).toBe(0);
    });
  }
}

test("the wide, folded and single-pane states hold with long Korean names", async ({ page }, info) => {
  for (const [state, width, inset] of [["wide", 1440, 0], ["folded", 1024, 0], ["single", 390, 0], ["keyboard", 390, 320]] as const) {
    await page.setViewportSize({ width, height: 844 });
    await openCore(page, state === "keyboard" ? "#/talk/ag-1" : "#/talk/ag-1/items/G1", {
      mutate: (_source, bodies) => { const body = bodies.get(routePath("agents")) as { agents: { name: string }[] }; body.agents.forEach((agent, i) => { agent.name = `${LONG_NAME}${i + 1}`; }); },
    });
    if (inset) { await page.evaluate((px) => document.documentElement.style.setProperty("--keyboard-inset", `${px}px`), inset); await field(page).focus(); }
    else { await expect(sideId(page, "side-title")).toHaveText("목표"); await page.keyboard.press("Tab"); await sideId(page, "side-back").focus(); }
    await settledAnimations(page);
    expect(await sideways(page), state).toBe(0);
    if (inset) expect((await field(page).boundingBox())!.y + (await field(page).boundingBox())!.height, "the field stands above the keyboard").toBeLessThanOrEqual(844 - inset);
    else expect(await focused(page), state).toBe("side-back");
    const name = `${state}-${info.project.name}.png`;
    await page.screenshot({ path: process.env.LINA_SHOTS ? `${process.env.LINA_SHOTS}/${name}` : info.outputPath(name) });
  }
});

test("the synthetic chat's report link opened twice shows one report", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo&reports=demo");
  const card = byId(page, "agent-talk").getByTestId("report-card").first();
  await card.click();
  await expect(byId(page, "report-lead")).toBeVisible();
  const once = await history(page);
  await card.click();
  await expect(byId(page, "report")).toHaveCount(1);
  expect(await history(page)).toEqual(once);
});

test("a modal keeps the keyboard inside it and gives it back to its opener", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await gotoSynthetic(page, "#/me");
  await byId(page, "person").click();
  const menu = byId(page, "profile-menu");
  await expect(menu).toBeVisible();
  const controls = await menu.locator("button:not(:disabled), a[href]").count();
  expect(controls).toBeGreaterThan(2);
  for (const key of ["Tab", "Shift+Tab"]) {
    const reached = new Set<string>();
    for (let i = 0; i < controls * 2 + 4; i += 1) {
      await page.keyboard.press(key);
      // The browser may stop at the document itself between the last control and the first. Nothing behind the modal takes the focus.
      const at = await page.evaluate(() => { const el = document.activeElement!; return el === document.body ? "page" : `${el.closest("dialog") ? "in" : "out"}: ${el.getAttribute("data-testid") ?? el.textContent}`; });
      expect(at, key).not.toMatch(/^out/);
      reached.add(at);
    }
    expect([...reached].filter((at) => at.startsWith("in")).length, `${key} goes round the modal`).toBeGreaterThan(2);
  }
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(byId(page, "person")).toBeFocused();
});

for (const width of [1280, 390, 320]) {
  test(`${width}: a long agent name leaves the message's time and reply button in view`, async ({ page }) => {
    await page.setViewportSize({ width, height: 844 });
    await openCore(page, "#/talk/ag-1", {
      mutate: (_source, bodies) => { const body = bodies.get(routePath("agents")) as { agents: { name: string }[] }; body.agents.forEach((agent, i) => { agent.name = `${LONG_NAME}${i + 1}`; }); },
    });
    const by = page.locator(".talk-by").last();
    await expect(by).toBeVisible();
    await settledAnimations(page);
    const row = (await by.boundingBox())!;
    expect(row.x + row.width).toBeLessThanOrEqual(width);
    expect(await by.locator(".talk-name").evaluate((el) => el.scrollWidth - el.clientWidth), "the whole name is readable").toBeLessThanOrEqual(0);
    for (const part of [by.locator(".talk-time"), by.locator(".talk-reply-button")]) {
      const box = (await part.boundingBox())!;
      expect(box.width).toBeGreaterThan(0);
      expect(box.x + box.width).toBeLessThanOrEqual(row.x + row.width + 0.5);
    }
  });
}
