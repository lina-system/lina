import { expect, test, type Page } from "@playwright/test";
import { BOARD_BASE, viewPath } from "../../client/src/api/client";
import { SyntheticViews, VIEW_EXAMPLES } from "../src/data/synthetic-views";
import { APP, LIST_ROUTES, serveCore, wav } from "./helpers";

test.use({ serviceWorkers: "block" });

const PICTURE = "web/public/icons/icon-512.png";
const GOALS = [["#/threads/ag-1/G1", "첫째 목표에 쓰던 글"], ["#/threads/ag-2/G2", "둘째 목표에 쓰던 글"]] as const;
const CHAT = "대화에 쓰던 글";
const field = (page: Page) => page.getByRole("textbox", { name: "메시지" });
const pictures = (page: Page) => page.locator(".agent-talk-form img");
const running = (page: Page) => page.locator('script[type="module"][src]').getAttribute("src");
const go = (page: Page, hash: string) => page.evaluate((next) => { location.hash = next; }, hash);

async function serveBuilds(page: Page) {
  let deployed = false, held: Promise<void> | null = null;
  const html = await (await page.request.get("/app/")).text();
  await page.route((url) => url.pathname === "/app/", async (route) => {
    if (route.request().isNavigationRequest()) await held;
    await route.fulfill({ contentType: "text/html; charset=utf-8", body: deployed ? html.replace(/(assets\/index-[^"]+\.js)"/, '$1?build=next"') : html });
  });
  return {
    deploy: () => { deployed = true; },
    holdPage: () => { let open = () => {}; held = new Promise((resolve) => { open = resolve; }); return open; },
  };
}

/** Holds every opening of the drafts' database until `letGo`, as a slow disk would. */
async function holdDrafts(page: Page) {
  await page.evaluate(() => {
    const open = IDBFactory.prototype.open;
    const gate = new Promise<void>((resolve) => { Object.assign(window, { letGo: resolve }); });
    IDBFactory.prototype.open = function (...args) {
      const real = open.apply(this, args), slow = { result: null as unknown, onsuccess: () => {}, onupgradeneeded: () => {} };
      real.onupgradeneeded = () => { slow.result = real.result; slow.onupgradeneeded(); };
      real.onsuccess = () => void gate.then(() => { slow.result = real.result; slow.onsuccess(); });
      return slow as unknown as IDBOpenDBRequest;
    };
  });
  return () => page.evaluate(() => (window as unknown as { letGo(): void }).letGo());
}

/** The keys of the kept drafts, after writing `add`. */
const keptKeys = (page: Page, add: Readonly<Record<string, string>> = {}) => page.evaluate((records) => new Promise<string[]>((resolve, reject) => {
  const opening = indexedDB.open("lina-app", 1);
  opening.onupgradeneeded = () => opening.result.createObjectStore("drafts");
  opening.onerror = () => reject(opening.error);
  opening.onsuccess = () => {
    const drafts = opening.result.transaction("drafts", "readwrite").objectStore("drafts");
    for (const [key, record] of Object.entries(records)) drafts.put(record, key);
    const keys = drafts.getAllKeys();
    keys.onsuccess = () => { opening.result.close(); resolve(keys.result.map(String)); };
  };
}), add);

async function writeChat(page: Page) {
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await field(page).fill(CHAT);
  await page.locator('input[type="file"]').first().setInputFiles(PICTURE);
  await expect(pictures(page)).toHaveCount(1);
}

async function offerNewBuild(page: Page, deploy: () => void) {
  deploy();
  await page.evaluate(() => { document.dispatchEvent(new Event("visibilitychange")); });
  await expect(page.getByTestId("update-offer")).toBeVisible();
}
const press = (page: Page) => page.getByTestId("update-offer").getByRole("button", { name: "새로고침" }).click();

test("an open tab offers a new build and keeps every unsent draft through the reload", async ({ page }) => {
  // Plain http on a private network has no randomUUID.
  await page.addInitScript(() => { Object.defineProperty(crypto, "randomUUID", { value: undefined }); });
  const { deploy } = await serveBuilds(page);
  await page.goto(`${APP}${GOALS[0][0]}`);
  for (const [hash, text] of GOALS) {
    await go(page, hash);
    await expect(field(page)).toHaveValue("");
    await field(page).fill(text);
  }
  await page.locator('input[type="file"]').first().setInputFiles(PICTURE);
  await expect(pictures(page)).toHaveCount(1);
  await go(page, "#/talk/ag-1");
  await writeChat(page);
  const before = await running(page);
  await offerNewBuild(page, deploy);
  const offer = page.getByTestId("update-offer");
  await expect.poll(async () => { const [box, form] = [await offer.boundingBox(), await page.locator(".agent-talk-form").boundingBox()]; return box!.y + box!.height <= form!.y; }).toBe(true);
  expect(await running(page)).toBe(before);
  await expect(field(page)).toHaveValue(CHAT);

  await Promise.all([page.waitForEvent("load"), press(page)]);
  await expect(field(page)).toHaveValue(CHAT);
  expect(await running(page)).toBe(`${before}?build=next`);
  await expect(page).toHaveURL(/#\/talk\/ag-1$/);
  await expect(pictures(page)).toHaveCount(1);
  await expect(offer).toHaveCount(0);
  await expect.poll(() => keptKeys(page)).toEqual([]);
  const sent = page.getByTestId("talk-mine").filter({ hasText: /쓰던 글/ });
  await expect(sent).toHaveCount(0);
  for (const [index, [hash, text]] of GOALS.entries()) {
    await go(page, hash);
    await expect(field(page)).toHaveValue(text);
    await expect(pictures(page)).toHaveCount(index);
    await expect(sent).toHaveCount(0);
  }
});

test("text typed after the press is kept, an open Hangul syllable too, and the page takes none once it is leaving", async ({ page }) => {
  const { deploy, holdPage } = await serveBuilds(page);
  await page.goto(`${APP}#/talk/ag-1`);
  await writeChat(page);
  await offerNewBuild(page, deploy);
  const letGo = await holdDrafts(page), openPage = holdPage();
  await press(page);
  await field(page).press("End");
  await page.keyboard.type(" 더");
  await (await page.context().newCDPSession(page)).send("Input.imeSetComposition", { text: "요", selectionStart: 1, selectionEnd: 1 });
  await expect(field(page)).toHaveValue(`${CHAT} 더요`);
  // Nothing can be read from a page that is being left, so it writes down its own last words.
  await field(page).evaluate((area: HTMLTextAreaElement) => { window.addEventListener("pagehide", () => sessionStorage.setItem("last-words", area.value)); });
  const leaving = page.waitForRequest((request) => request.isNavigationRequest()), loaded = page.waitForEvent("load");
  await letGo();
  await leaving;
  await page.keyboard.type(" 끝");
  openPage();
  await loaded;
  expect(await page.evaluate(() => sessionStorage.getItem("last-words"))).toBe(`${CHAT} 더요`);
  await expect(field(page)).toHaveValue(`${CHAT} 더요`);
  await expect(pictures(page)).toHaveCount(1);
});

test("a message sent after the press does not come back as a draft", async ({ page }) => {
  const { deploy } = await serveBuilds(page);
  await page.goto(`${APP}#/talk/ag-1`);
  await writeChat(page);
  await offerNewBuild(page, deploy);
  const letGo = await holdDrafts(page);
  await press(page);
  await field(page).press("Enter");
  const sent = page.getByTestId("talk-mine").filter({ hasText: CHAT });
  await expect(sent).toHaveCount(1);
  await expect(sent).not.toHaveAttribute("data-state", "sending");
  const loaded = page.waitForEvent("load");
  await letGo();
  await loaded;
  await expect(field(page)).toHaveValue("");
  await expect(pictures(page)).toHaveCount(0);
});

test("unsaved text outside a conversation holds the reload", async ({ page }) => {
  const { deploy } = await serveBuilds(page);
  await page.goto(`${APP}#/todos`);
  const task = page.getByTestId("todo-quick-add").getByRole("textbox", { name: "할 일", exact: true });
  await task.fill("적던 할 일");
  const before = await running(page);
  await offerNewBuild(page, deploy);
  // The offer stays until it is pressed, so it must leave the menu free.
  await expect.poll(async () => {
    const [offer, menu] = [await page.getByTestId("update-offer").boundingBox(), await page.locator(".app-sidebar").boundingBox()];
    return offer!.y + offer!.height <= menu!.y || offer!.x >= menu!.x + menu!.width;
  }).toBe(true);
  await press(page);
  await expect(page.getByTestId("toast")).toHaveText("저장하지 않은 글 있음");
  await expect(task).toHaveValue("적던 할 일");
  expect(await running(page)).toBe(before);
  await task.fill("");
  // The offer is still there once the notice has gone.
  await Promise.all([page.waitForEvent("load"), press(page)]);
  expect(await running(page)).toBe(`${before}?build=next`);
});

test("an audio preview moved along its slider lets the new build in", async ({ page }) => {
  const { compare } = VIEW_EXAMPLES, views = new SyntheticViews().put(compare);
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"]],
    onApi: async (route, url) => {
      if (`${url.pathname}${url.search}` === viewPath(compare.id)) { const read = await views.open(compare.id); if (read.ok) await route.fulfill({ json: read.view }); return read.ok; }
      if (url.pathname !== `${BOARD_BASE}/desk/file`) return false;
      await route.fulfill({ contentType: "audio/wav", body: wav() });
      return true;
    },
  });
  const { deploy } = await serveBuilds(page);
  await page.goto(`/app/#/views/${compare.id}`);
  const listen = page.locator('[data-part="listen"]');
  await listen.getByRole("tab").first().click();
  await expect(page.getByTestId("view-player-left")).toHaveText("-0:02");
  await listen.getByRole("slider").press("End");
  await expect(page.getByTestId("view-player-at")).toHaveText("0:02");
  const before = await running(page);
  await offerNewBuild(page, deploy);
  await Promise.all([page.waitForEvent("load"), press(page)]);
  expect(await running(page)).toBe(`${before}?build=next`);
});

/** Scrolls the list to its end and tells whether the middle of its last row is the row's own. */
const lastRowIsFree = (page: Page, rows: string) => page.evaluate((selector) => {
  const main = document.querySelector(".phone-main"), row = [...document.querySelectorAll(selector)].at(-1);
  if (!main || !row) return false;
  main.scrollTop = main.scrollHeight;
  const box = row.getBoundingClientRect();
  return row.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2));
}, rows);

for (const [list, hash, screen, rows] of [["home", "#/talk", "goal-list", ".goal-agent, .goal-row"], ["the to-dos", "#/todos", "screen-todos", "[data-testid=todo-row], [data-testid=goal-row]"]] as const) {
  for (const [beside, core] of [["", ""], [" with the version notice shown", "&core=99.0.0"]] as const) {
    test(`on a phone the last row of ${list} scrolls clear of the offer${beside}`, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 });
      const { deploy } = await serveBuilds(page);
      await page.goto(`${APP}&chats=demo&todos=many${core}${hash}`);
      await expect(page.getByTestId(screen)).toBeVisible();
      await expect(page.getByTestId("version-notice")).toHaveCount(core ? 1 : 0);
      await offerNewBuild(page, deploy);
      await expect.poll(() => lastRowIsFree(page, rows)).toBe(true);
      // Large text wraps the offer, and the list ends above the taller one too.
      const offer = page.getByTestId("update-offer"), height = (await offer.boundingBox())!.height;
      await page.addStyleTag({ content: ".update-offer { width: min-content; }" });
      await expect.poll(async () => (await offer.boundingBox())!.height).toBeGreaterThan(height);
      await expect.poll(() => lastRowIsFree(page, rows)).toBe(true);
    });
  }
}

/** How far the end of what the chat holds stands above the offer; negative while the offer covers it. */
const chatClearance = (page: Page) => page.evaluate(() => {
  const said = document.createRange();
  said.selectNodeContents(document.querySelector(".agent-talk-turns")!);
  return document.querySelector(".update-offer")!.getBoundingClientRect().top - said.getBoundingClientRect().bottom;
});

for (const [chat, hash, tall] of [["an agent's chat with an approval", "#/talk/ag-1", 844], ["a goal's chat", "#/threads/ag-1/G1/talk", 400]] as const) {
  test(`on a phone the end of ${chat} stays clear of the offer`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: tall });
    const { deploy } = await serveBuilds(page);
    await page.goto(`${APP}&chats=demo&cards=demo&chat=long${hash}`);
    await expect(page.locator(".agent-talk-turns .talk-turn").first()).toBeVisible();
    const main = page.locator(".phone-main");
    await main.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    expect(await main.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    await offerNewBuild(page, deploy);
    await expect.poll(() => chatClearance(page)).toBeGreaterThanOrEqual(0);
    const offer = page.getByTestId("update-offer"), height = (await offer.boundingBox())!.height;
    await page.addStyleTag({ content: ".update-offer { width: min-content; }" });
    await expect.poll(async () => (await offer.boundingBox())!.height).toBeGreaterThan(height);
    await expect.poll(() => chatClearance(page)).toBeGreaterThanOrEqual(0);
  });
}

for (const [chat, hash, tall] of [["an agent's chat with an approval", "#/talk/ag-1", 844], ["a goal's chat", "#/threads/ag-1/G1/talk", 400]] as const) {
  test(`on a phone ${chat} stays at its end when the offer arrives as the chat gets shorter`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: tall });
    await page.goto(`${APP}&chats=demo&cards=demo&chat=long${hash}`);
    await expect(page.locator(".agent-talk-turns .talk-turn").first()).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    const main = page.locator(".phone-main"), fromEnd = () => main.evaluate((el) => Math.round(el.scrollHeight - el.clientHeight - el.scrollTop));
    // Room that goes away below stands for the lines an answer replaces as it starts.
    await main.evaluate((el) => new Promise<void>((resolve) => {
      el.addEventListener("scroll", () => requestAnimationFrame(() => requestAnimationFrame(() => resolve())), { once: true });
      el.querySelector<HTMLElement>(".agent-talk-turns > ol")!.style.marginBottom = "72px";
      el.scrollTop = el.scrollHeight;
    }));
    expect(await fromEnd()).toBe(0);
    await expect(page.getByTestId("talk-jump")).toHaveCount(0);
    // The browser moves the window up with the end, and the offer's room is there before that scroll is heard.
    const moved = await main.evaluate((el) => new Promise<number>((resolve) => {
      const before = el.scrollTop;
      el.addEventListener("scroll", () => requestAnimationFrame(() => requestAnimationFrame(() => resolve(up))), { once: true });
      el.querySelector<HTMLElement>(".agent-talk-turns > ol")!.style.marginBottom = "";
      const up = before - el.scrollTop;
      document.documentElement.style.setProperty("--offer-height", "64px");
    }));
    expect(moved).toBeGreaterThan(48);
    await expect(page.getByTestId("talk-jump")).toHaveCount(0);
    await expect.poll(fromEnd).toBe(0);
    // Reading up still lets go of the end.
    await main.evaluate((el) => { el.scrollTop -= 100; });
    await expect(page.getByTestId("talk-jump")).toBeVisible();
  });
}

for (const [what, refuse] of [
  ["database", () => { IDBFactory.prototype.open = () => { throw new DOMException("refused", "SecurityError"); }; }],
  ["session storage", () => { const set = Storage.prototype.setItem; Storage.prototype.setItem = function (key, value) { if (this === sessionStorage) throw new DOMException("full", "QuotaExceededError"); set.call(this, key, value); }; }],
] as const) {
  test(`drafts the ${what} refuses stop the reload`, async ({ page }) => {
    const { deploy } = await serveBuilds(page);
    await page.goto(`${APP}#/talk/ag-1`);
    await writeChat(page);
    const before = await running(page);
    await page.evaluate(refuse);
    await offerNewBuild(page, deploy);
    await press(page);
    await expect(page.getByTestId("toast")).toHaveText("쓰던 글을 보관하지 못함");
    await expect(field(page)).toHaveValue(CHAT);
    await field(page).fill("이어 쓴 글");
    expect(await running(page)).toBe(before);
    if (what === "session storage") expect(await keptKeys(page)).toEqual([]);
  });
}

test("a reload that brings no new page gives the old one back with its drafts", async ({ page }) => {
  const { deploy, holdPage } = await serveBuilds(page);
  await page.goto(`${APP}#/talk/ag-1`);
  await writeChat(page);
  const before = await running(page);
  await offerNewBuild(page, deploy);
  holdPage();
  // A page that is being left takes no commands, a faked clock's included, so its wait for the new one is made short beforehand.
  await page.evaluate(() => { const wait = window.setTimeout; window.setTimeout = ((run: () => void, ms?: number) => wait(run, ms === 15_000 ? 500 : ms)) as typeof setTimeout; });
  await press(page);
  await expect(page.getByTestId("toast")).toHaveText("새 버전을 열지 못함");
  await field(page).press("End");
  await page.keyboard.type(" 더");
  await expect(field(page)).toHaveValue(`${CHAT} 더`);
  expect(await running(page)).toBe(before);
  expect(await keptKeys(page)).toEqual([]);
});

for (const [who, token, text] of [["the same account gets", null, CHAT], ["an account that signs in meanwhile does not get", "token-b", ""]] as const) {
  test(`${who} the drafts kept for the reload`, async ({ page, context }) => {
    const { deploy } = await serveBuilds(page);
    await serveCore(page);
    await page.goto("/app/#/talk/ag-1");
    await writeChat(page);
    await offerNewBuild(page, deploy);
    const letGo = await holdDrafts(page);
    // Windows that start together may each name the same sign-in, and the last name stays.
    if (!token) await page.evaluate(() => localStorage.setItem("lina-app:drafts-account", "named-by-another-window"));
    await press(page);
    if (token) {
      const other = await context.newPage(), entry = other.getByTestId("token-entry");
      await serveCore(other);
      await other.goto("/app/#/settings/devices");
      await other.getByTestId("forget-device").click();
      await entry.locator("input").fill(token);
      await entry.locator("input").press("Enter");
      await expect(entry).toHaveCount(0);
      // Its clearing of the drafts comes before this read, so the record saved next can only be refused by its account.
      await keptKeys(other);
    }
    const loaded = page.waitForEvent("load");
    await letGo();
    await loaded;
    // Someone else starts at the root, not on the screen of the one before.
    if (token) {
      await expect.poll(() => new URL(page.url()).hash).toBe("#/talk");
      await go(page, "#/talk/ag-1");
    }
    await expect(field(page)).toHaveValue(text);
    await expect(pictures(page)).toHaveCount(token ? 0 : 1);
    await expect.poll(() => keptKeys(page)).toEqual([]);
  });
}

test("drafts the first draw cannot show stay kept, and only old ones left behind are removed", async ({ page }) => {
  await page.goto(`${APP}#/talk/ag-1`);
  await expect(field(page)).toBeVisible();
  const recent = `${Date.now()}:recent`;
  await keptKeys(page, { "1000000000000:left-behind": "{}", [recent]: JSON.stringify({ format: 1, account: "synthetic", chats: [{ agent: "ag-1", unsent: [], goalSends: [] }], goals: [] }) });
  await page.evaluate((key) => sessionStorage.setItem("lina-app:kept-drafts", key), recent);
  await page.reload();
  await expect(field(page)).toHaveValue("");
  await expect.poll(() => keptKeys(page)).toEqual([recent]);
});

test("forgetting the device removes every tab's kept drafts", async ({ page }) => {
  await serveCore(page);
  await page.goto("/app/#/settings/devices");
  const forget = page.getByTestId("forget-device");
  await expect(forget).toBeVisible();
  expect(await keptKeys(page, { [`${Date.now()}:other-tab`]: "{}" })).toHaveLength(1);
  await forget.click();
  await expect(page.getByTestId("token-entry")).toBeVisible();
  await expect.poll(() => keptKeys(page)).toEqual([]);
});

for (const disk of ["slow", "silent", "failing"] as const) {
  test(`another account's token removes every tab's older drafts when the drafts' database is ${disk}`, async ({ page }) => {
    await serveCore(page, { onApi: async (route) => { await route.fulfill({ status: 401, json: {} }); return true; } });
    await page.goto("/app/#/talk/ag-1");
    const entry = page.getByTestId("token-entry").locator("input");
    await expect(entry).toBeVisible();
    const later = `${Date.now() + 3_600_000}:next-person`;
    expect(await keptKeys(page, { [`${Date.now()}:other-tab`]: "{}", [later]: "{}" })).toHaveLength(2);
    // Only this page's database is out of order: the page that follows has the real one.
    await page.evaluate((how) => {
      const open = IDBFactory.prototype.open;
      IDBFactory.prototype.open = function (...args) {
        if (how === "failing") throw new DOMException("refused", "UnknownError");
        const held = { result: null as unknown, onsuccess: () => {} };
        if (how === "slow") { const real = open.apply(this, args); real.onsuccess = () => setTimeout(() => { held.result = real.result; held.onsuccess(); }, 300); }
        return held as unknown as IDBOpenDBRequest;
      };
    }, disk);
    const loaded = page.waitForEvent("load");
    await entry.fill("token-b");
    await entry.press("Enter");
    await loaded;
    await expect.poll(() => keptKeys(page)).toEqual([later]);
  });
}
