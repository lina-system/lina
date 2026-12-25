import { expect, test, type Browser, type BrowserContext, type Locator, type Page, type WebSocketRoute } from "@playwright/test";
import decodeQR from "qr/decode.js";
import { talkPath, type SettingsView } from "../../client/src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";
import { findClippedText, LIST_ROUTES, phoneViewport, serveCore, settledAnimations } from "./helpers";

const NAME = "거실 태블릿", GOAL = "G1", PAIR = "/api/lina/pair";
test.use({ serviceWorkers: "block" });

/** One core that several devices reach: it holds the codes, tells every open stream and keeps what each request carried. */
class SharedCore {
  readonly source = new SyntheticSource({ pairAlone: true });
  readonly requests: string[] = [];
  readonly redeemed: string[] = [];
  private readonly streams = new Set<WebSocketRoute>();
  private told = 1;

  async serve(page: Page, { writable = true } = {}): Promise<void> {
    page.on("request", (request) => this.requests.push(request.url()));
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["settings"], ["devices"], ["notices"], ["item", GOAL]],
      mutate: (_source, bodies) => bodies.set("/api/lina/settings", { ...(bodies.get("/api/lina/settings") as SettingsView), writable }),
      onSocket: (socket) => { this.requests.push(socket.url()); this.streams.add(socket); socket.onClose(() => this.streams.delete(socket)); },
      onApi: async (route, url) => {
        if (url.pathname === talkPath(GOAL)) { await route.fulfill({ json: { agent: "ag-1", session_id: `conv-${GOAL}`, messages: [] } }); return true; }
        const request = route.request(), removal = /\/pairings\/([^/]+)\/remove$/.exec(url.pathname);
        if (url.pathname === PAIR) {
          const { code } = request.postDataJSON() as { code: string }, result = await this.source.pair(code);
          if (!result.ok) await route.fulfill({ status: 401, json: { error: { code: "bad_code", message: "the pairing code is unknown, used or past its time" } } });
          else { this.redeemed.push(code); await route.fulfill({ json: result.data }); this.tell(result.data.id); }
          return true;
        }
        if (removal) { const result = await this.source.removePairing(removal[1]); if (result.ok) await route.fulfill({ json: result.data }); this.tell(removal[1]); return true; }
        if (!url.pathname.endsWith("/pairings")) return false;
        if (request.method() === "POST") {
          const result = await this.source.startPairing((request.postDataJSON() as { name: string }).name);
          if (result.ok) { await route.fulfill({ json: result.data }); this.tell(result.data.id); }
          return true;
        }
        const listed = await new SyntheticSource({ scene: this.source.scene }).read("pairings");
        if (listed.kind === "data") await route.fulfill({ json: listed.data });
        return true;
      },
    });
  }

  private tell(id: string): void {
    this.told += 1;
    for (const stream of this.streams) stream.send(JSON.stringify({ cursor: `c${this.told}`, events: [{ source: "goals", kind: "pairing", id, at: 0 }] }));
  }
  async dropStreams(): Promise<void> { for (const stream of [...this.streams]) { this.streams.delete(stream); await stream.close(); } }
  get open(): number { return this.streams.size; }
}

/** Photographs the drawn code and reads the picture. */
async function scan(page: Page): Promise<string> {
  await settledAnimations(page);
  const picture = (await page.getByRole("img", { name: "기기 연결 QR" }).screenshot()).toString("base64");
  const { width, height, pixels } = await page.evaluate(async (data) => {
    const image = await createImageBitmap(await (await fetch(`data:image/png;base64,${data}`)).blob()), canvas = new OffscreenCanvas(image.width, image.height), pen = canvas.getContext("2d")!;
    pen.drawImage(image, 0, 0);
    return { width: image.width, height: image.height, pixels: [...pen.getImageData(0, 0, image.width, image.height).data] };
  }, picture);
  return decodeQR({ width, height, data: Uint8Array.from(pixels) }, { effort: Infinity, timeLimit: Infinity });
}

/** The room from the bottom of one box down to the top of another; negative while the first covers the second. */
async function gapUnder(above: Locator, below: Locator): Promise<number> {
  const upper = await above.boundingBox(), lower = await below.boundingBox();
  return upper && lower ? lower.y - upper.y - upper.height : Number.NEGATIVE_INFINITY;
}

async function showQr(page: Page): Promise<string> {
  await page.goto("/app/#/settings/devices");
  await page.getByTestId("device-pair").click();
  await page.getByRole("textbox", { name: "기기 이름" }).fill(NAME);
  await page.getByTestId("pair-start").click();
  return scan(page);
}

async function newDevice(browser: Browser, core: SharedCore, options?: { writable: boolean }): Promise<{ page: Page; said: string[] }> {
  const page = await (await browser.newContext({ storageState: { cookies: [], origins: [] } })).newPage(), said: string[] = [];
  page.on("console", (message) => said.push(message.text()));
  page.on("pageerror", (error) => said.push(String(error)));
  await core.serve(page, options);
  return { page, said };
}

const THREAD = `#/threads/ag-1/${GOAL}`, DRAFT = "보내기 전 글";
const goTo = (page: Page, hash: string) => page.evaluate((next) => { location.hash = next; }, hash);
const keptToken = (page: Page) => page.evaluate(() => localStorage.getItem("lina-app:token"));
const message = (page: Page) => page.getByTestId("goal-thread").locator("textarea");

/** Another window of the same profile, over the same core. */
async function secondWindow(core: SharedCore, page: Page, context: BrowserContext): Promise<Page> {
  const second = await context.newPage();
  for (const each of [page, second]) await core.serve(each);
  return second;
}

/** Signs out in the first window, which leaves both on the token screen. */
async function signOut(page: Page, second: Page): Promise<void> {
  await page.goto("/app/#/settings/devices");
  await expect(page.getByTestId("forget-device")).toBeVisible();
  // What the second window learns shows on no screen, so its page is marked: a refused read removes the saved copy, and
  // another window's sign-in arrives as a storage event.
  await second.evaluate(() => {
    const remove = Storage.prototype.removeItem;
    Storage.prototype.removeItem = function (key: string) { remove.call(this, key); if (key.startsWith("lina-app:stored:")) document.body.dataset.refused = ""; };
    window.addEventListener("storage", (event) => { if (event.key === "lina-app:token" && event.newValue) document.body.dataset.heard = ""; });
  });
  await page.getByTestId("forget-device").click();
  for (const each of [page, second]) await expect(each.getByTestId("token-entry")).toBeVisible();
}

/** Signs in with a typed token, starts a message and waits until the other window has heard of the sign-in. */
async function signInAndWrite(page: Page, token: string, other: Page): Promise<void> {
  await page.getByTestId("token-entry").getByLabel("앱 토큰").fill(token);
  await page.getByRole("button", { name: "들어가기" }).click();
  // The former person's drafts are cleared first, and for someone else the app then starts again.
  await expect(page.getByTestId("token-entry")).toHaveCount(0);
  await goTo(page, THREAD);
  await message(page).fill(DRAFT);
  await expect(other.locator("body")).toHaveAttribute("data-heard", "");
}

async function codeOf(core: SharedCore): Promise<string> {
  const started = await core.source.startPairing(NAME);
  if (!started.ok) throw new Error("no code");
  return started.data.code;
}

test("a window that was reading during the sign-out asks before it replaces the same person's new sign-in", async ({ page, context }) => {
  const core = new SharedCore(), second = await secondWindow(core, page, context);
  let held = 0, release = () => {};
  const gate = new Promise<void>((open) => { release = open; });
  await second.route("**/api/**", async (route) => {
    if (route.request().method() === "GET") { held += 1; await gate; }
    await route.fallback();
  });
  await second.goto("/app/#/todos");
  await expect.poll(() => held).toBeGreaterThan(0);
  await signOut(page, second);
  release();
  await expect(second.locator("body")).toHaveAttribute("data-refused", "");
  await signInAndWrite(page, "token-a", second);
  await goTo(second, `#pair=${await codeOf(core)}`);
  await expect(second.getByTestId("pair-replace")).toBeVisible();
  await second.getByTestId("pair-leave").click();
  await expect(second.getByTestId("token-entry")).toBeVisible();
  expect(core.redeemed).toEqual([]);
  expect(await keptToken(page)).toBe("token-a");
  await expect(message(page)).toHaveValue(DRAFT);
});

test("after a sign-out in another window and a reload, neither the first screen nor Back leads the next person to a former address", async ({ page, context }) => {
  const core = new SharedCore(), second = await secondWindow(core, page, context), saved = () => second.evaluate(() => sessionStorage.getItem("lina-app:paths"));
  await second.goto("/app/#/todos");
  await expect(second.getByTestId("todo-row").first()).toBeVisible();
  await goTo(second, THREAD);
  await expect(message(second)).toBeVisible();
  expect(await saved()).toContain(GOAL);
  await signOut(page, second);
  await second.reload();
  await second.getByTestId("token-entry").getByLabel("앱 토큰").fill("token-b");
  await second.getByRole("button", { name: "들어가기" }).click();
  await expect(second.getByTestId("token-entry")).toHaveCount(0);
  expect(second.url() + await saved()).not.toMatch(/todos|threads/);
  await second.goBack();
  await expect.poll(() => second.url()).toContain("#/talk");
  expect(second.url() + await saved()).not.toMatch(/todos|threads/);
});

test("a QR that failed and is tried again asks about the sign-in that another window stored meanwhile", async ({ page, context }) => {
  const core = new SharedCore(), second = await secondWindow(core, page, context), code = await codeOf(core);
  let cut = true;
  await second.goto("/app/#/todos");
  await expect(second.getByTestId("freshness-line")).toHaveText("");
  await signOut(page, second);
  await second.route(`**${PAIR}`, (route) => (cut ? route.abort("connectionrefused") : route.fallback()));
  await goTo(second, `#pair=${code}`);
  await expect(second.getByTestId("pair-checks")).toBeVisible();
  await signInAndWrite(page, "token-b", second);
  cut = false;
  await second.getByRole("button", { name: "다시 시도" }).click();
  await expect(second.getByTestId("pair-replace")).toBeVisible();
  expect(core.redeemed).toEqual([]);
  expect(await keptToken(page)).toBe("token-b");
  await expect(message(page)).toHaveValue(DRAFT);
  await second.getByTestId("pair-replace").click();
  await expect(page.getByTestId("token-entry")).toBeVisible();
  expect(core.redeemed).toEqual([code]);
});

test("a second device pairs through the QR once, and the first one drops the QR and can remove it", async ({ page, browser }) => {
  const core = new SharedCore();
  await core.serve(page);
  const address = await showQr(page), code = new URL(address).hash.replace("#pair=", "");
  expect(address).toBe(`${new URL(page.url()).origin}/app/#pair=${code}`);
  await expect.poll(() => core.open).toBe(1);
  await core.dropStreams();
  await expect.poll(() => core.open).toBe(1);
  expect(await scan(page)).toBe(address);
  const sheet = page.getByTestId("pair-sheet"), shown = sheet.getByTestId("pair-code");
  await expect(shown).toHaveText(code);
  await expect(sheet.getByTestId("pair-state")).toBeFocused();
  expect(await findClippedText(sheet)).toEqual([]);

  const second = await newDevice(browser, core);
  await second.page.goto(address);
  await expect(second.page.getByTestId("freshness-line")).toHaveText("");
  const left = await second.page.evaluate(() => JSON.stringify([location.href, history.state, { ...localStorage }, { ...sessionStorage }]));
  expect(left).not.toContain(code);
  await second.page.reload();
  await expect(second.page.getByTestId("freshness-line")).toHaveText("");
  await expect(second.page.getByTestId("pair-entry")).toHaveCount(0);

  await expect(sheet.getByTestId("pair-done")).toHaveText(`${NAME} · 연결됨`);
  await expect(sheet.getByTestId("pair-done")).toBeFocused();
  await expect(shown).toHaveCount(0);
  await expect(page.getByRole("img", { name: "기기 연결 QR" })).toHaveCount(0);

  const third = await newDevice(browser, core);
  await third.page.goto(address);
  await expect(third.page.getByTestId("pair-checks").locator("li")).toHaveText(["주소 연결확인됨", "LINA 응답확인됨", "코드 확인실패"]);
  await expect(third.page.getByRole("alert")).toHaveText("쓸 수 없는 코드 · 새 QR 필요");
  await expect(third.page.getByRole("heading", { name: "기기 연결" })).toBeFocused();
  expect(core.redeemed).toEqual([code]);
  expect(core.requests.some((url) => url.startsWith("ws"))).toBe(true);
  expect(core.requests.filter((url) => url.includes(code))).toEqual([]);
  expect([...second.said, ...third.said].filter((line) => line.includes(code) || line.includes("synthetic-paired"))).toEqual([]);

  await sheet.getByRole("button", { name: "연결 해제" }).click();
  await expect(sheet).toHaveCount(0);
  await expect(page.getByTestId("toast")).toHaveText(`${NAME} 연결 해제됨`);
  await second.page.context().close();
  await third.page.context().close();
});

test("a new device that cannot reach the address stops at the first check and pairs on a later try", async ({ page, browser }) => {
  const core = new SharedCore();
  await core.serve(page);
  const address = await showQr(page), second = await newDevice(browser, core);
  let cut = true;
  await second.page.route(`**${PAIR}`, (route) => (cut ? route.abort("connectionrefused") : route.fallback()));
  await second.page.goto(address);
  await expect(second.page.getByTestId("pair-checks").locator("li")).toHaveText(["주소 연결실패", "LINA 응답확인 안 함", "코드 확인확인 안 함"]);
  await expect(second.page.getByRole("alert")).toHaveText("이 주소에 연결하지 못함");
  cut = false;
  await second.page.getByRole("button", { name: "다시 시도" }).click();
  await expect(second.page.getByTestId("freshness-line")).toHaveText("");
  await second.page.context().close();
});

test("a device that may not write is told what it can do, clear of the bar and the message field", async ({ page, browser }) => {
  const core = new SharedCore();
  await core.serve(page);
  const second = await newDevice(browser, core, { writable: false });
  await second.page.goto(await showQr(page));
  const told = second.page.getByTestId("device-limits");
  await expect(told).toContainText("이 기기에서는 읽기와 대화만 가능 · 승인 불가");
  expect(await findClippedText(told)).toEqual([]);
  const box = (await told.boundingBox())!, view = second.page.viewportSize()!;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(view.width);
  const close = told.getByRole("button", { name: "확인" }), touch = phoneViewport(second.page) ? 44 : 24;
  const target = (await close.boundingBox())!;
  expect(Math.min(target.width, target.height)).toBeGreaterThanOrEqual(touch);
  if (phoneViewport(second.page)) await expect.poll(() => gapUnder(told, second.page.locator(".app-sidebar[data-mode=bar] .destinations"))).toBeGreaterThanOrEqual(0);
  await second.page.evaluate(() => { location.hash = "#/talk/ag-1"; });
  await expect.poll(() => gapUnder(told, second.page.locator(".agent-talk-form"))).toBeGreaterThanOrEqual(0);
  await close.click();
  await expect(told).toHaveCount(0);
  await second.page.reload();
  await expect(second.page.getByTestId("freshness-line")).toHaveText("");
  await expect(told).toHaveCount(0);
  await second.page.context().close();
});

test("a code typed on the token screen pairs a device that has no camera", async ({ page, browser }) => {
  const core = new SharedCore();
  await core.serve(page);
  const code = new URL(await showQr(page)).hash.replace("#pair=", ""), second = await newDevice(browser, core), entry = second.page.getByTestId("token-entry");
  await second.page.goto("/app/");
  await entry.getByRole("button", { name: "연결 코드 입력" }).click();
  const field = entry.getByRole("textbox", { name: "연결 코드" });
  await expect(field).toBeFocused();
  await field.fill(code.toLowerCase());
  await field.press("Enter");
  await expect(second.page.getByTestId("freshness-line")).toHaveText("");
  const typed = new RegExp(code, "i");
  expect(await second.page.evaluate(() => JSON.stringify([location.href, history.state, { ...localStorage }, { ...sessionStorage }]))).not.toMatch(typed);
  expect(core.requests.filter((url) => typed.test(url))).toEqual([]);
  expect(second.said.filter((line) => typed.test(line))).toEqual([]);
  await expect(page.getByTestId("pair-done")).toHaveText(`${NAME} · 연결됨`);
  await second.page.context().close();
});

for (const signedIn of [true, false]) test(`a second press on the button that sends the code does not leave the pairing (${signedIn ? "signed in" : "new device"})`, async ({ page, browser }) => {
  const core = new SharedCore(), code = await codeOf(core);
  let answer!: () => void;
  const held = new Promise<void>((resolve) => { answer = resolve; }), at = signedIn ? page : (await newDevice(browser, core)).page;
  if (signedIn) await core.serve(page);
  await at.route(`**${PAIR}`, async (route) => { await held; await route.fallback(); });
  await at.goto("/app/#/todos");
  if (signedIn) {
    await expect(at.getByTestId("freshness-line")).toHaveText("");
    await goTo(at, `#pair=${code}`);
  } else {
    await at.getByRole("button", { name: "연결 코드 입력" }).click();
    await at.getByRole("textbox", { name: "연결 코드" }).fill(code);
  }
  const box = (await at.getByRole("button", { name: signedIn ? "연결 바꾸기" : "들어가기" }).boundingBox())!, press = () => at.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
  await press();
  await expect(at.getByTestId("pair-entry").getByRole("status")).toHaveText("연결 중");
  await expect(at.getByTestId("pair-leave")).toBeVisible();
  await press();
  await expect(at.getByTestId("pair-entry").getByRole("status")).toHaveText("연결 중");
  answer();
  await expect.poll(() => keptToken(at)).toBe("synthetic-paired");
  expect(core.redeemed).toEqual([code]);
  if (!signedIn) await at.context().close();
});

test("after declining a QR, Back leads to the screen before the one it was opened on", async ({ page }) => {
  const core = new SharedCore(), hash = () => new URL(page.url()).hash;
  await core.serve(page);
  const started = await core.source.startPairing(NAME);
  if (!started.ok) throw new Error("no code");
  await page.goto("/app/#/settings");
  await page.locator('a[href="#/settings/devices"]:visible').first().click();
  await expect(page.getByTestId("device-pair")).toBeVisible();
  await page.evaluate((next) => { location.hash = next; }, `#pair=${started.data.code}`);
  await page.getByTestId("pair-leave").click();
  await expect(page.getByTestId("device-pair")).toBeVisible();
  expect(hash()).toBe("#/settings/devices");
  await page.goBack();
  await expect.poll(hash).toBe("#/settings");
});

test("a signed-in device keeps its place and draft when it declines a QR, and starts again at the root as the new sign-in when it takes it", async ({ page }) => {
  const core = new SharedCore(), thread = `#/threads/ag-1/${GOAL}`, field = page.getByTestId("goal-thread").locator("textarea"), told = page.getByTestId("device-limits");
  await core.serve(page, { writable: false });
  const started = await core.source.startPairing(NAME);
  if (!started.ok) throw new Error("no code");
  const { code } = started.data, openQr = () => page.evaluate((next) => { location.hash = next; }, `#pair=${code}`);
  await page.goto(`/app/${thread}`);
  await field.fill("보내기 전 글");
  await openQr();
  await expect(page.getByTestId("pair-entry")).toContainText("바꾸면 보내지 않은 글이 사라질 수 있음");
  await expect(page.getByRole("heading", { name: "이미 연결된 기기" })).toBeFocused();
  expect(page.url()).not.toContain(code);
  await page.getByTestId("pair-leave").click();
  await expect(field).toHaveValue("보내기 전 글");
  expect(new URL(page.url()).hash).toBe(thread);
  await expect(phoneViewport(page) ? page.locator("h1") : field).toBeFocused();
  await openQr();
  const tokens = new Set<string | undefined>(), loaded = page.waitForEvent("load");
  await page.getByTestId("pair-replace").click();
  await expect(page.getByTestId("pair-entry")).toHaveCount(0);
  page.on("request", (request) => { if (new URL(request.url()).pathname.startsWith("/api/")) tokens.add(request.headers()["x-lina-token"]); });
  await loaded;
  await expect.poll(() => new URL(page.url()).hash).toBe("#/talk");
  await goTo(page, thread);
  await expect(field).toHaveValue("");
  await expect(told).toBeVisible();
  await expect.poll(() => core.open).toBe(1);
  expect(await page.evaluate(() => localStorage.getItem("lina-app:token"))).toBe("synthetic-paired");
  expect(await page.evaluate(() => JSON.stringify([location.href, history.state, { ...localStorage }, { ...sessionStorage }]))).not.toContain(code);
  await told.getByRole("button", { name: "확인" }).click();
  await page.reload();
  await expect(field).toHaveValue("");
  await expect(told).toHaveCount(0);
  expect([...tokens]).toEqual(["synthetic-paired"]);
  expect(core.redeemed).toEqual([code]);
  if (phoneViewport(page)) await expect(page.locator("[data-layout=phone]")).toHaveCount(1);
});
