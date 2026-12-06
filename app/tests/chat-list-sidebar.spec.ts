import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test";

// lina-app#514: the messenger-style chat list and the sidebar beside the chat (a sheet over it on a phone), in a real
// browser at 1280 and 390 on the synthetic scene. `&chats=demo` gives two agents a last message (the order, the dot),
// `&cards=demo` a goal's card in the first agent's chat and `&reports=demo` a report's card.
const SCENE = "/app/?source=synthetic&chats=demo&cards=demo&reports=demo";
const CHAT = `${SCENE}#/talk/ag-1`;
/** The scene the list is read on: the to-do count and each agent's last message are the plain scene's. */
const LIST = "/app/?source=synthetic&chats=demo";

const onPhone = (info: TestInfo) => info.project.name === "phone";
const side = (page: Page) => page.getByTestId("side-panel");
const chat = (page: Page) => page.getByTestId("agent-talk");
const goalCard = (page: Page, id: string) => page.locator(`[data-testid=item-card][data-item="${id}"]`);

/** The part of the page that scrolls the conversation: the whole screen on a phone, the thread beside the sidebar. */
const scrollerSelector = (phone: boolean) => (phone ? ".phone-main" : ".agent-talk-turns");

/** Waits for every animation that ends (a sheet rising, a row fading) to end; the running mark's loop does not. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(() => Promise.all(document.getAnimations().filter((each) => each.effect?.getComputedTiming().endTime !== Infinity).map((each) => each.finished.catch(() => undefined))));
}

/** Presses Escape until `gone` is gone: the key is heard once the surface has been drawn and its listener attached. */
async function escapeUntilGone(page: Page, gone: Locator): Promise<void> {
  await expect(async () => {
    await page.keyboard.press("Escape");
    await expect(gone).toHaveCount(0, { timeout: 500 });
  }).toPass();
}

/** The words a surface shows, one string per line, as a person reads them. */
async function lines(locator: Locator): Promise<string[]> {
  return (await locator.innerText()).split("\n").map((line) => line.trim()).filter(Boolean);
}

/** The first message of the conversation that reaches below the scroller's top edge, and where it starts under that edge. */
async function topEdge(page: Page, phone: boolean) {
  return page.evaluate((selector) => {
    const scroller = document.querySelector(selector)!;
    const top = scroller.getBoundingClientRect().top;
    const items = [...document.querySelectorAll("ol.talk > li")];
    const index = items.findIndex((item) => item.getBoundingClientRect().bottom > top + 1);
    return { scrollTop: Math.round(scroller.scrollTop), index, offset: Math.round(items[index]!.getBoundingClientRect().top - top) };
  }, scrollerSelector(phone));
}

/** How far the last message's bottom is above the line under the thread (the status line, else the field): negative when it is under it. */
async function clearanceAboveStatus(page: Page): Promise<number> {
  return page.evaluate(() => {
    const last = [...document.querySelectorAll("ol.talk > li")].at(-1)!.getBoundingClientRect();
    const status = document.querySelector("[data-testid=doing-line]") ?? document.querySelector("[data-testid=agent-talk] textarea");
    return Math.round(status!.getBoundingClientRect().top - last.bottom);
  });
}

test.describe("the chat list", () => {
  test("rows in order: the to-do row with its count, the agents heading, then the agents by newest message", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    const list = page.getByTestId("sidebar");
    const order = await list.locator("[data-testid=nav-todos], h2.nav-head, [data-testid^=nav-talk-]").evaluateAll((all) => all.map((each) => (each.tagName === "H2" ? `heading:${each.textContent}` : (each as HTMLElement).dataset.testid)));
    expect(order).toEqual(["nav-todos", "heading:에이전트", "nav-talk-0", "nav-talk-2", "nav-talk-1"]);
    await expect(page.getByTestId("nav-todos")).toContainText("할 일");
    await expect(page.getByTestId("nav-todos").getByTestId("nav-count")).toHaveText("6");
    expect(await page.getByTestId("nav-talk-0").locator("a").getAttribute("aria-label")).toBe("Pesk");
    expect(await page.getByTestId("nav-talk-2").locator("a").getAttribute("aria-label")).toBe("Quenna");
    expect(await page.getByTestId("nav-talk-1").locator("a").getAttribute("aria-label")).toBe("Mirel");
  });

  test("each agent row has a face, a name and its last message in one line", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    for (const [row, name, preview] of [
      ["nav-talk-0", "Pesk", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."],
      ["nav-talk-2", "Quenna", "금요일까지 정리해서 올릴게요."],
    ] as const) {
      const one = page.getByTestId(row);
      await expect(one.locator(".mark")).toHaveCount(1);
      await expect(one.locator(".nav-label")).toHaveText(name);
      const last = one.getByTestId("talk-preview");
      await expect(last).toHaveText(preview);
      // One line: it does not wrap, and it ends inside the row.
      const look = await last.evaluate((element) => ({ wrap: getComputedStyle(element).whiteSpace, tall: element.getBoundingClientRect().height, line: parseFloat(getComputedStyle(element).lineHeight), right: element.getBoundingClientRect().right }));
      expect(look.wrap).toBe("nowrap");
      expect(look.tall).toBeLessThan(look.line * 1.5);
      expect(look.right).toBeLessThanOrEqual((await one.boundingBox())!.x + (await one.boundingBox())!.width);
    }
    await expect(page.getByTestId("nav-talk-1").locator(".mark")).toHaveCount(1);
    await expect(page.getByTestId("nav-talk-1").getByTestId("talk-preview")).toHaveCount(0);
  });

  test("a mark shows on an agent with a running goal", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    await expect(page.getByTestId("nav-talk-0").getByTestId("talk-running")).toHaveCount(1);
    await expect(page.getByTestId("nav-talk-1").getByTestId("talk-running")).toHaveCount(1);
    await expect(page.getByTestId("nav-talk-2").getByTestId("talk-running")).toHaveCount(0);
  });

  test("the dot is on a chat this device has not shown, gone after opening it and still gone after a reload", async ({ page }, info) => {
    const phone = onPhone(info);
    await page.goto(LIST);
    const dotted = () => page.locator("[data-testid^=nav-talk-]").evaluateAll((rows) => rows.filter((row) => row.querySelector("[data-testid=talk-unseen]")).map((row) => (row as HTMLElement).dataset.testid));
    // A phone shows the list first, with a dot on each of the two chats with a message. A wide window opened the first chat.
    await expect.poll(dotted).toEqual(phone ? ["nav-talk-0", "nav-talk-2"] : ["nav-talk-2"]);
    await page.getByTestId("nav-talk-2").getByRole("link").click();
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Quenna");
    if (phone) await page.getByTestId("chat-back").click();
    await expect.poll(dotted).toEqual(phone ? ["nav-talk-0"] : []);
    await page.reload();
    await expect(page.getByTestId("freshness-line")).toHaveText("");
    if (phone && (await page.getByTestId("chat-back").count())) await page.getByTestId("chat-back").click();
    await expect(page.getByTestId("nav-talk-0")).toBeVisible();
    await expect.poll(dotted).toEqual(phone ? ["nav-talk-0"] : []);
  });

  test("the search opens by its field, filters as typed, opens a goal in its agent's sidebar and closes with Escape", async ({ page }, info) => {
    await page.goto(`${LIST}#/talk`);
    await page.getByTestId("chat-search").click();
    const palette = page.getByTestId("search-palette");
    await expect(palette).toBeVisible();
    const field = palette.getByRole("textbox", { name: "검색" });
    await expect(field).toBeFocused();
    const all = await palette.getByTestId("search-row").count();
    expect(all).toBeGreaterThan(3);
    await field.pressSequentially("릴리");
    await expect(palette.getByTestId("search-row")).toHaveCount(1);
    await expect(palette.locator("[data-testid=search-row][data-kind=goal]")).toContainText("릴리스 노트 정리");
    await field.fill("Pes");
    await expect(palette.getByTestId("search-row")).toHaveCount(1);
    await expect(palette.locator("[data-testid=search-row][data-kind=agent]")).toContainText("Pesk");
    await field.fill("릴리");
    await palette.locator("[data-testid=search-row][data-kind=goal]").click();
    await expect(palette).toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G1$/);
    await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    await expect(side(page)).toContainText("릴리스 노트 정리");
    // On a wide window the list stays beside the chat: Escape closes the search first, and only then the sidebar.
    if (onPhone(info)) return;
    await page.getByTestId("chat-search").click();
    await expect(page.getByTestId("search-palette")).toBeVisible();
    await escapeUntilGone(page, page.getByTestId("search-palette"));
    await expect(side(page)).toBeVisible();
  });

  test("a to-do the search finds opens the to-do list with its keeper's chat at the to-do's card", async ({ page }, info) => {
    await page.goto(`${SCENE}#/talk`);
    await page.getByTestId("chat-search").click();
    const palette = page.getByTestId("search-palette");
    await palette.getByRole("textbox", { name: "검색" }).fill("세탁소");
    await expect(palette.getByTestId("search-row")).toHaveCount(1);
    await palette.locator("[data-testid=search-row][data-kind=todo]").click();
    await expect(palette).toHaveCount(0);
    await expect(page).toHaveURL(/#\/todos/);
    // The panel's head names the agent on a wide window; on a phone the panel is the screen and the chat's bar does.
    if (onPhone(info)) await expect(page.getByTestId("agent-talk-name")).toHaveText("Pesk");
    else await expect(page.getByTestId("todo-panel").getByTestId("panel-name")).toHaveText("Pesk");
    await expect(chat(page)).toBeVisible();
    await expect(goalCard(page, "c-todo")).toBeInViewport();
  });

  test("Control+K opens the search, Escape and its close button close it", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    await expect(page.getByTestId("sidebar")).toBeVisible();
    await page.keyboard.press("Control+k");
    await expect(page.getByTestId("search-palette")).toBeVisible();
    await escapeUntilGone(page, page.getByTestId("search-palette"));
    await page.keyboard.press("Control+k");
    await page.getByTestId("search-close").click();
    await expect(page.getByTestId("search-palette")).toHaveCount(0);
  });

  test("the footer stays inside the window while the rows scroll", async ({ page }) => {
    const width = page.viewportSize()!.width;
    await page.setViewportSize({ width, height: 330 });
    await page.goto(`${LIST}#/talk`);
    const foot = page.getByTestId("sidebar-foot");
    await expect(foot.getByTestId("person")).toBeVisible();
    await expect(foot.getByTestId("nav-desk")).toBeVisible();
    await expect(foot.getByTestId("nav-settings")).toBeVisible();
    const rows = page.locator(".sidebar-scroll");
    const reach = await rows.evaluate((element) => ({ scroll: element.scrollHeight, client: element.clientHeight }));
    expect(reach.scroll, "the rows are longer than their room").toBeGreaterThan(reach.client);
    const before = (await foot.boundingBox())!;
    expect(before.y + before.height).toBeLessThanOrEqual(330);
    await rows.evaluate((element) => (element.scrollTop = element.scrollHeight));
    expect(await rows.evaluate((element) => element.scrollTop)).toBeGreaterThan(0);
    expect(await foot.boundingBox()).toEqual(before);
    await expect(page.getByTestId("nav-talk-1")).toBeInViewport();
  });
});

test.describe("the first screen", () => {
  test("a phone opens on the list, with no chat drawn", async ({ page }, info) => {
    test.skip(!onPhone(info), "phone only");
    await page.goto(LIST);
    await expect(page.getByTestId("sidebar")).toBeVisible();
    await expect(page.getByTestId("nav-talk-0")).toBeVisible();
    await expect(page.getByTestId("agent-talk")).toHaveCount(0);
    await expect(page.getByTestId("chat-back")).toHaveCount(0);
  });

  test("a wide window opens on the list and the chat of the agent set as lina_agent", async ({ page }, info) => {
    test.skip(onPhone(info), "wide only");
    await page.goto(LIST);
    await expect(page.getByTestId("sidebar")).toBeVisible();
    await expect(chat(page)).toBeVisible();
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Pesk");
    await expect(page.getByTestId("nav-talk-0").locator("a")).toHaveAttribute("aria-current", "page");
    await expect(side(page)).toHaveCount(0);
  });

  test("the chat-back control returns a phone to the list", async ({ page }, info) => {
    test.skip(!onPhone(info), "phone only");
    await page.goto(LIST);
    await page.getByTestId("nav-talk-0").getByRole("link").click();
    await expect(chat(page)).toBeVisible();
    await page.getByTestId("chat-back").click();
    await expect(page.getByTestId("nav-talk-0")).toBeVisible();
    await expect(chat(page)).toHaveCount(0);
  });
});

test("the write field holds no model control", async ({ page }) => {
  await page.goto(CHAT);
  const field = chat(page).getByRole("textbox", { name: "메시지" });
  await expect(field).toBeVisible();
  const form = chat(page).locator(".agent-talk-form");
  await expect(form.locator("select, [role=combobox], [aria-haspopup=listbox], [aria-haspopup=menu]")).toHaveCount(0);
  const words = await form.innerText();
  expect(words).not.toMatch(/model|모델/i);
  // The only controls beside the field are the send button (and the stop button while a turn goes).
  const buttons = await form.locator("button:not([data-testid=doing-line])").evaluateAll((all) => all.map((each) => each.getAttribute("aria-label") ?? each.textContent?.trim()));
  expect(buttons.every((name) => name === "보내기" || name === "멈추기" || name === "중단"), JSON.stringify(buttons)).toBe(true);
});

test.describe("the sidebar's stack", () => {
  test("the panel button opens the agent's page, with one close control and no back control", async ({ page }) => {
    await page.goto(CHAT);
    await expect(page.getByTestId("talk-panel")).toHaveAttribute("aria-pressed", "false");
    await page.getByTestId("talk-panel").click();
    await expect(page.getByTestId("talk-panel")).toHaveAttribute("aria-pressed", "true");
    await expect(side(page).getByTestId("side-agent")).toBeVisible();
    await expect(side(page).getByTestId("side-agent").locator(".mark")).toHaveCount(1);
    await expect(side(page).getByTestId("side-agent").getByRole("heading", { name: "Pesk" })).toBeVisible();
    await expect(side(page).getByTestId("side-back")).toHaveCount(0);
    await expect(side(page).getByTestId("side-close")).toHaveCount(1);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/me$/);
  });

  test("a card opens its item with back and close, back returns to the agent's page, and closing clears the stack", async ({ page }) => {
    await page.goto(CHAT);
    await goalCard(page, "G7").getByRole("button", { name: "가족 사진첩 정리" }).click();
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G7$/);
    await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    await expect(side(page)).toContainText("가족 사진첩 정리");
    await expect(side(page).getByTestId("side-back")).toHaveCount(1);
    await expect(side(page).getByTestId("side-close")).toHaveCount(1);
    await side(page).getByTestId("side-back").click();
    await expect(side(page).getByTestId("side-agent")).toBeVisible();
    await expect(side(page).getByTestId("side-back")).toHaveCount(0);
    // The item again, then close: the panel button reopens on the agent's page, not on the item.
    await goalCard(page, "G7").getByRole("button", { name: "가족 사진첩 정리" }).click();
    await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    await side(page).getByTestId("side-close").click();
    await expect(side(page)).toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
    await page.getByTestId("talk-panel").click();
    await expect(side(page).getByTestId("side-agent")).toBeVisible();
    await expect(side(page).getByTestId("side-back")).toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/me$/);
  });

  test("from the activity a goal row stacks on top and back returns to the activity", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("doing-line").click();
    await expect(side(page).getByTestId("side-title")).toHaveText("활동");
    await expect(side(page).getByTestId("side-activity")).toBeVisible();
    await side(page).getByTestId("side-goal").first().getByRole("button").click();
    await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    await expect(side(page).getByTestId("side-back")).toHaveCount(1);
    await side(page).getByTestId("side-back").click();
    await expect(side(page).getByTestId("side-title")).toHaveText("활동");
    await expect(side(page).getByTestId("side-activity")).toBeVisible();
    await side(page).getByTestId("side-back").click();
    await expect(side(page).getByTestId("side-agent")).toBeVisible();
  });

  for (const [depth, open] of [
    ["the agent's page", async (page: Page) => page.getByTestId("talk-panel").click()],
    ["a card's item", async (page: Page) => goalCard(page, "G7").getByRole("button", { name: "가족 사진첩 정리" }).click()],
    [
      "a goal in the activity",
      async (page: Page) => {
        await page.getByTestId("doing-line").click();
        await side(page).getByTestId("side-goal").first().getByRole("button").click();
        await expect(side(page).getByTestId("side-back")).toHaveCount(1);
      },
    ],
  ] as const) {
    test(`the browser's back from ${depth} returns to the plain conversation in one step`, async ({ page }) => {
      await page.goto(CHAT);
      await expect(chat(page)).toBeVisible();
      await open(page);
      await expect(side(page)).toBeVisible();
      await page.goBack();
      await expect(side(page)).toHaveCount(0);
      await expect(page).toHaveURL(/#\/talk\/ag-1$/);
      await expect(chat(page)).toBeVisible();
    });
  }

  test("Escape closes the sidebar", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("talk-panel").click();
    await expect(side(page)).toBeVisible();
    await escapeUntilGone(page, side(page));
  });

  test("another agent has its own state, and on a wide window the first agent's open sidebar is still there on return", async ({ page }, info) => {
    const phone = onPhone(info);
    await page.goto(CHAT);
    await goalCard(page, "G7").getByRole("button", { name: "가족 사진첩 정리" }).click();
    await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    if (phone) await page.getByTestId("chat-back").click();
    await page.getByTestId("nav-talk-2").getByRole("link").click();
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Quenna");
    await expect(side(page)).toHaveCount(0);
    await page.getByTestId("talk-panel").click();
    await expect(side(page).getByTestId("side-agent")).toBeVisible();
    if (phone) await page.getByTestId("chat-back").click();
    await page.getByTestId("nav-talk-0").getByRole("link").click();
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Pesk");
    if (phone) {
      // A phone's list opens each chat plain.
      await expect(side(page)).toHaveCount(0);
    } else {
      await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G7$/);
      await expect(side(page).getByTestId("side-title")).toHaveText("목표");
    }
  });
});

test.describe("the chat never moves", () => {
  test("opening, switching and closing the sidebar keeps the message at the top edge where it was", async ({ page }, info) => {
    const phone = onPhone(info);
    await page.goto(CHAT);
    await expect(goalCard(page, "G9")).toBeVisible();
    const scroller = page.locator(scrollerSelector(phone));
    await scroller.evaluate((element) => (element.scrollTop = element.scrollHeight - element.clientHeight - 700));
    await settled(page);
    const start = await topEdge(page, phone);
    expect(start.scrollTop, "the chat is scrolled up from its end").toBeGreaterThan(0);
    const steps: [string, () => Promise<unknown>][] = [
      ["opened on the agent's page", () => page.getByTestId("talk-panel").click()],
      ["switched to the activity", async () => {
        await page.getByTestId("side-close").click();
        await expect(side(page)).toHaveCount(0);
        await page.getByTestId("doing-line").click();
        await expect(side(page).getByTestId("side-activity")).toBeVisible();
      }],
      ["switched to a goal", () => side(page).getByTestId("side-goal").first().getByRole("button").click()],
      ["went back", () => side(page).getByTestId("side-back").click()],
    ];
    for (const [name, act] of steps) {
      await act();
      await settled(page);
      await expect.poll(async () => { const now = await topEdge(page, phone); return { index: now.index, offset: now.offset }; }, { message: name }).toEqual({ index: start.index, offset: start.offset });
    }
    await side(page).getByTestId("side-close").click();
    await expect(side(page)).toHaveCount(0);
    await settled(page);
    await expect.poll(() => topEdge(page, phone), { message: "closed" }).toEqual(start);
  });

  test("at its end the last message stays above the status line with the sidebar closed and open", async ({ page }, info) => {
    const phone = onPhone(info);
    await page.goto(CHAT);
    await expect(goalCard(page, "G9")).toBeVisible();
    await page.locator(scrollerSelector(phone)).evaluate((element) => (element.scrollTop = element.scrollHeight));
    await settled(page);
    await expect.poll(() => clearanceAboveStatus(page), { message: "closed" }).toBeGreaterThanOrEqual(0);
    await page.getByTestId("talk-panel").click();
    await expect(side(page)).toBeVisible();
    await settled(page);
    // A phone's sheet is at half height here.
    if (phone) await expect(side(page)).toHaveAttribute("data-height", "half");
    await expect.poll(() => clearanceAboveStatus(page), { message: "open" }).toBeGreaterThanOrEqual(0);
    await side(page).getByTestId("side-close").click();
    await expect(side(page)).toHaveCount(0);
    await expect.poll(() => clearanceAboveStatus(page), { message: "closed again" }).toBeGreaterThanOrEqual(0);
  });
});

test.describe("the phone's sheet", () => {
  test.beforeEach(({}, info) => {
    test.skip(!onPhone(info), "phone only");
  });

  test("opens at half height over the lower part, the chat's head and thread above it", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("talk-panel").click();
    await expect(side(page)).toHaveAttribute("data-form", "sheet");
    await expect(side(page)).toHaveAttribute("data-height", "half");
    await settled(page);
    const height = page.viewportSize()!.height;
    const sheet = (await side(page).boundingBox())!;
    expect(sheet.height / height).toBeGreaterThan(0.4);
    expect(sheet.height / height).toBeLessThan(0.7);
    expect(Math.round(sheet.y + sheet.height)).toBe(height);
    const head = (await page.getByTestId("agent-talk-name").boundingBox())!;
    expect(head.y + head.height).toBeLessThan(sheet.y);
    const reply = (await chat(page).getByTestId("talk-group").first().boundingBox())!;
    // The thread is on screen above the sheet.
    const room = await page.evaluate(() => {
      const above = document.querySelector(".phone-main")!.getBoundingClientRect();
      return { top: above.top, bottom: above.bottom };
    });
    expect(room.top).toBeLessThan(sheet.y);
    expect(await chat(page).getByTestId("talk-group").evaluateAll((all, edge) => all.some((each) => each.getBoundingClientRect().bottom <= edge && each.getBoundingClientRect().height > 0), sheet.y)).toBe(true);
    expect(reply.width).toBeGreaterThan(0);
  });

  test("the grab drags it up to full height, down to half, and down again closes it", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("talk-panel").click();
    await settled(page);
    const drag = async (by: number) => {
      const grab = (await page.getByTestId("side-grab").boundingBox())!;
      const x = grab.x + grab.width / 2;
      const y = grab.y + grab.height / 2;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x, y + by / 2, { steps: 4 });
      await page.mouse.move(x, y + by, { steps: 4 });
      await page.mouse.up();
      await settled(page);
    };
    await drag(-300);
    await expect(side(page)).toHaveAttribute("data-height", "full");
    const full = (await side(page).boundingBox())!;
    expect(full.height / page.viewportSize()!.height).toBeGreaterThan(0.75);
    await drag(200);
    await expect(side(page)).toHaveAttribute("data-height", "half");
    await drag(300);
    await expect(side(page)).toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
  });

  test("the chat-back control returns to the list from an open sheet", async ({ page }) => {
    await page.goto(`${SCENE}#/talk`);
    await page.getByTestId("nav-talk-0").getByRole("link").click();
    await page.getByTestId("talk-panel").click();
    await expect(side(page)).toBeVisible();
    await page.getByTestId("chat-back").click();
    await expect(page.getByTestId("nav-talk-0")).toBeVisible();
    await expect(chat(page)).toHaveCount(0);
    await expect(side(page)).toHaveCount(0);
  });
});

test.describe("the status line and a report", () => {
  test("the status line opens the activity", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("doing-line").click();
    await expect(side(page).getByTestId("side-title")).toHaveText("활동");
    await expect(side(page).getByTestId("side-activity")).toBeVisible();
    await expect(side(page).getByTestId("side-goal")).not.toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/activity$/);
  });

  test("a report card opens the report in the same sidebar", async ({ page }, info) => {
    await page.goto(CHAT);
    await chat(page).getByTestId("report-card").first().click();
    await expect(page).toHaveURL(/#\/talk\/ag-1\/reports\//);
    await expect(side(page)).toHaveAttribute("data-form", onPhone(info) ? "sheet" : "aside");
    await expect(side(page).getByTestId("side-title")).toHaveText("보고서");
    await expect(side(page).getByRole("heading", { level: 1 })).toBeVisible();
    await expect(chat(page)).toBeVisible();
  });
});

test("a window too narrow for the chat and the sidebar shows the sheet form", async ({ page }, info) => {
  test.skip(onPhone(info), "wide only");
  await page.goto(CHAT);
  await page.getByTestId("talk-panel").click();
  await expect(side(page)).toHaveAttribute("data-form", "aside");
  await page.setViewportSize({ width: 900, height: 800 });
  await expect(side(page)).toHaveAttribute("data-form", "sheet");
  await expect(chat(page)).toBeVisible();
  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(side(page)).toHaveAttribute("data-form", "aside");
});

test.describe("screen text", () => {
  /** The words the app gives its new surfaces: labels and a kind word, and the face letters and wordmark. */
  const LABELS = new Set(["할 일", "에이전트", "검색", "활동", "닫기", "목표", "보고서", "데스크", "설정", "LINA"]);
  const STATE = /^(진행 중|예정|대기|결정 필요|결정 대기|문제 생김|중단됨|완료)( · .+)?$/;

  /** What the scene itself says: every string in its rows and agents, the person's name and the two last messages. */
  async function sceneWords(page: Page): Promise<Set<string>> {
    const words = await page.evaluate(() => {
      const scene = (window as unknown as { __linaScene: { rows: unknown[]; agents: unknown } }).__linaScene;
      const strings = (value: unknown): string[] => (typeof value === "string" ? [value] : value && typeof value === "object" ? Object.values(value).flatMap(strings) : []);
      return [...strings(scene.rows), ...strings(scene.agents)];
    });
    return new Set([...words, "도윤", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "금요일까지 정리해서 올릴게요."]);
  }

  /** Each line is a label, a datum of the scene, a face's letter, a count or a goal's state word and time; anything else is a sentence the surface added. */
  const sentences = (words: readonly string[], data: ReadonlySet<string>) => words.filter((line) => !LABELS.has(line) && !data.has(line) && !STATE.test(line) && !/^(\p{L}|\d+)$/u.test(line));

  test("the list, the search, the chat's head and the sidebar's agent page and activity add no sentence", async ({ page }, info) => {
    const phone = onPhone(info);
    const seen: Record<string, string[]> = {};
    await page.goto(`${LIST}#/talk`);
    seen.list = await lines(page.getByTestId("sidebar"));
    await page.getByTestId("chat-search").click();
    seen.search = await lines(page.getByTestId("search-palette"));
    await escapeUntilGone(page, page.getByTestId("search-palette"));
    await page.goto(CHAT);
    await expect(chat(page)).toBeVisible();
    const data = await sceneWords(page);
    seen.head = await lines(page.locator(phone ? ".navbar" : ".toolbar"));
    await page.getByTestId("talk-panel").click();
    seen.agent = await lines(side(page));
    await page.getByTestId("side-close").click();
    await page.getByTestId("doing-line").click();
    await expect(side(page).getByTestId("side-activity")).toBeVisible();
    seen.activity = await lines(side(page));
    await side(page).getByTestId("side-goal").first().getByRole("button").click();
    seen.item = await lines(side(page).getByTestId("side-head"));
    for (const [surface, words] of Object.entries(seen)) expect(sentences(words, data), surface).toEqual([]);
    console.log(`screen text at ${phone ? 390 : 1280}: ${JSON.stringify(seen)}`);
    await info.attach("screen-text.json", { body: JSON.stringify(seen, null, 2), contentType: "application/json" });
  });
});
