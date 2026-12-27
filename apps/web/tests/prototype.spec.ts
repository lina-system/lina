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
  // A wide window keeps the way to the ordinary chat in the header's menu.
  if ((page.viewportSize()?.width ?? 0) > 900) await page.locator(".gt-menu > summary").click();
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
  // The goal's page comes first, with its conversation folded into one line.
  await expect(main.locator(".gt-evidence")).toBeVisible();
  await expect(main).not.toContainText("첫차는 몇 시야?");
  await button(page, "대화 펼치기").click();
  await expect(main).toContainText("첫차는 몇 시야?");
  await button(page, "대화 접기").click();
  // Sending from the page opens the conversation at the new message.
  await button(page, "겨울호 원고 교정에 보내기").click();
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("");
  await expect(input(page, "겨울호 원고 교정")).toBeFocused();
  await expect(main).toContainText("마지막 문단");
  await button(page, "대화 접기").click();
  await button(page, "겨울 바다 특집.md").click();
  await expect(page).toHaveURL(origin + "#desk/0");
  await button(page, "뒤로").click();
  await expect(page).toHaveURL(origin + "#goal/1");
  await button(page, "상위 목표 겨울 바다 특집 발행").click();
  await expect(main).not.toContainText("첫차는 몇 시야?");
  await button(page, "하위 목표 겨울호 원고 교정").click();
  await page.reload();
  await button(page, "대화 펼치기").click();
  await expect(main).toContainText("첫차는 몇 시야?");
  await expect(page.locator("#app .gt-new .mine")).toHaveText(["첫차는 몇 시야?", "마지막 문단"]);
});

test("each ordinary chat and goal reopens at its own reading place with its own draft", async ({ page }) => {
  const phone = (page.viewportSize()?.width ?? 0) <= 900;
  const main = page.locator("#app main");
  const settled = async (hash: string) => {
    await expect(page).toHaveURL(origin + hash);
    await expect(page.locator(".layer")).toHaveCount(0);
  };
  const place = (selector = "#app main") =>
    page.locator(selector).evaluate((el) => {
      const top = el.getBoundingClientRect().top;
      const first = [...el.querySelectorAll(".mine")].find((row) => row.getBoundingClientRect().bottom > top)!;
      return { text: first.textContent, offset: first.getBoundingClientRect().top - top };
    });
  const chat = { hash: "#talk/0", row: page.locator('[data-do="talk:0"].g-chat'), field: page.getByRole("textbox", { name: "리나에게 메시지" }), send: "보내기", draft: "일반 초안", count: 18, up: 160 };
  const parent = { hash: "#goal/0", row: page.locator('[data-g="show:0"]'), field: input(page, "겨울 바다 특집 발행"), send: "겨울 바다 특집 발행에 보내기", draft: "특집 초안", count: 10, up: 230 };
  const child = { hash: "#goal/1", row: page.locator('[data-g="show:1"]'), field: input(page, "겨울호 원고 교정"), send: "겨울호 원고 교정에 보내기", draft: "교정 초안", count: 10, up: 300 };
  type Talk = typeof chat;
  const places = new Map<Talk, Awaited<ReturnType<typeof place>>>();
  const fromList = async (talk: Talk) => {
    if (phone) {
      await button(page, "뒤로").click();
      await settled("#home");
    }
    await talk.row.click();
    await settled(talk.hash);
  };
  const same = async (talk: Talk) => {
    await expect(talk.field).toHaveValue(talk.draft);
    const now = await place(), kept = places.get(talk)!;
    expect(now.text).toBe(kept.text);
    expect(Math.abs(now.offset - kept.offset)).toBeLessThanOrEqual(1);
  };

  await page.goto(origin + "#goal/1");
  for (const talk of [chat, parent, child]) {
    await fromList(talk);
    for (let i = 1; i <= talk.count; i++) {
      await talk.field.fill(talk.draft + " " + i);
      await button(page, talk.send).click();
    }
    await talk.field.fill(talk.draft);
    // The waiting list sits above the messages and folds on the next visit; the place must not move with it.
    if (talk === chat) await page.locator('#app [data-do="wait"]').dispatchEvent("click");
    await main.evaluate((el, up) => (el.scrollTop = el.scrollHeight - el.clientHeight - up), talk.up);
    places.set(talk, await place());
    expect(places.get(talk)!.text).toContain(talk.draft);
  }

  for (const talk of [chat, parent, child]) {
    await fromList(talk);
    await same(talk);
  }
  // The goal header leads to the ordinary chat.
  for (const goal of [child, parent]) {
    await fromList(goal);
    // A wide window keeps that way in the header's menu.
    if (!phone) await page.locator(".gt-menu > summary").click();
    await button(page, "리나 일반 대화").click();
    await settled(chat.hash);
    await same(chat);
  }

  // Back from a page above each conversation.
  await button(page, "파일 추가").click();
  await settled("#talk/0/attach");
  await page.goBack();
  await settled(chat.hash);
  await same(chat);
  for (const goal of [parent, child]) {
    await fromList(goal);
    // A plain click would scroll the file into view first and move the place.
    await page.locator("#app .fileCard").first().dispatchEvent("click");
    await expect(page).toHaveURL(/#desk\/\d+$/);
    await expect(page.locator(".layer")).toHaveCount(0);
    await page.goBack();
    await settled(goal.hash);
    await same(goal);
  }
  await fromList(chat);
  if (phone) {
    await button(page, "파일 추가").click();
    await settled("#talk/0/attach");
    await page.mouse.move(5, 400);
    await page.mouse.down();
    await page.mouse.move(225, 400, { steps: 12 });
    // The page under the finger already stands where the chat will open.
    const under = await place(".layer main");
    expect(under.text).toBe(places.get(chat)!.text);
    expect(Math.abs(under.offset - places.get(chat)!.offset)).toBeLessThanOrEqual(1);
    await page.mouse.up();
    await settled(chat.hash);
    await same(chat);
  }

  // A link to a task wins over the saved place.
  const task = page.locator("#app #task0");
  await expect(task).not.toBeInViewport();
  if (phone) {
    await button(page, "뒤로").click();
    await settled("#home");
    await button(page, "메뉴").click();
    await settled("#menu");
  }
  await button(page, "검색").click();
  await settled("#search");
  await page.locator("#search").fill("교정본 읽기");
  await page.locator("#found").getByRole("button", { name: "교정본 읽기" }).click();
  await settled(chat.hash);
  await expect(task).toHaveClass(/highlight/);
  await expect(task).toBeInViewport({ ratio: 1 });
  await expect(chat.field).toHaveValue(chat.draft);
  // It also wins from a page above the chat, where the link goes back in history instead of opening a new visit.
  await main.evaluate((el) => (el.scrollTop = el.scrollHeight));
  await expect(task).not.toBeInViewport();
  await page.locator("#app .fileCard").first().dispatchEvent("click");
  await settled("#desk/0");
  await page.locator('#app [data-do="jump:0"]').click();
  await settled(chat.hash);
  await expect(task).toHaveClass(/highlight/);
  await expect(task).toBeInViewport({ ratio: 1 });
  await expect(chat.field).toHaveValue(chat.draft);
  // Sending goes to the newest message.
  await button(page, chat.send).click();
  await expect(main.locator(".mine").last()).toHaveText(chat.draft);
  await expect(main.locator(".mine").last()).toBeInViewport({ ratio: 1 });
});

test("a monitor's page opens from its agent's chat and Back returns to the same place", async ({ page }) => {
  const main = page.locator("#app main"), card = page.locator("#app .monitorCard");
  const field = page.locator("#app #send").getByRole("textbox");
  await page.goto(origin + "#talk/4");
  for (let i = 1; i <= 18; i++) {
    await field.fill("설문 질문 " + i);
    await button(page, "보내기").click();
  }
  await main.evaluate((el) => (el.scrollTop = el.scrollHeight - el.clientHeight - 160));
  const top = () => main.locator(".mine").last().evaluate((el) => el.getBoundingClientRect().top);
  const before = await top();
  // A plain click would scroll the card into view first and move the place.
  await card.dispatchEvent("click");
  await expect(page).toHaveURL(origin + "#talk/4/monitor");
  await expect(page.locator(".layer")).toHaveCount(0);
  await expect(main.getByRole("heading", { name: "설문 응답 수" })).toBeInViewport();
  await page.goBack();
  await expect(page).toHaveURL(origin + "#talk/4");
  await expect(page.locator(".layer")).toHaveCount(0);
  await expect(main.locator(".mine").last()).toHaveText("설문 질문 18");
  expect(Math.abs((await top()) - before)).toBeLessThanOrEqual(1);
});

test("desktop keeps the goal list through agent switches; its own button folds it to a strip of faces", async ({ page }) => {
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
  await expect(board.locator(".g-row")).toHaveCount(1);
  await button(page, "이든 대화").click();
  await expect(button(page, "이든 필터 해제")).toHaveAttribute("aria-pressed", "true");
  await button(page, "전체 에이전트").click();
  await expect(button(page, "모아 펼치기")).toBeVisible();
  await button(page, "목표 목록 접기").click();
  await expect(button(page, proof)).toHaveCount(0);
  await page.reload();
  await expect(button(page, proof)).toHaveCount(0);
  // The strip still opens each agent's conversation and the to-dos, and opening one keeps it folded.
  await button(page, "모아 대화 · 목표 2").click();
  await expect(page).toHaveURL(origin + "#talk/2");
  await expect(board.locator(".g-cell.active")).toHaveAccessibleName("모아 대화 · 목표 2");
  await button(page, "내 할 일 6").click();
  await expect(page).toHaveURL(origin + "#todo");
  await expect(board.locator(".g-strip")).toBeVisible();
  await button(page, "목표 목록 펼치기").click();
  await button(page, proof).click();
  await expect(input(page, "겨울호 원고 교정")).toHaveValue("교정 초안");
  await button(page, "대화 펼치기").click();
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

test("an icon in the rail or the folded list says its name beside itself while the keyboard is on it", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop navigation");
  await page.goto(origin + "#talk/0");
  await button(page, "목표 목록 접기").click();
  await button(page, "LINA 홈").focus();
  await page.keyboard.press("Tab");
  for (const name of ["LINA 홈", "피드", "김서연 프로필", "이든 대화 · 목표 1"]) {
    const control = button(page, name);
    await control.focus();
    const at = await control.evaluate((el) => {
      const label = getComputedStyle(el, "::before");
      return { content: label.content, position: label.position, left: parseFloat(label.left), right: el.getBoundingClientRect().right };
    });
    expect(at.content).toBe(`"${name}"`);
    expect(at.position, "outside the strip's clip").toBe("fixed");
    expect(at.left).toBeGreaterThanOrEqual(at.right);
    await control.blur();
    expect(await control.evaluate((el) => getComputedStyle(el, "::before").content)).toBe("none");
  }
});

test("keyboard names in the rail and folded list leave open menus clear", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop navigation");
  const open = async (hash: string) => {
    await page.goto(origin + hash);
    await page.evaluate(() => (window as typeof window & { setTheme(dark: boolean): void }).setTheme(matchMedia("(prefers-color-scheme: dark)").matches));
  };
  const tabTo = async (icon: ReturnType<typeof button>) => {
    const stops = await page.locator("button, input, textarea, select, summary, a[href], [tabindex]").count();
    for (let i = 0; i <= stops; i++) {
      await page.keyboard.press("Tab");
      if (await icon.evaluate((el) => el.matches(":focus-visible"))) return;
    }
    await expect(icon).toBeFocused();
  };
  const clear = async (menu: ReturnType<typeof button>, name: string) => {
    await expect(menu).toBeInViewport({ ratio: 1 });
    const box = (await menu.boundingBox())!, radius = await menu.evaluate((el) => parseFloat(getComputedStyle(el).borderTopLeftRadius));
    const clip = { x: Math.ceil(box.x), y: Math.ceil(box.y), width: Math.floor(box.width) - 1, height: Math.floor(box.height) - 1 };
    const shown = await page.screenshot({ clip, animations: "disabled" });
    const bare = await page.screenshot({ clip, animations: "disabled", style: ":focus-visible::before, :focus-visible::after { visibility: hidden !important; }" });
    if (shown.equals(bare)) return;
    // A shadow behind the rounded corners may show through outside the menu.
    const unchanged = await page.evaluate(async ({ images, clip, box, radius }) => {
      const pixels = await Promise.all(images.map(async (png) => {
        const image = await createImageBitmap(new Blob([Uint8Array.from(atob(png), (c) => c.charCodeAt(0))], { type: "image/png" }));
        const ctx = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
        ctx.drawImage(image, 0, 0);
        return new Uint32Array(ctx.getImageData(0, 0, image.width, image.height).data.buffer);
      }));
      return pixels[0].every((pixel, i) => {
        if (pixel === pixels[1][i]) return true;
        const x = clip.x - box.x + i % clip.width, y = clip.y - box.y + Math.floor(i / clip.width);
        return Math.hypot(Math.max(0, radius - x, x + 1 - box.width + radius), Math.max(0, radius - y, y + 1 - box.height + radius)) > radius;
      });
    }, { images: [shown.toString("base64"), bare.toString("base64")], clip, box, radius });
    expect.soft(unchanged, `${name} leaves the menu clear`).toBe(true);
  };
  await open("#desk");
  await page.locator('[data-desk="filter"]').click();
  const kinds = page.locator('[data-desk="kinds"]'), list = page.locator(".deskMenu");
  await kinds.click();
  await expect(list).toBeVisible();
  await page.mouse.move(0, 0);
  const rail = page.locator(".g-mini button:visible");
  await expect(rail.first()).toHaveAccessibleName("LINA 홈");
  const icons = await rail.all();
  for (const opened of [true, false]) {
    if (!opened) {
      await kinds.press("Escape");
      await expect(list).toHaveCount(0);
    }
    for (const icon of icons) {
      await tabTo(icon);
      // Tabbing through the files can scroll the filter away before reaching the rail.
      if (icon === icons[0]) await page.locator(".deskPage").evaluate((el) => el.scrollIntoView({ block: "start" }));
      const name = (await icon.getAttribute("aria-label"))!;
      if (opened) await clear(list, name);
      else expect(await icon.evaluate((el) => getComputedStyle(el, "::before").content)).toBe(`"${name}"`);
    }
  }

  // Desk has no goal list. Open the goal's own menu beside a folded list.
  await open("#goal/1");
  await button(page, "목표 목록 접기").click();
  const summary = page.locator(".gt-menu > summary"), menu = page.locator(".gt-menu > div");
  const face = button(page, "이든 대화 · 목표 1");
  await summary.click();
  await tabTo(face);
  await clear(menu, "이든");
  await summary.click();
  await expect(menu).toBeHidden();
  await tabTo(face);
  expect(await face.evaluate((el) => getComputedStyle(el, "::before").content)).toBe('"이든 대화 · 목표 1"');
});

test("desktop rail holds five destinations; the Feed holds its timeline, Nodes and Scenarios open from Me", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop navigation");
  await page.goto(origin + "#desk");
  const rail = page.locator("#goal-board .g-mini"), names = ["홈", "피드", "데스크", "검색", "설정"];
  await expect(rail.getByRole("button").first()).toHaveAccessibleName("LINA 홈");
  await expect(rail.locator("nav button")).toHaveCount(names.length);
  for (const [i, name] of names.entries()) await expect(rail.locator("nav button").nth(i)).toHaveAccessibleName(name);
  await button(page, "피드").click();
  await expect(button(page, "타임라인")).toHaveAttribute("aria-pressed", "true");
  await button(page, "아티클").click();
  await expect(button(page, "아티클")).toHaveAttribute("aria-pressed", "true");
  await expect(page).toHaveURL(origin + "#feed");
  await page.goto(origin + "#world");
  await expect(rail.locator("nav button.active")).toHaveAccessibleName("피드");
  for (const [name, route] of [["노드", "nodes"], ["시나리오", "scenario"]]) {
    await rail.locator('[data-do="go:me"]').click();
    await expect(page).toHaveURL(origin + "#me");
    const row = page.locator(`#app main [data-do="go:${route}"]`);
    await expect(row).toContainText(name);
    await row.click();
    await expect(page).toHaveURL(`${origin}#${route}`);
  }
});

test("desktop opens a goal's menu with a right-click", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop navigation");
  await page.goto(origin + "#talk/0");
  const row = page.locator('#goal-board [data-goal="0"] button').first(), menu = page.getByRole("menu");
  await row.click({ button: "right" });
  await expect(menu.getByRole("menuitem").first()).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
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
  await page.goto(origin + "#todo");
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
  await page.locator('#app [data-do="go:me"]').tap();
  await expect(page).toHaveURL(origin + "#me");
  await page.locator('#app [data-do="profile"]').tap();
  await expect(page).toHaveURL(origin + "#profile");
  await expect(page.locator("dialog[open]")).toHaveCount(0);
  await button(page, "뒤로").tap();
  await expect(page).toHaveURL(origin + "#me");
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

// Two window sizes set in a row can reach the page as one, so wait until it has handled this one.
async function resizeTo(page: Page, width: number) {
  await page.evaluate((next) => {
    Object.assign(window, { resized: new Promise<void>((done) => window.addEventListener("resize", function seen() {
      if (innerWidth !== next) return;
      window.removeEventListener("resize", seen);
      done();
    })) });
  }, width);
  await page.setViewportSize({ width, height: 900 });
  await page.evaluate(() => (window as unknown as { resized: Promise<void> }).resized);
}

test("the chat keeps 360 px beside the agent's panel, and a narrow window folds the goal list until the panel closes", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop layout");
  await page.goto(origin + "#talk/0/state");
  const chat = page.locator("#app .workspace"), panel = page.locator(".agent-panel"), list = page.locator("#goal-board .g-tree"), strip = page.locator("#goal-board .g-strip");
  for (const width of [901, 1042, 1043, 1100, 1121, 1161, 1440, 1626]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(width > 1042 ? list : strip, String(width)).toBeVisible();
    // Crossing a layout width draws the page again, so an element can be replaced between two reads.
    await expect.poll(async () => (await chat.boundingBox())?.width ?? 0, String(width)).toBeGreaterThanOrEqual(360);
    await expect.poll(async () => (await panel.boundingBox())?.width ?? 0, String(width)).toBeGreaterThanOrEqual(320);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), String(width)).toBe(0);
  }
  await page.setViewportSize({ width: 1024, height: 900 });
  await button(page, "목표 목록 펼치기").click();
  await expect(list).toBeVisible();
  await expect(panel).toBeVisible();
  await button(page, "목표 목록 접기").click();
  await expect(strip).toBeVisible();
  await button(page, "목표 목록 펼치기").click();
  await expect(list).toBeVisible();
  await resizeTo(page, 1100);
  await resizeTo(page, 1024);
  await expect(strip).toBeVisible();
  await page.goto(origin + "#talk/0");
  await expect(list).toBeVisible();
});

test("every page header is as high as the goal list's, and the menu marks Settings on a node page", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop layout");
  for (const [route, count] of [["talk/0/state", 2], ["compose", 1], ["settings", 2], ["nodes", 2]] as const) {
    await page.goto(origin + "#" + route);
    const headers = page.locator("#app header:visible");
    await expect(headers, route).toHaveCount(count);
    expect(await headers.evaluateAll((all) => all.map((each) => each.getBoundingClientRect().height)), route).toEqual(Array(count).fill(60));
  }
  await expect(page.locator(".g-mini nav .active")).toHaveAccessibleName("설정");
});

test("holding Space previews a goal in a list unfolded beside the panel while the kept choice is folded", async ({ page }) => {
  test.skip((page.viewportSize()?.width ?? 0) <= 900, "Desktop layout");
  await page.goto(origin + "#talk/0/state");
  await button(page, "목표 목록 접기").click();
  await resizeTo(page, 1024);
  await button(page, "목표 목록 펼치기").click();
  await page.locator("#goal-board .g-item button").first().focus();
  await page.keyboard.down("Space");
  await expect(page.locator(".g-detail.g-held")).toBeVisible();
  await page.keyboard.up("Space");
  await expect(page.locator(".g-detail.g-held")).toHaveCount(0);
  await expect(page).toHaveURL(origin + "#talk/0/state");
});

test("Me opens the notice list in the profile menu, and Escape closes only the menu", async ({ page }) => {
  const phone = (page.viewportSize()?.width ?? 0) <= 900;
  const notices = page.getByRole("region", { name: "알림" });
  const open = async () => {
    if (!page.url().endsWith("#me")) await button(page, "김서연 프로필").click();
    await page.locator(".me").getByRole("button", { name: /^알림/ }).click();
    await expect(notices.getByRole("listitem")).toHaveCount(3);
  };
  await page.goto(origin + (phone ? "#menu" : "#talk/0/state"));
  await open();
  if (!phone) {
    await page.keyboard.press("Escape");
    await expect(notices).toHaveCount(0);
    await expect(page).toHaveURL(origin + "#me");
    await expect(page.locator(".me").getByRole("button", { name: /^알림/ })).toBeFocused();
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
    await expect(field).toBeVisible({ visible: !phone });
    if (!phone) expect(await chat.evaluate((el) => el.scrollTop)).toBe(60);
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
