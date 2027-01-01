import { expect, test, type Locator, type Page } from "@playwright/test";
import { agentTalkPath, FINAL_LIMIT, ITEMS_PATH, routePath, type RouteName } from "../../client/src/api/client";
import { SyntheticSource } from "../src/data/synthetic-source";
import { APP, escapeUntilGone, expectCounts, expectTexts, expectVisible, findClippedText, gotoSynthetic, phoneViewport, serveCore, settledAnimations, visibleLines } from "./helpers";
import { LONG_TALK_TURNS, longTalk } from "./long-talk";

const SCENE = `${APP}&chats=demo&cards=demo&reports=demo`;
const CHAT = `${SCENE}#/talk/ag-1`;
const LIST = `${APP}&chats=demo`;

const byId = (page: Page, id: string) => page.getByTestId(id);
const side = (page: Page) => byId(page, "side-panel");
const chat = (page: Page) => byId(page, "agent-talk");
const goalCard = (page: Page, id: string) => page.locator(`[data-testid=item-card][data-item="${id}"]`);
const agentRow = (page: Page, index: number) => byId(page, `goal-talk-${index}`);
const navLink = (page: Page, index: number) => agentRow(page, index).getByRole("link");
const openG7 = (page: Page) => goalCard(page, "G7").getByRole("button", { name: "가족 사진첩 정리", exact: true }).click();
const scrollerSel = (phone: boolean) => (phone ? ".phone-main" : ".agent-talk-turns");
const sideId = (page: Page, id: string) => side(page).getByTestId(id);
const openList = (page: Page) => page.goto(`${LIST}#/talk`);

const topEdge = (page: Page, phone: boolean) =>
  page.evaluate((sel) => { const s = document.querySelector(sel)!; const top = s.getBoundingClientRect().top; const items = [...document.querySelectorAll("ol.talk > li")]; const index = items.findIndex((item) => item.getBoundingClientRect().bottom > top + 1); return { scrollTop: Math.round(s.scrollTop), index, offset: items[index]!.getBoundingClientRect().top - top }; }, scrollerSel(phone));
// The thread's lines sit on fractions of a pixel and its scroller on whole ones: beside an open sidebar the top message is
// held when it is the same message less than a pixel from where it was, and after the close it is back to the fraction.
// Rounded offsets pass or fail by where the fraction falls.
const kept = (now: { index: number; offset: number }, start: { offset: number }) => ({ index: now.index, held: Math.abs(now.offset - start.offset) < 1 });

const clearanceAboveStatus = (page: Page) =>
  page.evaluate(() => Math.round((document.querySelector("[data-testid=doing-line]") ?? document.querySelector("[data-testid=agent-talk] textarea"))!.getBoundingClientRect().top - [...document.querySelectorAll("ol.talk > li")].at(-1)!.getBoundingClientRect().bottom));

test.describe("the chat list", () => {
  test("rows in order: tasks, conversations by newest message, environment and owner", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    await expect(page.locator(".goal-agent-name")).toHaveText(["Pesk", "Quenna", "Mirel"]);
    expect(await page.locator(".destinations button").evaluateAll(buttons => buttons.map(b => b.getAttribute("data-testid")))).toEqual(phoneViewport(page) ? ["nav-home", "nav-todos", "nav-desk", "nav-feed", "nav-settings"] : ["nav-home", "nav-feed", "nav-desk", "chat-search", "nav-preferences", "nav-settings"]);
    await expect(page.getByTestId("home-todos").locator("small")).toHaveText(/^\d+$/);
    await expect(byId(page, "nav-feed").locator("small")).toHaveCount(0);
    for (const [i, name] of [[0, "Pesk"], [2, "Quenna"], [1, "Mirel"]] as const) expect(await navLink(page, i).getAttribute("aria-label")).toBe(`${name} 대화`);
  });

  test("the selected agent's name takes the row's ink, and the fold and unpressed everyone buttons the label colour", async ({ page }) => {
    for (const colorScheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme });
      await page.goto(`${LIST}#/talk${phoneViewport(page) ? "" : "/ag-1"}`);
      const token = (name: string) => page.evaluate((each) => { const probe = document.body.appendChild(document.createElement("i")); probe.style.color = `var(${each})`; const colour = getComputedStyle(probe).color; probe.remove(); return colour; }, name);
      if (!phoneViewport(page)) {
        await expect(navLink(page, 0).locator(".goal-agent-name")).toHaveCSS("color", await token("--flat-ink"));
        await expect(byId(page, "toggle-goals")).toHaveCSS("color", await token("--label"));
      }
      await page.getByRole("button", { name: "Pesk 목표만 보기" }).click();
      await expect(page.locator(".goal-everyone")).toHaveCSS("color", await token("--label"));
    }
  });

  for (const way of ["forward", "notification"] as const) test(`Settings reached by ${way} stands without the home list and as the one current rail item`, async ({ page }) => {
    test.skip(phoneViewport(page), "wide layout only");
    await page.goto(CHAT);
    const list = page.locator(".split > .goal-list"), menu = page.locator(".settings-side");
    await expect(list).toBeVisible();
    if (way === "forward") {
      await byId(page, "nav-preferences").click();
      await expect(menu).toBeVisible();
      await page.goBack();
      await expect(list).toBeVisible();
      await page.goForward();
    } else await page.evaluate(() => navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "lina-open", hash: "#/settings" } })));
    await expect(page).toHaveURL(/#\/settings$/);
    await expect(menu).toBeVisible();
    await expect(list).toHaveCount(0);
    await expect(byId(page, "sidebar").locator("[aria-current=page]")).toHaveCount(1);
    await expect(byId(page, "nav-preferences")).toHaveAttribute("aria-current", "page");
  });

  test("the current conversation or rail item has a flat tint in its own ink, with no box and no ring", async ({ page }) => {
    test.skip(phoneViewport(page), "wide rail only");
    for (const [hash, row] of [["#/talk/ag-1", "goal-talk-0"], ["#/todos", "nav-home"], ["#/settings", "nav-preferences"], ["#/me", "nav-settings"]] as const) {
      await page.goto(`${APP}${hash}`);
      const link = row.startsWith("goal-") ? byId(page, row).getByRole("link") : byId(page, row);
      await expect(link).toHaveAttribute("aria-current", "page");
      await settledAnimations(page);
      const look = await link.evaluate((el) => {
        const token = (name: string) => { const probe = document.body.appendChild(document.createElement("i")); probe.style.color = `var(${name})`; const colour = getComputedStyle(probe).color; probe.remove(); return colour; };
        const probe = document.body.appendChild(document.createElement("i")); probe.style.boxShadow = "var(--shadow-face)"; const face = getComputedStyle(probe).boxShadow; probe.remove();
        // An agent's tint covers its whole row, the fold arrow included.
        const own = getComputedStyle(el), tinted = getComputedStyle(el.closest(".goal-agent") ?? el);
        return { tint: tinted.backgroundColor === token("--flat-select"), ink: own.color === token("--flat-ink"), box: [own.boxShadow, own.borderTopStyle, own.outlineStyle], edge: face !== "none", faces: [...el.querySelectorAll(".mark")].map((mark) => getComputedStyle(mark).boxShadow === face) };
      });
      expect(look, hash).toEqual({ tint: true, ink: true, box: ["none", "none", "none"], edge: true, faces: look.faces.map(() => true) });
    }
  });

  test("each agent row has a face, a name and its last message in at most two lines", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    for (const [index, name, preview] of [[0, "Pesk", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."], [2, "Quenna", "금요일까지 정리해서 올릴게요."]] as const) {
      const one = agentRow(page, index), last = one.getByTestId("talk-preview");
      await expectCounts([[one.locator(".mark"), 1]]);
      await expectTexts([[one.locator(".goal-agent-name"), name], [last, preview]]);
      await expect(last).toHaveCSS("font-size", phoneViewport(page) ? "14px" : "13px");
      const look = await last.evaluate((el) => ({ tall: el.getBoundingClientRect().height, line: parseFloat(getComputedStyle(el).lineHeight), right: el.getBoundingClientRect().right }));
      expect(look.tall).toBeLessThanOrEqual(look.line * 2);
      expect(look.right).toBeLessThanOrEqual((await one.boundingBox())!.x + (await one.boundingBox())!.width);
      expect(await findClippedText(one)).toEqual([]);
    }
    await expectCounts([[agentRow(page, 1).locator(".mark"), 1], [agentRow(page, 1).getByTestId("talk-preview"), 0]]);
  });

  test("a mark shows on an agent with a running goal", async ({ page }) => {
    await page.goto(`${LIST}#/talk`);
    await expectCounts([[agentRow(page, 0).getByTestId("talk-running"), 1], [agentRow(page, 1).getByTestId("talk-running"), 1], [agentRow(page, 2).getByTestId("talk-running"), 0]]);
  });

  test("the dot is on a chat this device has not shown, gone after opening it and still gone after a reload", async ({ page }) => {
    const phone = phoneViewport(page);
    await page.goto(LIST);
    const dotted = () => page.locator(".goal-agent, [data-testid^=nav-talk-]").evaluateAll(rows => rows.filter(r => r.querySelector("[data-testid=talk-unseen]")).map(r => r.querySelector(".goal-agent-name")!.textContent));
    await expect.poll(dotted).toEqual(phone ? ["Pesk", "Quenna"] : ["Quenna"]);
    await navLink(page, 2).click();
    await expect(byId(page, "agent-talk-name")).toHaveText("Quenna");
    if (phone) await byId(page, "chat-back").click();
    await expect.poll(dotted).toEqual(phone ? ["Pesk"] : []);
    await page.reload();
    await expect(byId(page, "freshness-line")).toHaveText("");
    if (phone && (await byId(page, "chat-back").count())) await byId(page, "chat-back").click();
    await expectVisible(agentRow(page, 0));
    await expect.poll(dotted).toEqual(phone ? ["Pesk"] : []);
  });

  test("the search opens by its field, filters as typed, opens a goal in its agent's sidebar and closes with Escape", async ({ page }) => {
    await openList(page);
    await byId(page, "chat-search").click();
    const [palette, field] = [byId(page, "search-palette"), byId(page, "search-palette").getByRole("textbox", { name: "검색" })];
    await expectVisible(palette);
    await expect(field).toBeFocused();
    expect(await palette.getByTestId("search-row").count()).toBeGreaterThan(3);
    await field.pressSequentially("릴리");
    for (const [term, kind, match] of [[null, "goal", "릴리스 노트 정리"], ["Pes", "agent", "Pesk"], ["릴리", "goal", "릴리스 노트 정리"]] as const) {
      if (term) await field.fill(term);
      const rows = palette.getByTestId("search-row");
      await expectCounts([[rows, kind === "agent" ? 1 : 5]]);
      await expect(palette.locator(`[data-testid=search-row][data-kind=${kind}]`)).toContainText(match);
      if (kind === "goal") {
        await expect(rows).toHaveText([/릴리스 노트 정리/, /릴리스 변경 목록 정리/, /초안을 남김/, /변경마다 한 줄 요약이 빠짐/, /배포를 금요일 오후에 할지 결정 필요/]);
      }
    }
    await palette.locator("[data-testid=search-row][data-kind=goal]").click();
    await expectCounts([[palette, 0]]);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G1$/);
    await expectTexts([[sideId(page, "side-title"), "목표"]]);
    await expect(side(page)).toContainText("릴리스 노트 정리");
    if (phoneViewport(page)) return;
    await byId(page, "chat-search").click();
    await expectVisible(palette);
    await escapeUntilGone(page, palette);
    await expectVisible(side(page));
  });

  test("a to-do the search finds opens the to-do list with its keeper's chat at the to-do's card", async ({ page }) => {
    await page.goto(`${SCENE}#/talk`);
    await byId(page, "chat-search").click();
    const palette = byId(page, "search-palette");
    await palette.getByRole("textbox", { name: "검색" }).fill("세탁소");
    await expectCounts([[palette.getByTestId("search-row"), 1]]);
    await palette.locator("[data-testid=search-row][data-kind=todo]").click();
    await expectCounts([[palette, 0]]);
    await expect(page).toHaveURL(/#\/todos/);
    await expect(phoneViewport(page) ? byId(page, "agent-talk-name") : byId(page, "todo-panel").getByTestId("panel-name")).toHaveText("Pesk");
    await expectVisible(chat(page));
    await expect(goalCard(page, "c-todo")).toBeInViewport();
  });

  test("Control+K opens the search, Escape and its close button close it", async ({ page }) => {
    await openList(page);
    await expectVisible(byId(page, "sidebar"));
    for (const close of [() => escapeUntilGone(page, byId(page, "search-palette")), () => byId(page, "search-close").click()]) {
      await page.keyboard.press("Control+k");
      await expectVisible(byId(page, "search-palette"));
      await close();
      await expectCounts([[byId(page, "search-palette"), 0]]);
    }
  });

  test("the footer stays inside the window while the rows scroll", async ({ page }) => {
    await page.setViewportSize({ width: page.viewportSize()!.width, height: 330 });
    await openList(page);
    const [foot, rows] = [byId(page, "sidebar"), page.locator(phoneViewport(page) ? ".phone-main" : ".goals-body")];
    await expectVisible(foot.getByTestId("nav-home"), byId(page, "nav-desk"), foot.getByTestId("nav-feed"), foot.getByTestId("nav-settings"));
    const reach = await rows.evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight }));
    expect(reach.scroll, "the rows are longer than their room").toBeGreaterThan(reach.client);
    const before = (await foot.boundingBox())!;
    expect(before.y + before.height).toBeLessThanOrEqual(330);
    await rows.evaluate(
      (el) =>
        new Promise<void>((done) => {
          el.addEventListener("scroll", () => requestAnimationFrame(() => requestAnimationFrame(() => done())), { once: true });
          el.scrollTop = el.scrollHeight;
        }),
    );
    expect(await rows.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    // The phone bar shrinks on scroll by design; compare once its animations settle.
    await foot.evaluate((el) => Promise.all(el.getAnimations({ subtree: true }).map((a) => a.finished)));
    const after = (await foot.boundingBox())!;
    expect(after.y + after.height, "the footer's bottom edge stays put").toBeCloseTo(before.y + before.height, 0);
    expect(after.y).toBeGreaterThanOrEqual(0);
    await expect(phoneViewport(page) ? agentRow(page, 1) : rows.locator(".goal-row").last()).toBeInViewport();
  });
});

test.describe("the first screen", () => {
  test("a phone opens on the list, with no chat drawn", async ({ page }) => {
    test.skip(!phoneViewport(page), "phone only");
    await page.goto(LIST);
    await expectVisible(page.getByTestId("sidebar"), page.getByTestId("goal-talk-0"));
    await expectCounts([[chat(page), 0], [page.getByTestId("chat-back"), 0]]);
  });

  test("a wide window opens on the list and the chat of the agent set as lina_agent", async ({ page }) => {
    test.skip(phoneViewport(page), "wide only");
    await page.goto(LIST);
    await expectVisible(page.getByTestId("sidebar"), chat(page));
    await expect(page.getByTestId("agent-talk-name")).toHaveText("Pesk");
    await expect(navLink(page, 0)).toHaveAttribute("aria-current", "page");
    await expectCounts([[side(page), 0]]);
  });

  test("the chat-back control returns a phone to the list", async ({ page }) => {
    test.skip(!phoneViewport(page), "phone only");
    await page.goto(LIST);
    await navLink(page, 0).click();
    await expectVisible(chat(page));
    await page.getByTestId("chat-back").click();
    await expectVisible(page.getByTestId("goal-talk-0"));
    await expectCounts([[chat(page), 0]]);
  });
});

test("the write field holds no model control", async ({ page }) => {
  await page.goto(CHAT);
  await expectVisible(chat(page).getByRole("textbox", { name: "메시지" }));
  const form = chat(page).locator(".agent-talk-form");
  await expectCounts([[form.locator("select, [role=combobox], [aria-haspopup=listbox], [aria-haspopup=menu]"), 0]]);
  expect(await form.innerText()).not.toMatch(/model|모델/i);
  const buttons = await form.locator("button:not([data-testid=doing-line])").evaluateAll((all) => all.map((e) => e.getAttribute("aria-label") ?? e.textContent?.trim()));
  expect(buttons).toContain("저장한 글 인용");
  expect(buttons).toContain("목표 지정");
  expect(buttons.every((name) => name === "보내기" || name === "멈추기" || name === "중단" || name === "파일 추가" || name === "저장한 글 인용" || name === "목표 지정"), JSON.stringify(buttons)).toBe(true);
});

test.describe("the sidebar's stack", () => {
  test("the panel button opens the agent's page, with one close control and no back control", async ({ page }) => {
    await page.goto(CHAT);
    await expect(byId(page, "talk-panel")).toHaveAttribute("aria-pressed", "false");
    await byId(page, "talk-panel").click();
    await expect(byId(page, "talk-panel")).toHaveAttribute("aria-pressed", "true");
    await expectVisible(sideId(page, "side-agent"), sideId(page, "side-agent").getByRole("heading", { name: "Pesk" }));
    await expectCounts([[sideId(page, "side-agent").locator(".mark"), 1], [sideId(page, "side-back"), 0], [sideId(page, "side-close"), 1]]);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/me$/);
  });

  const atAgent = async (page: Page) => { await expectVisible(sideId(page, "side-agent")); await expectCounts([[sideId(page, "side-back"), 0]]); };

  test("a card opens its item with back and close, back returns to the agent's page, and closing clears the stack", async ({ page }) => {
    await page.goto(CHAT);
    await openG7(page);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G7$/);
    await expectTexts([[sideId(page, "side-title"), "목표"]]);
    await expect(side(page)).toContainText("가족 사진첩 정리");
    await expectCounts([[sideId(page, "side-back"), 1], [sideId(page, "side-close"), 1]]);
    await sideId(page, "side-back").click();
    await atAgent(page);
    if (phoneViewport(page)) await sideId(page, "side-close").click();
    await openG7(page);
    await expectTexts([[sideId(page, "side-title"), "목표"]]);
    await sideId(page, "side-close").click();
    await expectCounts([[side(page), 0]]);
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
    await byId(page, "talk-panel").click();
    await atAgent(page);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/me$/);
  });

  test("from the activity a goal row stacks on top and back returns to the activity", async ({ page }) => {
    const atActivity = async () => { await expectTexts([[sideId(page, "side-title"), "활동"]]); await expectVisible(sideId(page, "side-activity")); };
    await page.goto(CHAT);
    await byId(page, "doing-line").click();
    await atActivity();
    await sideId(page, "side-goal").first().getByRole("button").click();
    await expectTexts([[sideId(page, "side-title"), "목표"]]);
    await expectCounts([[sideId(page, "side-back"), 1]]);
    await sideId(page, "side-back").click();
    await atActivity();
    await sideId(page, "side-back").click();
    await expectVisible(sideId(page, "side-agent"));
  });

  for (const [depth, open] of [["the agent's page", (p: Page) => byId(p, "talk-panel").click()], ["a card's item", openG7], ["a goal in the activity", async (p: Page) => { await byId(p, "doing-line").click(); await sideId(p, "side-goal").first().getByRole("button").click(); await expectCounts([[sideId(p, "side-back"), 1]]); }]] as const) {
    test(`the browser's back from ${depth} returns to the plain conversation in one step`, async ({ page }) => {
      await page.goto(CHAT); await expectVisible(chat(page)); await open(page); await expectVisible(side(page));
      await page.goBack(); await expectCounts([[side(page), 0]]); await expect(page).toHaveURL(/#\/talk\/ag-1$/); await expectVisible(chat(page));
    });
  }

  test("Escape closes the sidebar", async ({ page }) => { await page.goto(CHAT); await byId(page, "talk-panel").click(); await expectVisible(side(page)); await escapeUntilGone(page, side(page)); });

  test("another agent has its own state, and on a wide window the first agent's open sidebar is still there on return", async ({ page }) => {
    const phone = phoneViewport(page);
    await page.goto(CHAT);
    await openG7(page);
    await expect(sideId(page, "side-title")).toHaveText("목표");
    if (phone) { await sideId(page, "side-close").click(); await byId(page, "chat-back").click(); }
    await navLink(page, 2).click();
    await expect(byId(page, "agent-talk-name")).toHaveText("Quenna");
    await expectCounts([[side(page), 0]]);
    await byId(page, "talk-panel").click();
    await expectVisible(sideId(page, "side-agent"));
    if (phone) { await sideId(page, "side-close").click(); await byId(page, "chat-back").click(); }
    await navLink(page, 0).click();
    await expect(byId(page, "agent-talk-name")).toHaveText("Pesk");
    if (phone) await expectCounts([[side(page), 0]]);
    else { await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G7$/); await expect(sideId(page, "side-title")).toHaveText("목표"); }
  });
});

test.describe("the chat never moves", () => {
  test("opening, switching and closing the sidebar keeps the message at the top edge where it was", async ({ page }) => {
    const phone = phoneViewport(page);
    await page.goto(CHAT);
    await expectVisible(goalCard(page, "G9"));
    await page.locator(scrollerSel(phone)).evaluate((el) => (el.scrollTop = el.scrollHeight - el.clientHeight - 700));
    await settledAnimations(page);
    const start = await topEdge(page, phone);
    expect(start.scrollTop, "the chat is scrolled up from its end").toBeGreaterThan(0);
    const steps: [string, () => Promise<unknown>][] = [
      ["opened on the agent's page", () => page.getByTestId("talk-panel").click()],
      ["switched to the activity", async () => { await page.getByTestId("side-close").click(); await expectCounts([[side(page), 0]]); await settledAnimations(page); await page.getByTestId("doing-line").click(); await expectVisible(side(page).getByTestId("side-activity")); }],
      ["switched to a goal", () => side(page).getByTestId("side-goal").first().getByRole("button").click()],
      ["went back", () => side(page).getByTestId("side-back").click()],
    ];
    for (const [name, act] of steps) { await act(); await settledAnimations(page); await expect.poll(async () => kept(await topEdge(page, phone), start), { message: name }).toEqual({ index: start.index, held: true }); }
    await side(page).getByTestId("side-close").click();
    await expectCounts([[side(page), 0]]);
    await settledAnimations(page);
    await expect.poll(() => topEdge(page, phone), { message: "closed" }).toEqual(start);
  });

  test("at its end the last message stays above the status line with the sidebar closed and open", async ({ page }) => {
    const phone = phoneViewport(page);
    const check = (m: string) => expect.poll(() => clearanceAboveStatus(page), { message: m }).toBeGreaterThanOrEqual(0);
    await page.goto(CHAT);
    await expectVisible(goalCard(page, "G9"));
    await page.locator(scrollerSel(phone)).evaluate((el) => (el.scrollTop = el.scrollHeight));
    await settledAnimations(page);
    await check("closed");
    await byId(page, "talk-panel").click();
    await expectVisible(side(page));
    await settledAnimations(page);
    if (phone) await expect(side(page)).toHaveAttribute("data-frame", "page");
    await check("open");
    await sideId(page, "side-close").click();
    await expectCounts([[side(page), 0]]);
    await check("closed again");
  });
});

test.describe("the phone sidebar page", () => {
  test.beforeEach(({ page }) => { test.skip(!phoneViewport(page), "phone only"); });

  test("covers the whole chat and leaves its controls inert", async ({ page }) => {
    await page.goto(CHAT);
    await byId(page, "talk-panel").click();
    await expect(side(page)).toHaveAttribute("data-form", "page");
    await settledAnimations(page);
    expect(await side(page).boundingBox()).toEqual({ x: 0, y: 0, ...page.viewportSize() });
    await expect(page.locator(".phone-main")).toHaveAttribute("inert", "");
    await expectCounts([[byId(page, "side-grab"), 0], [byId(page, "side-expand"), 0], [page.getByRole("dialog"), 0]]);
  });

  test("the OS owns Back and a synthetic drag never double pops", async ({ page }) => {
    await page.addInitScript(() => Object.defineProperty(navigator, "standalone", { value: true }));
    await page.goto(CHAT);
    await openG7(page);
    await expectVisible(sideId(page, "side-back"));
    await settledAnimations(page);
    await page.evaluate(() => {
      for (const [type, x] of [["touchstart", 12], ["touchmove", 225], ["touchend", 225]] as const) {
        const point = { clientX: x, clientY: 80 };
        const event = new Event(type, { bubbles: true, cancelable: true });
        Object.assign(event, { touches: type === "touchend" ? [] : [point], changedTouches: [point] });
        document.dispatchEvent(event);
      }
    });
    await expect(side(page)).toBeVisible();
    await page.goBack();
    await expectCounts([[side(page), 0]]);
    await expect(page).toHaveURL(/#\/talk\/ag-1$/);
    await expectVisible(chat(page));
  });

  test("close returns to the conversation, then its Back returns to the list", async ({ page }) => {
    await page.goto(`${SCENE}#/`);
    await navLink(page, 0).click();
    await page.getByTestId("talk-panel").click();
    await expectVisible(side(page));
    await sideId(page, "side-close").click();
    await expectVisible(chat(page));
    await page.getByTestId("chat-back").click();
    await expectVisible(navLink(page, 0));
    await expectCounts([[chat(page), 0], [side(page), 0]]);
  });
});

test.describe("the status line and a report", () => {
  test("the status line opens the activity", async ({ page }) => {
    await page.goto(CHAT);
    await page.getByTestId("doing-line").click();
    await expect(side(page).getByTestId("side-title")).toHaveText("활동");
    await expectVisible(side(page).getByTestId("side-activity"));
    await expect(side(page).getByTestId("side-goal")).not.toHaveCount(0);
    await expect(page).toHaveURL(/#\/talk\/ag-1\/activity$/);
  });

  test("a report card opens the report in the same sidebar", async ({ page }) => {
    await page.goto(CHAT);
    await chat(page).getByTestId("report-card").first().click();
    await expect(page).toHaveURL(/#\/talk\/ag-1\/reports\//);
    await expect(side(page)).toHaveAttribute("data-form", phoneViewport(page) ? "page" : "aside");
    await expect(side(page).getByTestId("side-title")).toHaveText("가상 릴리스 변경 정리 · 중간 보고");
    await expectVisible(side(page).getByTestId("report-lead"));
    if (phoneViewport(page)) await expect(chat(page)).toBeHidden(); else await expectVisible(chat(page));
  });
});

test("a window too narrow for the chat and the sidebar covers the chat with a page", async ({ page }) => {
  test.skip(phoneViewport(page), "wide only");
  await page.goto(CHAT);
  await page.getByTestId("talk-panel").click();
  await expect(side(page)).toHaveAttribute("data-form", "aside");
  await page.setViewportSize({ width: 1024, height: 800 });
  await expect(side(page)).toHaveAttribute("data-form", "aside");
  await expect(chat(page)).toBeVisible();
  // The goal list folds to its strip first, which leaves both their room down to the narrowest wide window.
  await page.setViewportSize({ width: 900, height: 800 });
  await expect(side(page)).toHaveAttribute("data-form", "aside");
  await expect(chat(page)).toBeVisible();
  await page.getByTestId("toggle-goals").click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await expect(side(page)).toHaveAttribute("data-form", "page");
  await expect(chat(page)).toBeHidden();
  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(side(page)).toHaveAttribute("data-form", "aside");
});

test("agent settings follow the shared radii on every corner", async ({ page }) => {
  await page.goto(CHAT);
  await byId(page, "talk-panel").click();
  const entry = side(page).getByRole("button", { name: "에이전트 설정", exact: true });
  await expect(entry).toBeVisible();
  const follows = async (token: string, controls: Locator, count: number) => {
    await expect(controls).toHaveCount(count);
    const radius = await page.evaluate((name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim(), token);
    expect(radius, token).toMatch(/^(?:[4-9]px|10px|50%)$/);
    for (const value of [radius === "6px" ? "4px" : "6px", radius]) {
      await page.evaluate(([name, r]) => document.documentElement.style.setProperty(name, r), [token, value]);
      for (const control of await controls.all()) await expect(control).toHaveCSS("border-radius", value);
    }
  };
  await follows("--r-block", entry, 1);
  await entry.click();
  const body = side(page).getByTestId("side-body");
  await follows("--r-block", body.locator("input:not([type=radio], [type=color]), select, button[type=submit]"), 5);
  await follows("--r-ctl", body.getByRole("button", { name: "대화로 바꾸기" }), 1);
  await follows("--r-round", body.locator("label:has([type=radio], [type=color])"), 7);
});

test("screen text: the list, the search, the chat's head and the sidebar's agent page and activity add no sentence", async ({ page }, info) => {
  const LABELS = new Set(["홈", "피드", "나", "할 일", "대화", "내 환경", "검색", "활동", "닫기", "목표", "보고서", "데스크", "노드", "설정", "에이전트 설정", "LINA"]);
  const STATE = /^(진행 중|예정|대기|결정 필요|결정 대기|문제 생김|중단됨|완료)( · .+)?$/;
  const phone = phoneViewport(page);
  await openList(page);
  const list = await visibleLines(byId(page, "sidebar"));
  await byId(page, "chat-search").click();
  const search = await visibleLines(byId(page, "search-palette"));
  await escapeUntilGone(page, byId(page, "search-palette"));
  await page.goto(CHAT);
  await expectVisible(chat(page));
  const { raw, now } = await page.evaluate(() => {
    const scene = (window as unknown as { __linaScene: { rows: unknown[]; agents: unknown; now: number } }).__linaScene;
    const strings = (value: unknown): string[] => typeof value === "string" ? [value] : value && typeof value === "object" ? Object.values(value).flatMap(strings) : [];
    return { raw: [...strings(scene.rows), ...strings(scene.agents)], now: scene.now };
  });
  const result = await new SyntheticSource({ now }).read("automations", "ag-1");
  if (result.kind !== "data") throw new Error("Missing synthetic routines");
  const [routine, monitor, crossed] = result.data.automations;
  const stamps = await page.evaluate((times) => times.map((at) => {
    const date = new Date(at * 1000);
    return `${date.getMonth() + 1}월 ${date.getDate()}일 ${date.toTimeString().slice(0, 5)}`;
  }), [Math.min(...[routine, monitor].flatMap((each) => each.next_run ?? [])), routine.fires[0].at, monitor.fires[0].at, crossed.fires[0].at]);
  const next = await page.evaluate((at) => {
    const date = new Date(at * 1000);
    return `${date.getMonth() + 1}월 ${date.getDate()}일 (${"일월화수목금토"[date.getDay()]}) ${date.toTimeString().slice(0, 5)}`;
  }, routine.next_run!);
  const surfaceLabels: Readonly<Record<string, readonly string[]>> = {
    search: ["에이전트", ...new SyntheticSource({ now }).scene.agents.agents.map((each) => `목표 · ${each.name}`)],
    agent: ["메시지", "취향", "짧은 목록을 좋아해요.", "기록과 설정", "반복 작업", `사용 중 2 · 다음 실행 ${stamps[0]}`, "실험 노트", "3개 · 진행 중 1", "이름 · 얼굴 색 · 생각 깊이 · 시간대"],
    activity: ["Pesk의 활동", "이번 주", "전체", "이번 주 기록", "Pesk 목표를 진행 중"],
    routines: ["반복 작업", `사용 중 2 · 다음 실행 ${stamps[0]}`, "정기 실행", "모니터", routine.name, monitor.name, "사용 중", "다음 실행", next, `매일 08:00 Asia/Seoul · 최근 실행 ${stamps[1]}`, `${monitor.when} · 최근 실행 ${stamps[2]} · 실패`, crossed.name, "조건 도달", `${crossed.measure} ${crossed.threshold} ${crossed.unit} 미만 · 최근 실행 ${stamps[3]}`],
  };
  // The activity's records read as a day, a state and the item's own words; its goals as the agent, a state and a time.
  const RECORD = /^\d{1,2}월 \d{1,2}일 · (?:진행 중|예정|대기|결정 필요|결정 대기|문제 생김|중단됨|완료)(?: · (.+))?$/;
  const activityLine = (line: string) => {
    const record = RECORD.exec(line);
    if (record) return record[1] === undefined || data.has(record[1]);
    return /^(?:어제 |\d{1,2}월 \d{1,2}일 )?\d{2}:\d{2}$/.test(line) || (line.startsWith("Pesk 목표 · ") && STATE.test(line.slice("Pesk 목표 · ".length)));
  };
  const data = new Set([...raw, "도윤", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "금요일까지 정리해서 올릴게요."]);
  const head = await visibleLines(page.locator(phone ? ".navbar" : ".toolbar"));
  await byId(page, "talk-panel").click();
  await expect(side(page).getByRole("button", { name: "에이전트 설정", exact: true })).toHaveCount(1);
  const routinesRow = side(page).getByRole("button", { name: /^반복 작업/ });
  await expect(routinesRow).toContainText(stamps[0]);
  const agent = await visibleLines(side(page));
  await routinesRow.click();
  await expect(side(page).getByRole("list", { name: "정기 실행", exact: true })).toContainText(routine.name);
  const routines = await visibleLines(side(page));
  await sideId(page, "side-close").click();
  await byId(page, "doing-line").click();
  await expectVisible(sideId(page, "side-activity"));
  const activity = await visibleLines(side(page));
  await sideId(page, "side-goal").first().getByRole("button").click();
  const seen = { list, search, head, agent, routines, activity, item: await visibleLines(sideId(page, "side-head")) };
  for (const [surface, words] of Object.entries(seen)) {
    const labels = new Set([...LABELS, ...(surfaceLabels[surface] ?? [])]);
    expect(words.filter((l) => !labels.has(l) && !data.has(l) && !STATE.test(l) && !(surface === "activity" && activityLine(l)) && !/^(\p{L}|\d+)$/u.test(l)), surface).toEqual([]);
  }
  console.log(`screen text at ${phone ? 390 : 1280}: ${JSON.stringify(seen)}`);
  await info.attach("screen-text.json", { body: JSON.stringify(seen, null, 2), contentType: "application/json" });
});

test.describe("reading more of the activity by keyboard", () => {
  test.use({ serviceWorkers: "block" });

  /** The activity over all time, focus on its button for more. The agent has a question on record unless `asked` is false. The finished list holds `others` goals of another agent, then `mine`, then with `finished` the agent's running goal G1 as done. With `old`, everything of the agent is from before this week and the other goals are from now. Each further page waits for `answer`. */
  async function readingMore(page: Page, { others, mine = true, finished = false, asked = true, old = false }: { others: number; mine?: boolean; finished?: boolean; asked?: boolean; old?: boolean }) {
    const pages: number[] = [], now = Math.floor(Date.now() / 1000);
    let answer = (_ok: boolean) => {};
    // The page counts its week from the same moment as the rows, also when a week begins while the test runs.
    await page.clock.setFixedTime(now * 1000);
    const prepare = ({ scene }: SyntheticSource) => {
      if (!asked) scene.rows.splice(0, scene.rows.length, ...scene.rows.filter((row) => row.agent !== "ag-1" || row.kind === "goal"));
      if (old) for (const row of scene.rows) if (row.agent === "ag-1") Object.assign(row, { since: now - (row.id === "G4" ? 30 : 20) * 86_400 });
    };
    await serveCore(page, { prepare, onApi: async (route, url, source) => {
      if (url.pathname !== ITEMS_PATH || url.searchParams.get("final") !== "true" || url.searchParams.has("agent")) return false;
      const limit = Number(url.searchParams.get("limit")), goal = source.scene.rows.find((row) => row.id === "G4")!;
      const items = [...Array.from({ length: others }, (_, n) => ({ ...goal, id: `other-${n}`, agent: "ag-2", since: old ? now : goal.since + 1 })), ...(mine ? [goal] : []), ...(finished ? [{ ...source.scene.rows.find((row) => row.id === "G1")!, state: goal.state }] : [])];
      const ok = limit === FINAL_LIMIT || await new Promise<boolean>((done) => { answer = done; pages.push(limit); });
      await route.fulfill(ok ? { json: { items: items.slice(0, limit) } } : { status: 500, json: { detail: "" } });
      return true;
    } });
    await page.goto("/app/#/talk/ag-1/activity");
    const activity = byId(page, "side-activity"), button = (name: string) => activity.getByRole("button", { name, exact: true });
    await button("전체").click();
    await expect(activity.locator("[data-id=G4]")).toHaveCount(0);
    await button("더 보기").focus();
    const press = async () => { const before = pages.length; await page.keyboard.press("Enter"); await expect.poll(() => pages.length).toBe(before + 1); };
    return { activity, button, pages, press, answer: (ok = true) => answer(ok) };
  }

  test("a page with more to come leaves focus on the button", async ({ page }) => {
    const { button, press, answer } = await readingMore(page, { others: 2 * FINAL_LIMIT + 1 });
    await press();
    await expect(button("불러오는 중")).toBeFocused();
    await expect.soft(button("불러오는 중")).toHaveAttribute("aria-busy", "true");
    answer();
    await expect(button("더 보기")).toBeFocused();
  });

  test("the last page moves focus to the first record it added", async ({ page }) => {
    const { activity, button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1 });
    await press();
    answer();
    await expect(activity.locator("[data-id=G4]").getByRole("button")).toBeFocused();
    await expect(button("더 보기")).toHaveCount(0);
  });

  for (const asked of [true, false]) test(`the last page that adds nothing moves focus to the chosen period, with ${asked ? "a record" : "no record"} above it`, async ({ page }) => {
    const { button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1, mine: false, asked });
    await press();
    answer();
    await expect(button("전체")).toBeFocused();
    await expect(button("더 보기")).toHaveCount(0);
  });

  test("the last page leaves focus where the person moved it during the read", async ({ page }) => {
    const { activity, button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1 });
    await press();
    await button("이번 주").focus();
    answer();
    await expect(activity.locator("[data-id=G4]")).toBeVisible();
    await expect(button("더 보기")).toHaveCount(0);
    await expect(button("이번 주")).toBeFocused();
  });

  test("the last page moves focus to its own record after the period changed during the read", async ({ page }) => {
    const { activity, button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1, old: true });
    await button("이번 주").click();
    await expect(activity.getByTestId("side-record")).toHaveCount(0);
    await button("더 보기").focus();
    await press();
    await button("전체").click();
    await expect(activity.getByTestId("side-record")).not.toHaveCount(0);
    await button("불러오는 중").focus();
    answer();
    await expect(activity.locator("[data-id=G4]").getByRole("button")).toBeFocused();
  });

  test("the last page moves focus to its own record after the agent changed during the read", async ({ page }) => {
    const { activity, button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1 });
    await press();
    await page.evaluate(() => { location.hash = "#/talk/ag-2/activity"; });
    await expect(activity.locator("[data-id=other-0]")).toBeVisible();
    await button("불러오는 중").focus();
    answer();
    await expect(activity.locator(`[data-id=other-${FINAL_LIMIT}]`).getByRole("button")).toBeFocused();
  });

  test("the last page moves focus to a goal that finished during the read", async ({ page }) => {
    const { activity, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1, mine: false, finished: true });
    await expect(activity.locator("[data-testid=side-goal][data-id=G1]")).toBeVisible();
    await press();
    answer();
    await expect(activity.locator("[data-testid=side-record][data-id=G1]").getByRole("button")).toBeFocused();
  });

  test("a failed read leaves focus on the button", async ({ page }) => {
    const { activity, button, press, answer } = await readingMore(page, { others: FINAL_LIMIT + 1 });
    await press();
    answer(false);
    await expect(activity.getByText(/읽기 실패/)).toBeVisible();
    await expect(button("더 보기")).toBeFocused();
  });

  test("a second press during a read asks for no second page", async ({ page }) => {
    const { activity, button, pages, press, answer } = await readingMore(page, { others: 2 * FINAL_LIMIT + 1 });
    await press();
    await expect(button("불러오는 중")).toBeFocused();
    await page.keyboard.press("Enter");
    answer();
    await expect(button("더 보기")).toBeFocused();
    await press();
    answer();
    await expect(activity.locator("[data-id=G4]").getByRole("button")).toBeFocused();
    expect(pages).toEqual([2 * FINAL_LIMIT, 3 * FINAL_LIMIT]);
  });
});

test.describe("talk tab and sidebar rows", () => {
  test("an older address with a goal opens it in the agent's sidebar, and back returns to the agent's page", async ({ page }) => {
    await page.goto(`${APP}#/talk/ag-1?goal=G1`);
    await expectTexts([[side(page).getByTestId("side-title"), "목표"], [side(page).locator("article.detail .detail-title"), "릴리스 노트 정리"]]);
    await expectCounts([[page.getByTestId("agent-card"), 0], [page.getByText("에이전트 · 목표"), 0]]);
    if (phoneViewport(page)) await expect(chat(page)).toBeHidden(); else await expectVisible(chat(page));
    await side(page).getByTestId("side-back").click();
    await expectVisible(page.getByTestId("side-agent"));
    if (phoneViewport(page)) await expect(chat(page)).toBeHidden(); else await expectVisible(chat(page));
  });

  test("on a wide window the agent's one state dot stays inside the goal list", async ({ page }) => {
    test.skip(phoneViewport(page), "wide sidebar only");
    await page.goto(`${APP}#/talk`);
    const row = page.getByTestId("goal-talk-1");
    await expectCounts([[row.getByTestId("talk-preview"), 0], [row.locator(".state-dot"), 1], [row.getByTestId("talk-running"), 1], [row.getByTestId("talk-wait"), 0], [row.getByTestId("talk-stopped"), 0]]);
    const [sidebar, dot] = await Promise.all([page.getByTestId("goal-list").boundingBox(), row.getByTestId("talk-running").boundingBox()]);
    expect(dot!.x >= sidebar!.x && dot!.x + dot!.width <= sidebar!.x + sidebar!.width).toBe(true);
    expect(await navLink(page, 1).getAttribute("aria-label")).not.toMatch(/진행 중|중단됨/);
  });

  test("an agent row with no last line draws no preview (lina-app#219)", async ({ page }) => {
    await page.goto(`${APP}#/talk`);
    await expect(agentRow(page, 0).getByTestId("talk-preview")).toHaveText("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
    await expectCounts([[agentRow(page, 1).getByTestId("talk-preview"), 0], [agentRow(page, 1).getByTestId("talk-stopped"), 0], [agentRow(page, 1).getByTestId("talk-running"), 1], [agentRow(page, 1).getByTestId("talk-wait"), 0], [page.getByTestId("agent-card"), 0]]);
  });

  test("the current sidebar row's words reach 4.5:1 as drawn in dark at 1280 (lina-app#232)", async ({ page }, info) => {
    test.skip(info.project.name !== "wide-dark", "dark wide sidebar only");
    for (const hash of ["#/talk/ag-1", "#/talk/ag-2"]) {
      await page.goto(`${APP}${hash}`); await expectVisible(chat(page)); await expectCounts([[page.locator(".goal-agent a[aria-current]"), 1]]);
      const words = await page.locator(".goal-agent a[aria-current], .goal-agent a[aria-current] *").evaluateAll((all) => {
        for (const anim of document.getAnimations()) if (anim.effect?.getComputedTiming().endTime !== Infinity) anim.finish();
        type Rgba = [number, number, number, number];
        const [parse, over, lum] = [(v: string) => v.match(/[\d.]+/g)!.map(Number).concat(1).slice(0, 4) as Rgba, (t: Rgba, b: Rgba) => [0, 1, 2].map((i) => t[i] * t[3] + b[i] * (1 - t[3])).concat(1) as Rgba, (rgb: Rgba) => [0.2126, 0.7152, 0.0722].reduce((s, w, i) => { const c = rgb[i] / 255; return s + (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4) * w; }, 0)];
        return all.filter((el) => [...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent!.trim())).map((el) => {
          const layers: Rgba[] = [];
          for (let at: Element | null = el; at && (!layers.length || layers.at(-1)![3] < 1); at = at.parentElement) { const c = parse(getComputedStyle(at).backgroundColor); if (c[3] > 0) layers.push(c); }
          const surface = layers.reduceRight((under, layer) => over(layer, under), [0, 0, 0, 1] as Rgba);
          const [a, b] = [lum(over(parse(getComputedStyle(el).color), surface)), lum(surface)];
          return { text: el.textContent, colour: getComputedStyle(el).color, surface: surface.slice(0, 3).map(Math.round).join(","), ratio: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) };
        });
      });
      expect(words.length, hash).toBeGreaterThan(0);
      for (const each of words) { console.log(`contrast ${hash} ${JSON.stringify(each)}`); expect(each.ratio, `${hash} ${JSON.stringify(each)}`).toBeGreaterThanOrEqual(4.5); }
    }
  });

  test("a question opened in 대화 has its answer field and no 대화 box of its own", async ({ page }, info) => {
    await gotoSynthetic(page, "#/talk/ag-3?goal=G3-ask");
    await expect(page.getByTestId("item-keeper")).toHaveText(/ 챙김$/);
    await expectCounts([[page.getByTestId("decision-answer"), 0], [page.getByTestId("screen-item").getByRole("textbox", { name: "답 달기" }), 1], [page.getByTestId("talk"), 0]]);
    await page.screenshot({ path: info.outputPath("talk-goal.png") });
    await expectCounts([[chat(page).locator("textarea"), 1], [page.getByRole("textbox", { name: "메시지" }), phoneViewport(page) ? 0 : 1], [page.getByTestId("item-chat"), 0]]);
  });
});

test.describe("talk goals and long layout", () => {
  test.use({ serviceWorkers: "block" });
  const goto = async (page: Page, url: string) => { await page.goto(url); await expect(page.getByTestId("freshness-line")).toHaveText(""); };
  const openLong = async (page: Page) => { await serveCore(page, { talk: longTalk("ag-1", Math.floor(Date.now() / 1000)) }); await goto(page, "/app/#/talk/ag-1"); };

  test("on a phone the card is absent and the conversation is on screen", async ({ page }) => {
    test.skip(!phoneViewport(page), "phone layout only");
    await serveCore(page, { talk: { agent: "ag-1", session_id: null, messages: [] } });
    await page.goto("/app/#/talk/ag-1");
    await expectVisible(chat(page));
    await expectCounts([[page.getByTestId("agent-card"), 0], [page.getByText("에이전트 · 목표"), 0]]);
  });

  for (const colorScheme of ["light", "dark"] as const) {
    test.describe(`long talk phone ${colorScheme}`, () => {
      test.skip(({ viewport }) => (viewport?.width ?? 0) > 500, "phone layout only");
      test.use({ colorScheme });

      test("a conversation three screens long stays on screen and the card is absent", async ({ page }) => {
        await openLong(page);
        await expectCounts([[page.getByTestId("talk-reply"), LONG_TALK_TURNS], [page.getByTestId("agent-card"), 0], [page.getByText("에이전트 · 목표"), 0]]);
        const size = await page.locator(".phone-main").evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight }));
        expect(size.scroll, "the conversation is at least three screens").toBeGreaterThanOrEqual(3 * size.client);
      });

      test("the conversation head picture stays 38 px", async ({ page }) => { await openLong(page); const mark = (await page.locator(".navbar .talk-head > .mark").boundingBox())!; expect([mark.width, mark.height]).toEqual([38, 38]); });
    });
  }

  test("wide: the conversation head picture is 36 px, centred in the toolbar", async ({ page }, info) => {
    test.skip((page.viewportSize()?.width ?? 0) < 900, "wide layout only");
    await openLong(page);
    const [toolbar, mark] = await Promise.all([page.locator(".toolbar").boundingBox(), page.locator(".toolbar .talk-head > .mark").boundingBox()]);
    await page.screenshot({ path: info.outputPath(`talk-head-1280-${info.project.name}.png`) });
    expect([mark!.width, mark!.height]).toEqual([36, 36]);
    expect(mark!.y - toolbar!.y).toBeGreaterThanOrEqual(7);
    expect(toolbar!.y + toolbar!.height - (mark!.y + mark!.height)).toBeGreaterThanOrEqual(7);
  });

  const LONG_KEYS = new Set(["title", "direction", "done_when"]);
  const lengthen = (v: unknown): unknown => Array.isArray(v) ? v.map(lengthen) : !v || typeof v !== "object" ? v : Object.fromEntries(Object.entries(v).map(([k, f]) => [k, LONG_KEYS.has(k) && typeof f === "string" && f.length > 3 ? `${f} 그리고 휴대폰 폭과 넓은 창에서 같은 순서로 다시 확인하기` : lengthen(f)]));
  const serveLengthened = (page: Page) =>
    serveCore(page, {
      transform: lengthen,
      prepare: (source) => { const first = source.scene.rows.find((row) => row.kind === "goal" && row.agent === "ag-1")!; for (let i = 0; i < 6; i += 1) source.scene.rows.push({ ...first, id: `GX${i + 1}`, title: `문서 사이트 첫 화면 손보기 ${i + 1}단계`, due: null }); },
      onApi: async (route, url, source) => {
        if (url.pathname === agentTalkPath("ag-1")) {
          const h = await source.agentTalkHistory("ag-1");
          if (h.kind !== "data") throw new Error("no synthetic history");
          await route.fulfill({ json: { ...h.data, messages: Array.from({ length: 12 }, (_, i) => ({ ...h.data.messages[i % h.data.messages.length], id: `turn-${i}`, timestamp: (h.data.messages[0].timestamp ?? 0) + i * 60 })) } });
          return true;
        }
        if (url.pathname === routePath("reports", "").split("?")[0]) { await route.fulfill({ json: { reports: [] } }); return true; }
        const id = url.pathname.startsWith(routePath("item" as RouteName, "")) ? decodeURIComponent(url.pathname.slice(routePath("item" as RouteName, "").length)) : "";
        const res = id && !id.includes("/") ? await source.read("item", id) : null;
        if (res?.kind === "data") await route.fulfill({ json: lengthen(res.data) });
        return res?.kind === "data";
      },
    });

  test("at 1280: nothing is cut in 대화, and the card is absent", async ({ page }, info) => {
    test.skip((page.viewportSize()?.width ?? 0) < 1000, "wide layout only");
    await serveLengthened(page);
    await goto(page, "/app/#/talk/ag-1");
    await expectVisible(chat(page));
    await expectCounts([[byId(page, "agent-card"), 0], [byId(page, "detail-loading"), 0]]);
    await page.screenshot({ path: info.outputPath("talk-1280.png") });
    expect(await findClippedText(page, ".talk-preview")).toEqual([]);
  });

  test.describe("at 390 lengthened", () => {
    test.skip(({ viewport }) => (viewport?.width ?? 0) > 500, "phone layout only");
    test.use({ colorScheme: "dark" });
    test.beforeEach(async ({ page }) => { await serveLengthened(page); await page.goto("/app/#/talk/ag-1"); });

    test("the 대화 field bar is opaque over the turns, with the goal list open", async ({ page }, info) => {
      await expectVisible(byId(page, "talk-mine").first());
      await expectCounts([[byId(page, "agent-card"), 0]]);
      const why = chat(page).getByRole("textbox", { name: "메시지" });
      await expectVisible(why);
      await page.screenshot({ path: info.outputPath("talk-composer-390.png") });
      expect(await page.locator(".agent-talk-form").evaluate((bar) => getComputedStyle(bar, "::before").backgroundColor)).not.toMatch(/rgba\(.*, 0(\.\d+)?\)|transparent/);
      for (const at of ["start", "end"] as const) {
        await page.locator(".phone-main").evaluate((main, end) => (main.scrollTop = end === "end" ? main.scrollHeight : 0), at);
        expect(await why.evaluate((line) => { const r = line.getBoundingClientRect(); const mid = r.top + r.height / 2; return [[r.left + r.width / 2, mid], [r.left + r.height / 2, mid], [r.right - r.height / 2, mid]].every(([x, y]) => { const el = document.elementFromPoint(x, y); return el !== null && line.contains(el); }); }), at).toBe(true);
      }
    });

    test("a chat's back control returns to the list, whose rows reach the to-do list", async ({ page }, info) => {
      await byId(page, "chat-back").click();
      const list = byId(page, "sidebar");
      await expectVisible(list.getByTestId("nav-home"));
      await expect(list.getByTestId("nav-settings")).toBeInViewport();
      await page.screenshot({ path: info.outputPath("talk-list-390.png") });
      await page.getByTestId("home-todos").click();
      await expect(page).toHaveURL(/#\/todos$/);
      await expect(page.getByTestId("todo-quick-add")).toBeVisible();
    });
  });
});
