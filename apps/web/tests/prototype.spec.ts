import { execFileSync } from "node:child_process";
import { test, expect, type Page } from "@playwright/test";

// The release app has no demo route. Exercise the exact deployable document offline.
const html = execFileSync(process.execPath, ["scripts/build-prototype.mjs", "--stdout"], { encoding: "utf8" });
const origin = "https://prototype.example/";
const proof = "겨울호 원고 교정 · 교정 2/3";
const cover = "모바일 표지 제작 · 내 결정";
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });
const input = (page: Page, title: string) => page.getByRole("textbox", { name: title + "에 메시지" });
const errors = new WeakMap<Page, string[]>();
test.beforeEach(async ({ page }) => {
  const failures: string[] = [];
  errors.set(page, failures);
  page.on("pageerror", (error) => failures.push(error.message));
  await page.route("**/*", (route) => {
    const request = route.request();
    // WebKit reports embedded object URLs as requests, even in offline mode.
    if (request.url().startsWith("blob:" + origin)) return route.continue();
    if (request.url().split("#")[0] === origin && request.isNavigationRequest() && request.method() === "GET")
      return route.fulfill({ contentType: "text/html; charset=utf-8", body: html });
    failures.push(request.url());
    return route.abort();
  });
});
test.afterEach(async ({ page }) => {
  expect(errors.get(page)).toEqual([]);
});

test("goal threads keep history and drafts separate from one-shot chat targets", async ({ page }) => {
  await page.goto(origin + "#goal/1");
  await input(page, "겨울호 원고 교정").fill("마지막 문단");
  await button(page, "리나 일반 대화").click();
  await button(page, "목표 지정").click();
  const main = page.locator("#app main");
  await expect(main.getByRole("button")).toHaveText(["겨울 바다 특집 발행", "겨울호 원고 교정"]);
  await main.getByRole("button", { name: "겨울호 원고 교정" }).click();
  const target = page.locator("#app [data-do=unassign]");
  await expect(target).toContainText("겨울호 원고 교정");
  await page.getByRole("textbox", { name: "리나에게 메시지" }).fill("첫차는 몇 시야?");
  await button(page, "보내기").click();
  await expect(target).toHaveCount(0);
  await main.getByRole("button", { name: "겨울호 원고 교정", exact: true }).click();
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("마지막 문단");
  await expect(main).toContainText("첫차는 몇 시야?");
  await button(page, "겨울호 원고 교정에 보내기").click();
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("");
  await button(page, "겨울 바다 특집.md").click();
  await expect(page).toHaveURL(origin + "#desk/0");
  await button(page, "뒤로").click();
  await expect(page).toHaveURL(origin + "#goal/1");
  await button(page, "상위 목표 겨울 바다 특집 발행").click();
  await expect(main).not.toContainText("첫차는 몇 시야?");
  await button(page, "하위 목표 겨울호 원고 교정").click();
  await page.reload();
  await expect(main).toContainText("첫차는 몇 시야?");
  await expect(page.locator("#app .gt-new .mine")).toHaveText(["첫차는 몇 시야?", "마지막 문단"]);
});

test("desktop keeps the goal list through agent switches; only the menu fold hides it", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop navigation");
  await page.goto(origin + "#goal/1");
  const board = page.locator("#goal-board");
  // The rail has no faces; the face filter above the list starts at everyone. The list has no pin and no close.
  await expect(board.locator(".g-mini .face")).toHaveCount(1);
  await expect(button(page, "전체 에이전트")).toHaveAttribute("aria-pressed", "true");
  await expect(board.locator(".goal-people .face")).toHaveCount(6);
  await expect(board.locator("[data-g=pin], [data-g=close]")).toHaveCount(0);
  await input(page, "겨울호 원고 교정").fill("교정 초안");
  await button(page, "모아 접기").click();
  await page.reload();
  const visits = await page.evaluate(() => history.length);
  await button(page, "이든 대화").click();
  await button(page, "리나 대화").click();
  await expect(page).toHaveURL(origin + "#talk/0");
  expect(await page.evaluate(() => history.length)).toBe(visits);
  await button(page, "이든 목표만 보기").click();
  await button(page, "내 결정 1").click();
  await button(page, "이든 대화").click();
  await expect(button(page, "이든 필터 해제")).toHaveAttribute("aria-pressed", "true");
  await expect(button(page, "내 결정 1")).toHaveAttribute("aria-pressed", "true");
  await button(page, "전체 에이전트").click();
  await button(page, "전체 8").click();
  await expect(button(page, "모아 펼치기")).toBeVisible();
  await button(page, "메뉴 접기").click();
  await expect(button(page, proof)).toHaveCount(0);
  await page.reload();
  await expect(button(page, proof)).toHaveCount(0);
  await button(page, "메뉴 펼치기").click();
  await button(page, proof).click();
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("교정 초안");
  const reply = page.locator("#app .turn .reply-mark").first();
  await page.mouse.move(0, 0);
  const rest = await reply.evaluate((e) => getComputedStyle(e).color);
  await reply.hover();
  await expect(reply).not.toHaveCSS("color", rest);
  await reply.click();
  await expect(page.locator("#goal-send .reply-chip")).toBeVisible();
  await button(page, cover).focus();
  await page.keyboard.down("Space");
  await expect(page.getByRole("heading", { name: "연결된 목표" })).toBeVisible();
  await page.keyboard.up("Space");
  await expect(page.locator(".g-lit")).toHaveCount(0);
  await expect(page).toHaveURL(origin + "#goal/1");
});

test("phone navigates one page at a time and restores the filtered visit", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) > 900, "Phone navigation");
  await page.goto(origin + "#desk");
  await expect(page.locator("#app .fileRow")).toHaveCount(7);
  await expect(page.locator("#app .fileRow").first().locator("span:nth-child(3)")).toBeInViewport({ ratio: 1 });
  // Desk sits under the menu, the menu under home.
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#menu");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
  await expect(page.locator("#goal-board")).toHaveCount(0);
  await button(page, "이든 목표만 보기").tap();
  await button(page, "이든 대화").tap();
  await expect(page).toHaveURL(origin + "#talk/1");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
  await expect(button(page, "이든 필터 해제")).toBeVisible();
  await expect(page.locator("#app .g-row")).toHaveCount(1);
  await button(page, "전체 에이전트").tap();
  const solo = page.locator('#app [data-g="link:1"]');
  await solo.hover();
  await page.mouse.down();
  try {
    await expect(page.locator(".g-held")).toBeVisible();
  } finally {
    await page.mouse.up();
  }
  await expect(page.locator(".g-lit")).toHaveCount(0);
  await expect(page).toHaveURL(origin + "#home");
  await solo.tap();
  await expect(page).toHaveURL(origin + "#related/1");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
  await button(page, proof).tap();
  await input(page, "겨울호 원고 교정").fill("숲길");
  await expect(page.locator(".layer")).toHaveCount(0);
  await page.setViewportSize({ width: 901, height: 640 });
  await expect(page.locator("#goal-board")).toBeVisible();
  await page.setViewportSize({ width: 390, height: 500 });
  await expect(page.locator("#goal-board")).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => window.visualViewport?.width)).toBe(390);
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("숲길");
  await expect(button(page, "겨울호 원고 교정에 보내기")).toBeInViewport({ ratio: 1 });
  await page.mouse.move(5, 220);
  await page.mouse.down();
  await page.mouse.move(225, 220, { steps: 12 });
  await page.mouse.up();
  await expect(page).toHaveURL(origin + "#home");
  await expect(button(page, "뒤로")).toHaveCount(0);
});

test("phone Back climbs one level after sibling visits and nothing rises from the bottom", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) > 900, "Phone navigation");
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto(origin + "#desk");
  for (const name of ["리나 대화", "이든 대화", "모아 대화", "하루 대화"]) await button(page, name).click();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page).toHaveURL(origin + "#talk/3");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
  await expect(button(page, "뒤로")).toHaveCount(0);
  // Home lists every agent with its state and last line; the menu lists none.
  await expect(page.locator("#app .g-last")).toHaveCount(6);
  // The menu sits at the top left of home, left of the title. Screens below home show Back there instead.
  const menu = (await button(page, "메뉴").boundingBox())!, title = (await page.locator("#app h1").boundingBox())!;
  expect(menu.x + menu.width).toBeLessThanOrEqual(title.x);
  await button(page, "리나 대화").tap();
  await expect(button(page, "메뉴")).toHaveCount(0);
  await button(page, "뒤로").tap();
  // The left edge drag pulls the menu in on home, and a leftward swipe on the menu returns home.
  await page.mouse.move(5, 400);
  await page.mouse.down();
  await page.mouse.move(225, 400, { steps: 12 });
  await page.mouse.up();
  await expect(page).toHaveURL(origin + "#menu");
  await expect(page.locator('#app [data-do^="talk:"], #app [data-do="go:goals"], #app [data-do="go:menu"]')).toHaveCount(0);
  await page.mouse.move(360, 600);
  await page.mouse.down();
  await page.mouse.move(120, 600, { steps: 12 });
  await page.mouse.up();
  await expect(page).toHaveURL(origin + "#home");
  await button(page, "메뉴").tap();
  await expect(page).toHaveURL(origin + "#menu");
  await button(page, "피드").tap();
  await page.locator("#app .story").first().tap();
  await button(page, "공유").tap();
  await expect(page).toHaveURL(origin + "#feed/0/share");
  await expect(page.locator("dialog[open]")).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "공유" })).toBeVisible();
  await page.locator('#app [data-do="sendCard:2"]').tap();
  await expect(page).toHaveURL(origin + "#talk/2");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#feed/0");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#feed");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#menu");
  await page.locator('#app [data-do="profile"]').tap();
  await expect(page).toHaveURL(origin + "#profile");
  await expect(page.locator("dialog[open]")).toHaveCount(0);
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#menu");
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
});

test("small screens keep a single menu, readable dates and the active goal while rotating", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) > 900, "Phone navigation");
  await page.goto(origin);
  await expect(page).toHaveURL(origin + "#home");
  await expect(button(page, "검색")).toHaveCount(0);
  await button(page, proof).tap();
  const draft = input(page, "겨울호 원고 교정");
  await draft.fill("화면 전환");
  await expect.poll(() => page.locator("#app").evaluate((e) => e.getBoundingClientRect().x)).toBe(0);
  for (const [width, height] of [
    [320, 568],
    [430, 932],
    [844, 390],
    [768, 1024],
    [900, 600],
    [901, 600],
    [390, 475],
  ]) {
    await page.setViewportSize({ width, height });
    await expect.poll(() => page.evaluate(() => Math.round(window.visualViewport?.width ?? innerWidth))).toBe(width);
    await expect(draft).toHaveValue("화면 전환");
    await expect(page.locator("#goal-board")).toHaveCount(width > 900 ? 1 : 0);
    await expect(button(page, "겨울호 원고 교정에 보내기")).toBeInViewport({ ratio: 1 });
    await expect.poll(() => page.locator("#app header").evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  }
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#home");
  await button(page, "메뉴").tap();
  await button(page, "피드").tap();
  await page.locator("#app .story").first().tap();
  await expect(page).toHaveURL(origin + "#feed/0");
  await expect.poll(() => page.locator("#app .hero").evaluate((el) => (el as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#feed");
  await button(page, "뒤로").tap();
  await button(page, "데스크").tap();
  await expect(page).toHaveURL(origin + "#desk");
  for (const width of [320, 390, 430]) {
    await page.setViewportSize({ width, height: 740 });
    await expect
      .poll(() =>
        page
          .locator("#app .fileRow span:nth-child(3)")
          .evaluateAll(
            (cells) =>
              cells.length === 7 && cells.every((c) => c.scrollWidth <= c.clientWidth && c.getBoundingClientRect().right <= innerWidth),
          ),
      )
      .toBe(true);
  }
});

test("the profile opens the notice list, and Escape closes only the list", async ({ page }) => {
  const phone = (page.viewportSize()?.width ?? 0) <= 900;
  const notices = page.getByRole("region", { name: "알림" });
  const open = async () => {
    await button(page, "김서연 프로필").click();
    await button(page, "알림").click();
    await expect(notices.getByRole("listitem")).toHaveCount(3);
  };
  await page.goto(origin + (phone ? "#menu" : "#talk/0/state"));
  await open();
  if (!phone) {
    await page.keyboard.press("Escape");
    await expect(notices).toHaveCount(0);
    await expect(page).toHaveURL(origin + "#talk/0/state");
    await expect(button(page, "김서연 프로필")).toBeFocused();
    await page.reload();
    await open();
  }
  await notices.getByRole("button", { name: /^안 읽음/ }).click();
  await expect(notices.getByRole("listitem")).toHaveCount(2);
  await notices.getByRole("listitem").nth(1).getByRole("button").click();
  await expect(notices).toHaveCount(0);
  await expect(page).toHaveURL(origin + "#talk/1");
  if (phone) return;
  await open();
  await expect(notices.getByRole("button", { name: /^안 읽음/ })).toHaveText("안 읽음0");
  await page.goBack();
  await expect(notices).toHaveCount(0);
});

test("an agent's state opens its activity and notes, and the way back keeps the chat's place", async ({ page }) => {
  const phone = (page.viewportSize()?.width ?? 0) <= 900;
  const field = page.getByRole("textbox", { name: "리나에게 메시지" });
  // A page that slides out keeps its own `main` for a moment.
  const chat = page.locator("#app main");
  const row = (name: RegExp) => page.locator(".set-row").filter({ hasText: name });
  for (const width of phone ? [390] : [1440, 1024]) {
    if (!phone) await page.setViewportSize({ width, height: 700 });
    await page.goto("about:blank");
    await page.goto(origin + "#talk/0");
    await chat.evaluate((el) => { el.scrollTop = 60; });
    await button(page, "리나 상태").click();
    await row(/^활동/).click();
    await expect(page.getByRole("heading", { name: "이번 주 기록" })).toBeVisible();
    await expect(field).toBeVisible({ visible: width === 1440 });
    if (width === 1440) expect(await chat.evaluate((el) => el.scrollTop)).toBe(60);
    await page.getByRole("group", { name: "기간" }).getByRole("button", { name: "전체" }).click();
    await expect(page.getByRole("heading", { name: "전체 기록" })).toBeVisible();
    if (phone) await page.goBack();
    else await page.keyboard.press("Escape");
    await row(/^실험 노트/).click();
    await expect(page.getByRole("list", { name: "실험 노트" }).getByRole("listitem")).toHaveCount(3);
    await page.getByRole("button", { name: /^주간 묶음 발송/ }).click();
    await expect(page.getByRole("heading", { name: "기대 결과" })).toBeVisible();
    await button(page, "뒤로").click();
    await expect(page).toHaveURL(origin + "#talk/0/notebook");
    if (phone) {
      await page.goBack();
      await expect(page).toHaveURL(origin + "#talk/0/state");
      await page.goBack();
    } else await button(page, "닫기").click();
    await expect(page).toHaveURL(origin + "#talk/0");
    await expect(field).toBeVisible();
    await expect.poll(() => chat.evaluate((el) => el.scrollTop)).toBe(60);
  }
});

test("a note's action writes a request into the agent's field and shows it", async ({ page }) => {
  const phone = (page.viewportSize()?.width ?? 0) <= 900;
  const field = page.getByRole("textbox", { name: "리나에게 메시지" });
  for (const width of phone ? [390] : [1440, 1024]) {
    if (!phone) await page.setViewportSize({ width, height: 700 });
    await page.goto("about:blank");
    await page.goto(origin + "#talk/0/note1");
    await button(page, "다시 열기").click();
    await expect(field).toBeVisible();
    await expect(field).toHaveValue("실험 노트에서 「주간 묶음 발송」 항목을 다시 열어 줘.");
  }
});
