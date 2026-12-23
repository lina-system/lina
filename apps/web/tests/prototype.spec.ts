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
  await expect(page).toHaveURL(origin + "#home");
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
  await button(page, "아티클").tap();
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
  await page.locator("#app .shared").first().tap();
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

test("Feed opens on its timeline, keeps the chosen list beside an article and publishes a post", async ({ page }) => {
  const wide = (page.viewportSize()?.width ?? 0) > 900;
  await page.goto(origin + "#feed");
  // The desktop menu has a 타임라인 of its own.
  await expect(page.locator("#app").getByRole("button", { name: "타임라인", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("#app .reader")).toHaveCount(0);
  await expect(page.locator("#app .shared")).toHaveCount(6);
  const card = (await page.locator("#app .shared").first().boundingBox())!, photo = (await page.locator("#app .shared .hero").boundingBox())!;
  expect(photo.x - card.x).toBeCloseTo(13, 0);
  expect(card.width - photo.width).toBeCloseTo(26, 0);
  await button(page, "아티클").click();
  await expect(page.locator("#app .shared")).toHaveCount(0);
  const row = page.locator("#app .story").nth(1);
  expect((await row.locator("strong").boundingBox())!.x).toBe((await row.boundingBox())!.x);
  await page.locator("#app .story").nth(1).click();
  await expect(page).toHaveURL(origin + "#feed/1");
  await expect(page.locator("#app .reader")).toBeVisible();
  await expect(page.locator("#app .story.active")).toHaveCount(wide ? 1 : 0);
  await button(page, "뒤로").click();
  await expect(page).toHaveURL(origin + "#feed");
  await expect(button(page, "아티클")).toHaveAttribute("aria-pressed", "true");
  if (wide) {
    await expect(button(page, "글쓰기")).toHaveCount(0);
    await page.locator("#app").getByRole("button", { name: "타임라인", exact: true }).click();
  }
  const write = button(page, "글쓰기"), head = (await page.locator("#app header").boundingBox())!, at = (await write.boundingBox())!;
  expect(at.y).toBeGreaterThanOrEqual(head.y);
  expect(at.y + at.height).toBeLessThanOrEqual(head.y + head.height);
  await write.click();
  await expect(page).toHaveURL(origin + "#compose");
  const send = button(page, "게시");
  await expect(send).toBeDisabled();
  const text = page.getByRole("textbox", { name: "글쓰기" }), count = page.locator("#app .postCount");
  await expect(count).toHaveText("0 / 500");
  const field = (await page.locator("#app .postField").boundingBox())!, writer = (await page.locator("#app .writer").boundingBox())!;
  expect(field.y - writer.y - writer.height).toBeCloseTo(16, 0);
  if (wide) expect([field.width, field.height]).toEqual([520, 148]);
  await text.fill("가".repeat(501));
  await expect(count).toHaveText("501 / 500");
  await expect(send).toBeDisabled();
  await text.fill("창가의 기타");
  await send.click();
  await expect(page).toHaveURL(origin + "#feed");
  await expect(page.locator("#app .post").first()).toContainText("창가의 기타");
  await expect(page.locator("#app .shared")).toHaveCount(6);
});
