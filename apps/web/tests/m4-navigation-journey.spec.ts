import { expect, test } from "@playwright/test";
import { gotoSynthetic, settledAnimations } from "./helpers";

const desktop = { width: 1280, height: 800 };
test.use({ viewport: desktop, hasTouch: true });

test("scrolling shrinks the phone glass bar and resizing keeps the same list and history", async ({ page }, info) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/todos", "&todos=many");
  const main = page.locator(".phone-main"), bar = page.getByTestId("tab-bar"), search = page.getByTestId("chat-search");
  const state = () => page.evaluate(() => [location.href, history.length, history.state]);
  const before = await state();
  const height = async () => (await bar.boundingBox())!.height;
  await expect(bar).toBeVisible();
  await settledAnimations(page);
  const rest = await height();
  expect((await search.boundingBox())!.width).toBe(rest);
  await page.screenshot({ path: info.outputPath("bar-rest.png") });
  await main.evaluate(node => { node.scrollTop = 160; });
  await expect(page.getByTestId("sidebar")).toHaveAttribute("data-shrunk", "");
  await settledAnimations(page);
  expect(await height()).toBeLessThan(rest);
  expect((await search.boundingBox())!.width).toBe(await height());
  await expect(bar.locator("button > span:last-of-type")).toHaveText(["홈", "할 일", "데스크", "피드", "나"]);
  await page.screenshot({ path: info.outputPath("bar-shrunk.png") });
  await main.evaluate(node => { node.scrollTop -= 24; });
  await expect.poll(height).toBe(rest);
  await main.evaluate(node => { node.scrollTop = 160; });
  await expect(page.getByTestId("sidebar")).toHaveAttribute("data-shrunk", "");
  for (const width of [600, 390]) {
    await page.setViewportSize({ width, height: 844 });
    await expect(page.getByTestId(width === 600 ? "rail" : "tab-bar")).toBeVisible();
    expect(await state()).toEqual(before);
    expect(await main.evaluate(node => node.scrollTop)).toBe(160);
    await expect(page.getByTestId("sidebar")).not.toHaveAttribute("data-shrunk", "");
  }
});

test("the tablet rail toggles the Home list and returns to the same conversation without sliding", async ({ page }) => {
  await page.setViewportSize({ width: 768, height: 900 });
  await gotoSynthetic(page, "#/talk", "&chats=demo");
  await page.getByTestId("goal-talk-1").getByRole("link").click();
  await expect(page).toHaveURL(/talk\/ag-2$/);
  const toggle = page.getByTestId("toggle-goals");
  await toggle.click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await toggle.click();
  await expect(page).toHaveURL(/talk\/ag-2$/);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await page.getByTestId("nav-desk").click();
  await expect(page.getByTestId("screen-desk")).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-nav", /.+/);
});

test("desktop list belongs to the selected tab", async ({ page }, info) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/talk");
  await expect(page.getByTestId("goal-list").getByRole("heading", { name: "홈", exact: true })).toBeVisible();
  for (const tab of ["feed", "desk", "me"] as const) {
    await gotoSynthetic(page, `#/${tab}`);
    const list = page.getByTestId(`screen-${tab}`);
    await expect(list).toBeVisible();
    await settledAnimations(page);
    await page.screenshot({ path: info.outputPath(`desktop-${tab}.png`) });
    expect.soft(await page.getByTestId("goal-list").count(), tab).toBe(0);
    await expect(page.locator(".content").getByTestId(`screen-${tab}`)).toBeVisible();
    const rail = await page.getByTestId("sidebar").boundingBox();
    expect((await page.locator(".content").boundingBox())!.x).toBe(rail!.x + rail!.width + 8);
  }
});

test("a pending request and a change of screen leave the original conversation intact", async ({ page }) => {
  await gotoSynthetic(page, "#/talk", "&chats=demo&cards=demo&reports=demo&todos=prepared");
  const agent = (name: string) => page.getByTestId("goal-list").getByRole("link", { name: `${name} 대화`, exact: true });
  await agent("Pesk").click();
  const field = page.getByRole("textbox", { name: "메시지" });
  const draft = "지난달 정산에서 누락된 영수증과 이번 달에 이월한 항목을 날짜별로 확인해 주세요. ".repeat(8);
  await field.fill(draft);
  const chooser = page.waitForEvent("filechooser");
  await page.getByTestId("talk-attach").click();
  await (await chooser).setFiles({ name: "receipt.png", mimeType: "image/png", buffer: await field.screenshot() });
  const photo = page.getByTestId("attach-picture").locator("img");
  await expect(photo).toBeVisible();
  const source = await photo.evaluate((img: HTMLImageElement) => img.src);
  const turns = page.locator(".agent-talk-turns");
  await settledAnimations(page);
  // Read up to a to-do's card, cut by the top edge: a phone words that row in its own way.
  await turns.evaluate((el) => { el.scrollTop += el.querySelector('li:has([data-item="c-todo"])')!.getBoundingClientRect().top - el.getBoundingClientRect().top + 10; });
  await expect(page.getByTestId("talk-jump")).toBeVisible();
  const position = (region = turns) => region.evaluate((el) => {
    const edge = el.getBoundingClientRect().top;
    const first = [...el.querySelectorAll("ol.talk > li")].find((row) => row.getBoundingClientRect().bottom > edge + 1)!;
    return { key: first.getAttribute("data-thread-key"), title: first.querySelector(".item-card-title")?.textContent, text: first.textContent, offset: Math.round(first.getBoundingClientRect().top - edge) };
  });
  const before = await position();
  expect(before.key).toBeTruthy();
  expect(before.title).toBe("세탁소 옷 찾기");
  await agent("Quenna").click();
  await expect(page.getByTestId("agent-talk-name")).toHaveText("Quenna");
  await expect(field).toHaveValue("");
  await expect(photo).toHaveCount(0);
  await page.getByTestId("home-todos").click();
  await page.setViewportSize({ width: 390, height: 844 });
  const request = page.locator('[data-testid=todo-row][data-id="T16"]');
  await request.locator(".row-button").tap();
  await expect(request.getByRole("link", { name: "quote.pdf" })).toHaveAttribute("href", "#/desk/inbox/quote.pdf");
  await page.getByTestId("nav-home").click();
  await agent("Quenna").click();
  await expect(page.getByTestId("agent-talk-name")).toHaveText("Quenna");
  await page.getByTestId("talk-panel").tap();
  await page.getByTestId("side-close").tap();
  await expect(page.getByTestId("side-panel")).toHaveCount(0);
  await page.goBack();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await agent("Pesk").click();
  await expect(field).toHaveValue(draft);
  await expect(photo).toHaveAttribute("src", source);
  await expect(page.getByTestId("talk-jump")).toBeVisible();
  await settledAnimations(page);
  // A phone words a to-do's due day and agent in its own way, so there the row's key and title say it is the same one.
  await expect.poll(() => position(page.locator(".phone-main"))).toEqual({ ...before, text: expect.stringContaining(before.title!) });
  await page.setViewportSize(desktop);
  await expect(agent("Pesk")).toHaveAttribute("aria-current", "page");
  await expect(page.getByTestId("talk-jump")).toBeVisible();
  await page.getByTestId("talk-panel").click();
  await expect(page.getByTestId("side-panel")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("side-panel")).toHaveCount(0);
  await settledAnimations(page);
  await expect(field).toHaveValue(draft);
  await expect(photo).toHaveAttribute("src", source);
  await expect.poll(() => position()).toEqual(before);
});

test("native Back after reload keeps the six most recent levels including Home", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/talk", "&chats=demo");
  await page.getByTestId("goal-talk-0").getByRole("link").click();
  const search = page.getByTestId("search-palette");
  for (const [name, id] of [["Mirel", 2], ["Quenna", 3], ["Pesk", 1]] as const) {
    await page.locator(".navbar").getByRole("button", { name: "검색" }).click();
    await search.getByRole("textbox").fill(name);
    await search.locator('[data-kind="agent"]').filter({ hasText: name }).click();
    await expect(page).toHaveURL(new RegExp(`/talk/ag-${id}$`));
    await expect(search).toHaveCount(0);
  }
  expect(await page.evaluate(() => history.state)).toEqual({ i: 5 });
  await page.reload();
  await expect(page.getByTestId("chat-back")).toBeVisible();
  for (const [name, id] of [["Pesk", 3], ["Quenna", 2]] as const) {
    await page.goBack();
    await expect(search.getByRole("textbox")).toHaveValue(name);
    await page.goBack();
    await expect(page).toHaveURL(new RegExp(`/talk/ag-${id}$`));
  }
  await page.goBack();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  expect(await page.evaluate(() => history.state)).toEqual({ i: 0 });
});

test("phone node removal returns to the original list and Back goes to Me", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/talk");
  await page.getByTestId("nav-settings").click();
  await page.getByTestId("nav-nodes").getByRole("link").click();
  const node = page.getByTestId("node-row").getByRole("link", { name: /솔방울/ });
  await node.click();
  await page.getByTestId("node-remove").click();
  await page.getByTestId("node-action-sheet").getByRole("textbox").fill("솔방울");
  await page.getByTestId("node-confirm").click();
  await expect(page.getByTestId("screen-nodes")).toBeVisible();
  await expect(node).toHaveCount(0);
  await expect(page).toHaveURL(/#\/settings\/device$/);
  await page.goBack();
  await expect(page.getByTestId("screen-me")).toBeVisible();
});

test("phone profile, notices and details have no bottom dialog or vertical entrance", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/");
  const check = async (id: string) => {
    const frame = page.getByTestId(id);
    await expect(frame).toHaveAttribute("data-frame", "page");
    await expect(page.locator("dialog[open], [role=dialog], .detail-scrim, .side-grab")).toHaveCount(0);
    expect(await page.locator(".stack *").evaluateAll(els => els.some(el => getComputedStyle(el).animationName.includes("sheet-up")))).toBe(false);
    if (id !== "detail-frame") expect(await frame.boundingBox()).toEqual({ x: 0, y: 0, width: 390, height: 844 });
  };
  await page.getByTestId("nav-settings").tap();
  const rows = page.getByTestId("screen-me").getByRole("list");
  const lefts = await Promise.all(["설정", "노드", "시나리오"].map(label => rows.getByText(label, { exact: true }).evaluate(element => {
    const text = document.createRange();
    text.selectNodeContents(element.firstChild!);
    return text.getBoundingClientRect().left;
  })));
  expect(lefts).toEqual([lefts[0], lefts[0], lefts[0]]);
  await page.getByTestId("person").tap();
  await check("profile-menu");
  await page.getByTestId("bell").tap();
  await check("notices");
  await page.goBack();
  await check("profile-menu");
  await page.getByTestId("profile-close").tap();
  await expect(page.getByTestId("profile-menu")).toHaveCount(0);
  await expect(page.getByTestId("person")).toBeVisible();
  await gotoSynthetic(page, "#/items/T2");
  await check("detail-frame");
});

for (const theme of ["light", "dark"] as const) test(`navigation continuity and Back in ${theme}`, async ({ page }, info) => {
  await page.emulateMedia({ colorScheme: theme });
  await gotoSynthetic(page, "#/talk", "&chats=demo&todos=prepared");
  for (const width of [390, 768, 1024, 1440]) {
    await page.setViewportSize({ width, height: width < 900 ? 844 : 900 });
    const tabs = page.getByTestId(width < 600 ? "tab-bar" : "rail");
    await expect(tabs).toBeVisible();
    await expect(tabs.locator("button[aria-current=page]")).toHaveAttribute("data-testid", "nav-home");
    if (width < 600) await expect(tabs.locator("button > span:last-of-type")).toHaveText(["홈", "할 일", "데스크", "피드", "나"]);
    else {
      await expect(page.getByTestId("sidebar")).toHaveCSS("width", "64px");
      await expect(page.getByTestId("chat-search").locator("svg")).toHaveCSS("width", "20px");
      expect(await tabs.locator("button").evaluateAll(nodes => nodes.map(n => n.getAttribute("title")))).toEqual(["홈", "피드", "데스크", "검색", "설정", "나"]);
      await expect(tabs.locator("button > span:not(.tab-face)")).toHaveCount(0);
      await expect(page.getByTestId("nav-home")).toHaveCSS("width", "42px");
    }
    await expect(page.getByTestId("goal-list")).toBeVisible();
    await expect(page.getByTestId("todos-dot")).toHaveCount(width < 600 ? 1 : 0);
    if (width < 600) await expect(page.getByTestId("nav-todos")).toHaveAccessibleName("할 일 " + await page.locator(".home-todos small").innerText());
    await settledAnimations(page);
    await page.screenshot({ path: info.outputPath(`navigation-${theme}-${width}.png`) });
  }
  const toggle = page.getByTestId("toggle-goals");
  await toggle.click();
  await expect(page.getByTestId("goal-list")).toHaveCount(0);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(toggle).toBeFocused();
  const strip = page.getByTestId("goal-strip");
  expect((await strip.boundingBox())!.width).toBe(68);
  await expect(strip.getByRole("link")).toHaveCount(4);
  await strip.getByRole("link", { name: /^Quenna 대화/ }).click();
  await expect(page).toHaveURL(/\/talk\/ag-3$/);
  await expect(strip.locator("[aria-current=page]")).toHaveAttribute("title", "Quenna");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await expect(toggle).toBeFocused();
  for (const index of [0, 1, 2, 0]) {
    await page.getByTestId(`goal-talk-${index}`).getByRole("link").click();
    await expect(page).toHaveURL(new RegExp(`/talk/ag-${index + 1}$`));
    expect(await page.evaluate(() => history.state)).toEqual({ i: 1 });
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByTestId("tab-bar")).toHaveCount(0);
  await page.getByTestId("chat-back").click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await page.getByTestId("home-todos").click();
  await expect(page.getByTestId("todo-quick-add")).toBeVisible();
  await expect(page.getByTestId("todo-group-today")).toBeVisible();
  await page.getByTestId("nav-settings").click();
  await page.getByTestId("nav-nodes").getByRole("link").click();
  await expect(page.getByTestId("tab-bar")).toBeVisible();
  await page.getByTestId("nav-desk").click();
  await expect(page.getByTestId("screen-desk")).toBeVisible();
  await page.getByTestId("nav-settings").click();
  await expect(page.getByTestId("screen-nodes")).toBeVisible();
  await page.getByTestId("nav-settings").click();
  await expect(page.getByTestId("screen-me")).toBeVisible();
  await page.goBack();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await page.getByTestId("goal-talk-1").getByRole("link").click();
  await page.locator(".navbar").getByRole("button", { name: "검색" }).click();
  const search = page.getByTestId("search-palette");
  await expect(search.getByRole("textbox")).toBeFocused();
  await expect(search.getByRole("radio")).toHaveCount(0);
  await search.getByRole("textbox").fill("Pesk");
  await expect(search.getByRole("radio")).toHaveCount(5);
  await search.getByRole("radio", { name: "대화" }).click();
  await search.getByTestId("search-row").first().click();
  await expect(search).toHaveCount(0);
  await page.goBack();
  await expect(search.getByRole("textbox")).toHaveValue("Pesk");
  await expect(search.getByRole("radio", { name: "대화" })).toBeChecked();
  await page.getByTestId("search-close").click();
  await expect(page).toHaveURL(/talk\/ag-2$/);
});

test("to-dos are a phone tab one step above Home, kept while another tab is open", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/talk", "&chats=demo&cards=demo&reports=demo&todos=prepared");
  const tab = (id: string) => page.getByTestId("nav-" + id), depth = () => page.evaluate(() => history.state.i);
  const current = (id: string) => expect(page.getByTestId("tab-bar").locator("[aria-current=page]")).toHaveAttribute("data-testid", "nav-" + id);
  await tab("todos").click();
  await expect(page).toHaveURL(/#\/todos$/);
  await current("todos");
  await expect(page.getByTestId("back")).toHaveCount(0);
  expect(await depth()).toBe(1);
  const request = page.locator('[data-testid=todo-row][data-id="T16"]');
  await request.locator(".row-button").click();
  await request.getByRole("link", { name: "quote.pdf" }).click();
  await expect(page).toHaveURL(/#\/desk\/inbox\/quote\.pdf$/);
  await current("todos");
  await tab("feed").click();
  await current("feed");
  await tab("todos").click();
  await expect(page).toHaveURL(/#\/desk\/inbox\/quote\.pdf$/);
  await current("todos");
  await tab("todos").click();
  await expect(page).toHaveURL(/#\/todos$/);
  await tab("feed").click();
  await tab("home").click();
  await expect(page).toHaveURL(/#\/talk$/);
  await current("home");
  expect(await depth()).toBe(0);
  await tab("todos").click();
  await current("todos");
  await page.goBack();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await current("home");
});

for (const width of [320, 390]) test(width + ": every phone tab and the round button is a full touch target inside the window", async ({ page }) => {
  await page.setViewportSize({ width, height: 844 });
  await gotoSynthetic(page, "#/talk", "&chats=demo&todos=prepared");
  const targets = page.getByTestId("sidebar").locator("button");
  await expect(targets).toHaveCount(6);
  for (const box of await targets.evaluateAll(all => all.map(el => el.getBoundingClientRect().toJSON()))) {
    expect(box.width).toBeGreaterThanOrEqual(44);
    expect(box.height).toBeGreaterThanOrEqual(44);
    expect(box.right).toBeLessThanOrEqual(width);
  }
  // Text at its own size, then doubled as a phone's text size setting does.
  for (const scale of [1, 2]) for (const label of await page.getByTestId("tab-bar").locator("button > span:last-of-type").all()) {
    const { over, lines } = await label.evaluate((el, scale) => {
      el.style.fontSize = parseFloat(getComputedStyle(el.parentElement!).fontSize) * scale + "px";
      const box = el.getBoundingClientRect();
      return { over: box.width - el.parentElement!.getBoundingClientRect().width, lines: Math.round(box.height / parseFloat(getComputedStyle(el).fontSize)) };
    }, scale);
    expect(over, scale + "x").toBeLessThanOrEqual(0);
    expect(lines, scale + "x").toBe(1);
  }
  // Doubled text and its icon stay inside the tab, also in the bar a scrolled page shrinks.
  for (const shrunk of [false, true]) {
    await page.getByTestId("sidebar").evaluate((nav, on) => nav.toggleAttribute("data-shrunk", on), shrunk);
    await settledAnimations(page);
    const outside = await page.getByTestId("tab-bar").locator("button").evaluateAll(tabs => tabs.map(tab => {
      const box = tab.getBoundingClientRect(), label = tab.querySelector(":scope > span:last-of-type")!.getBoundingClientRect(), icon = tab.firstElementChild!.getBoundingClientRect();
      return Math.max(box.top - icon.top, label.bottom - box.bottom);
    }));
    expect(Math.max(...outside), shrunk ? "shrunk" : "at rest").toBeLessThanOrEqual(0.5);
  }
  await page.emulateMedia({ forcedColors: "active" });
  await expect(page.getByTestId("nav-home")).toHaveCSS("outline-style", "solid");
  await expect(page.getByTestId("nav-desk")).toHaveCSS("outline-style", "none");
});
