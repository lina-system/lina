import { appendFileSync } from "node:fs";
import { expect, test, type APIRequestContext, type Locator, type Page, type TestInfo } from "@playwright/test";
import type { GoalItem } from "../../client/src/api/client";
import { coreEnv, coreShot, expectCounts, expectTexts, expectVisible, noCodes, phoneViewport, runSql, seedSql, sendChat, settledAnimations, withToken } from "./helpers";

const { token, store } = coreEnv();
test.use({ serviceWorkers: "block" });
const seen = (info: TestInfo, state: string, text: string) => console.log(`SEEN ${info.project.name} ${state}: ${JSON.stringify(text)}`);
const headers = { "X-Lina-Token": token ?? "" };
async function checkShot(page: Page, info: TestInfo, loc: Locator, codes: RegExp, label: string, shot: string) { seen(info, label, await loc.innerText()); await noCodes(codes, loc); await coreShot(page, info, shot); }

test.describe("decision-choice", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "decision-choice.sql", import.meta.url));

  test("a goal-end decision's choices read the app's words on its row, its detail and its card, and a tap sends keep", async ({ page }, info) => {
    test.setTimeout(120_000);
    const [TODO, TITLE, CODES, width] = ["50800000-0000-4000-8000-000000000509", "카드사 두 곳만 연결함", /\b(keep|change)\b/i, page.viewportSize()?.width] as const;
    await withToken(page, token, "/app/#/todos");
    const row = page.getByTestId("todo-row");
    await expect(row.locator(".title")).toHaveText(TITLE, { timeout: 30_000 });
    await checkShot(page, info, row, CODES, "row", `decision-row-${width}.png`);

    await page.goto("/app/#/talk/mock");
    const [card, tiles] = [page.getByTestId("item-card"), page.getByTestId("item-card").locator(".item-card-tile")];
    await expect(card.locator(".item-card-title")).toHaveText(TITLE, { timeout: 30_000 });
    await expect(tiles).toHaveText(["그대로 두기", "바꾸기"]);
    await checkShot(page, info, card, CODES, "card", `decision-card-${width}.png`);

    await page.goto(`/app/#/items/${TODO}`);
    const detail = page.getByTestId("screen-item");
    await expect(detail.locator(".detail-title")).toHaveText(`가계부 자동 정리 › ${TITLE}`, { timeout: 30_000 });
    await expectCounts([[detail.locator(".choice"), 0]]);
    seen(info, "detail open", await detail.innerText());
    await noCodes(CODES, detail);

    await page.goto("/app/#/talk/mock");
    const sent = page.waitForRequest((req) => req.method() === "POST" && req.url().includes("/api/lina/") && (req.postData() ?? "").includes("keep"));
    await tiles.filter({ hasText: "그대로 두기" }).click();
    const request = await sent;
    seen(info, "request", `${new URL(request.url()).pathname} ${request.postData()}`);
    await expect(card).toHaveClass(/is-folded/, { timeout: 30_000 });
    await expectTexts([[card.locator(".item-card-title"), TITLE], [card.locator(".item-card-answer"), "그대로 두기"]]);
    seen(info, "fold", await card.innerText());
    await noCodes(CODES, card);

    await page.goto(`/app/#/items/${TODO}`);
    const told = detail.getByRole("listitem").filter({ hasText: `${TITLE} · 그대로 두기` });
    await expect(told).toHaveCount(1, { timeout: 30_000 });
    await told.scrollIntoViewIfNeeded();
    await checkShot(page, info, detail, CODES, "detail answered", `decision-detail-${width}.png`);
  });
});

test.describe("endable-follows-core", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  const [GOAL, LEFT] = ["50900000-0000-4000-8000-000000000001", "50900000-0000-4000-8000-000000000014"];
  test.beforeEach(async ({ page }) => { seedSql(store!, "endable-follows-core.sql", import.meta.url, `SELECT count(*) FROM goals.goals WHERE goal_id = '${GOAL}'`); await withToken(page, token); });
  const row = (page: Page, title: string) => page.getByTestId("todo-row").filter({ hasText: title });

  test("each row's mark follows endable, and 완료 counts the ones the agent ended on the person's word", async ({ page }, info) => {
    await page.goto("/app/#/todos");
    await expect(row(page, "앨범 표지 사진 고르기")).toHaveCount(1, { timeout: 30_000 });
    for (const title of ["우표 사기", "서명한 신청서 보내기", "앨범 표지 사진 고르기"]) await expect(row(page, title).locator("button.item-card-mark.is-checkbox")).toHaveCount(1);
    await expectCounts([[row(page, "무슨 요일이 좋아요?").locator("button.item-card-mark"), 0], [row(page, "무슨 요일이 좋아요?").locator(".item-card-mark.is-question"), 1]]);
    await expect(row(page, "앨범 표지 사진 고르기")).not.toContainText("결정 필요");
    await expect(page.getByTestId("todo-finished-toggle")).toHaveText("완료 3");
    await page.getByTestId("todo-finished-toggle").click();
    await expectCounts([[page.getByTestId("finished-row"), 3]]);
    await expect(page.getByText("불러오는 중")).toHaveCount(0, { timeout: 30_000 });
    await coreShot(page, info, `todos-${info.project.name}.png`, true);
  });

  test("the to-do an ended goal left behind reads no 결정 필요 in its detail and has the checkbox", async ({ page }) => {
    await page.goto(`/app/#/items/${LEFT}`);
    const detail = page.getByTestId("screen-item");
    await expect(detail.locator(".head-check button.item-card-mark.is-checkbox")).toHaveCount(1, { timeout: 30_000 });
    await expect(detail).not.toContainText("결정 필요");
  });

  test("a rename this device may not make says so and offers no 다시 시도", async ({ page }, info) => {
    await page.goto(`/app/#/goals/${GOAL}`);
    await expect(page.getByText("불러오는 중")).toHaveCount(0, { timeout: 30_000 });
    await settledAnimations(page);
    await page.getByRole("button", { name: "저녁 모임 준비 이름 바꾸기" }).click();
    const field = page.getByRole("textbox", { name: "목표 이름" });
    await field.fill("송년 모임 준비");
    const answered = page.waitForResponse((res) => res.url().endsWith(`/api/lina/goals/items/${GOAL}/title`));
    await field.press("Enter");
    const refusal = await answered;
    const { error } = await refusal.json();
    expect([refusal.status(), error.code]).toEqual([403, "not_owner_device"]);
    expect(error.message).toBeTruthy();
    await expect(page.getByRole("alert")).toHaveText("이 기기에서는 바꿀 수 없음");
    await expect(field).toHaveValue("송년 모임 준비");
    await expect(page.locator("body")).not.toContainText(error.message);
    await expect(page.locator("body")).not.toContainText("다시 시도");
    await coreShot(page, info, `rename-refused-${info.project.name}.png`);
  });
});

test.describe("goal-finish", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  const GOAL = "12500000-0000-4000-8000-000000000125";
  test.beforeEach(async ({ page }) => { seedSql(store!, "goal-finish.sql", import.meta.url, `SELECT count(*) FROM goals.goals WHERE goal_id = '${GOAL}'`); await withToken(page, token); });

  test("a done goal's card opens its report by keyboard, the report reads the stored finish before and after a reload, and Escape returns to the chat", async ({ page, request }, info) => {
    const { title, goal: { finish, decisions } } = (await (await request.get(`/api/lina/goals/items/${GOAL}`, { headers })).json()) as GoalItem;
    if (!finish) throw new Error("The stored goal has no finish");
    const unshown = decisions.filter((each) => each.held_todo), told = decisions.filter((each) => !each.held_todo);
    expect([finish.proven, finish.not_proven, finish.decisions, unshown].map((part) => part.length)).toEqual([1, 1, 3, 1]);
    const report = page.getByTestId("screen-goal"), checked = (id: string) => report.getByTestId(id).locator(".plan-proof > a:first-child");
    const tab = (name: string) => report.getByRole("tab", { name, exact: true });
    const readsStored = async () => {
      await tab("진행").click();
      await expectVisible(report.getByTestId("item-expected"), report.getByTestId("finish-result"));
      await expectTexts([
        [report.getByTestId("item-expected").locator(".box-text"), finish.expected!], [report.getByTestId("finish-result").locator(".box-text"), finish.result!],
      ]);
      await tab("근거").click();
      await expectVisible(report.getByTestId("finish-proven"), report.getByTestId("finish-not_proven"));
      await expectTexts([
        [checked("finish-proven"), finish.proven.map((each) => each.title + each.done_when)], [checked("finish-not_proven"), finish.not_proven.map((each) => each.title + each.done_when)],
      ]);
      await tab("질문·승인").click();
      await expectVisible(report.getByTestId("item-decided"));
      await expectTexts([[report.locator(".decision-text"), told.map((each) => (each.origin === "default" ? `기본값 · ${each.sentence}` : each.sentence!))]]);
      await expectCounts([[report.getByTestId("open-decision"), 1]]);
      await expect(report).not.toContainText(unshown[0].sentence!);
    };

    await page.goto("/app/#/talk/mock");
    const card = page.getByTestId("item-card").filter({ hasText: title }), line = card.locator(".item-card-status .one-line");
    await expect(line).toHaveText(finish.result!, { timeout: 30_000 });
    expect(await line.evaluate((el) => el.clientHeight < 2 * parseFloat(getComputedStyle(el).fontSize))).toBe(true);
    await expect(card).not.toContainText(finish.proven[0].done_when);

    await card.getByRole("button", { name: title, exact: true }).focus();
    await page.keyboard.press("Enter");
    await readsStored();
    await page.reload();
    await readsStored();
    seen(info, "report", await report.innerText());
    await tab("근거").click();
    await report.getByTestId("finish-proven").scrollIntoViewIfNeeded();
    await coreShot(page, info, `goal-finish-${info.project.name}.png`);

    await tab("진행").focus();
    await page.keyboard.press("Enter");
    await page.keyboard.press("ArrowRight");
    await page.keyboard.press("Tab");
    await expect(checked("finish-proven")).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("screen-item").locator(".detail-title")).toContainText(finish.proven[0].title);
    await page.getByTestId("side-back").click();
    await readsStored();
    await page.keyboard.press("Escape");
    await expect(page).toHaveURL(/#\/talk\/mock$/);
    await expectCounts([[page.getByTestId("side-panel"), 0]]);
    await expect(card).toBeVisible();
  });
});

test.describe("goal-held", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  const GOAL = "51100000-0000-4000-8000-000000000511";
  test.beforeEach(async ({ page }) => { seedSql(store!, "goal-held.sql", import.meta.url, `SELECT count(*) FROM goals.goals WHERE goal_id = '${GOAL}'`); await withToken(page, token); });

  test("a goal held at the judgement ceiling reads 결정 대기 on its row and in its detail, and leads to the to-dos", async ({ page }, info) => {
    const width = page.viewportSize()?.width;
    console.log(`CORE ${info.project.name}: ${runSql(store!, `SELECT state || ' ' || detail::text FROM goals.items WHERE item_id = '${GOAL}'`)}`);
    if (phoneViewport(page)) {
      await page.goto("/app/#/talk");
      const row = page.getByTestId("goal-list").locator(`.goal-row[data-goal="${GOAL}"]`);
      await expect(row).toContainText("환불 문의 답장 정리", { timeout: 30_000 });
      await expect(row.locator(".state-pill")).toHaveText("결정 대기", { timeout: 30_000 });
      seen(info, "row", await row.innerText());
      await row.scrollIntoViewIfNeeded();
      await coreShot(page, info, `511-row-${width}.png`);
      await row.locator("a").click();
      await page.getByTestId("thread-detail").click();
    } else {
      await page.goto("/app/#/todos");
      const row = page.getByTestId("goal-row").filter({ hasText: "환불 문의 답장 정리" });
      await expect(row.locator(".goal-status")).toHaveText("결정 대기", { timeout: 30_000 });
      seen(info, "row", await row.innerText());
      await row.scrollIntoViewIfNeeded();
      await coreShot(page, info, `511-row-${width}.png`);
      await row.locator("button").click();
    }
    const state = page.locator("article.detail [data-testid=state]");
    await expect(state).toHaveText("결정 대기", { timeout: 30_000 });
    await expect(page.locator("article.detail")).not.toContainText("ceiling");
    seen(info, "detail", await page.locator("article.detail").innerText());
    await coreShot(page, info, `511-detail-${width}.png`);
    await state.getByRole("link", { name: "결정 대기" }).click();
    await expect(page).toHaveURL(/#\/todos$/);
    await expect(page.getByTestId("todo-row").first()).toBeVisible();
  });
});

test.describe("goal-limit", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "goal-limit.sql", import.meta.url));

  test("a saved limit card shows the updated sentence and folds with the answer's label", async ({ page }, info) => {
    test.setTimeout(150_000);
    const [TITLE, WAITING, SENTENCE, CODES, width] = ["가계부 자동 정리", "가계부 자동 정리 · 한도 도달", "실행을 너무 많이 깨워서 멈췄어요.", /\b(stopped|stuck|continue|change|stop|wakes|runs)\b/i, page.viewportSize()?.width] as const;
    await withToken(page, token, "/app/#/todos");
    const row = page.getByTestId("todo-row");
    const shot = (loc: Locator, label: string, name: string) => checkShot(page, info, loc, CODES, label, `${name}-${width}.png`);
    await expect(row.locator(".title")).toHaveText(WAITING, { timeout: 15_000 });
    await shot(row, "todos before", "goal-limit-todos-waiting");

    await page.goto("/app/#/talk/mock");
    const [card, title, tiles] = [page.getByTestId("item-card"), page.getByTestId("item-card").locator(".item-card-title"), page.getByTestId("item-card").locator(".item-card-tile")];
    await expectTexts([[title, WAITING], [tiles, ["계속하기 추천", "그만두기"]]]);
    await shot(card, "card before", "goal-limit-card-waiting");
    runSql(store!, `WITH changed AS (
      UPDATE goals.todos SET line = '${SENTENCE}' WHERE todo_id = '57700000-0000-4000-8000-000000000001' RETURNING todo_id
    ) INSERT INTO public.events (source, kind, id) SELECT 'goals', 'todo', todo_id::text FROM changed`);
    await expect(title).toHaveText(SENTENCE, { timeout: 60_000 });
    await expect(tiles).toHaveText(["계속하기 추천", "그만두기"]);
    // The core's code for why the goal stopped is not a reason in words.
    await expect(card.locator(".item-card-reason")).toHaveCount(0);
    await shot(card, "card sentence", "goal-limit-card-sentence");

    await page.goto("/app/#/todos");
    await expect(row.locator(".title")).toHaveText(SENTENCE);
    await shot(row, "todos sentence", "goal-limit-todos-sentence");
    if (phoneViewport(page)) {
      await page.goto("/app/#/talk");
      const homeRow = page.getByTestId("goal-list").locator(".goal-row").filter({ hasText: TITLE });
      await expect(homeRow.locator(".state-pill")).toHaveText("내 할 일", { timeout: 15_000 });
      seen(info, "home before", await homeRow.innerText());
    }

    await page.goto("/app/#/talk/mock");
    await title.click();
    const detail = page.getByTestId("screen-item");
    await expectTexts([[detail.locator(".detail-title"), `${TITLE} › ${SENTENCE}`], [detail.getByTestId("item-keeper"), "mock 챙김"]]);
    await expectCounts([[detail.getByTestId("item-chat"), 0], [page.getByTestId("decision-answer"), 0], [detail.locator(".choice"), 0], [detail.getByTestId("talk"), 0]]);
    await shot(detail, "detail", "goal-limit-detail");
    const region = page.locator("[aria-label]").filter({ has: detail });
    await expect(region).not.toHaveCount(0);
    const names = await region.evaluateAll((nodes) => nodes.map((n) => n.getAttribute("aria-label") ?? ""));
    seen(info, "detail region", names.join(" | "));
    for (const name of names) expect.soft(name).not.toMatch(CODES);
    await page.getByTestId("side-close").click();
    await expect(page).toHaveURL(/#\/talk\/mock$/);
    await expectCounts([[detail, 0]]);

    await page.goto("/app/#/talk/mock");
    await page.reload();
    await expect(title).toHaveText(SENTENCE);
    const sent = page.waitForRequest((req) => req.method() === "POST" && req.url().includes("/api/lina/") && (req.postData() ?? "").includes("continue"));
    await tiles.filter({ hasText: "계속하기" }).click();
    seen(info, "request", `${new URL((await sent).url()).pathname} ${(await sent).postData()}`);
    const fold = async (state: string, name: string) => { await expect(card).toHaveClass(/is-folded/, { timeout: 30_000 }); await expectTexts([[card.locator(".item-card-title"), SENTENCE], [card.locator(".item-card-answer"), "계속하기"]]); await expectCounts([[tiles, 0]]); await shot(card, state, name); };
    await fold("fold before reload", "goal-limit-fold");
    await page.reload();
    await fold("fold after reload", "goal-limit-fold-reload");
    if (phoneViewport(page)) {
      await page.goto("/app/#/talk");
      const homeRow = page.getByTestId("goal-list").locator(".goal-row").filter({ hasText: TITLE });
      await expect(homeRow.locator(".state-pill")).toHaveText("중단됨", { timeout: 15_000 });
      seen(info, "home after", await homeRow.innerText());
    }
  });
});

test.describe("goal-rename-origin", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  const GOAL = "50500000-0000-4000-8000-000000000505";
  test.beforeEach(async ({ page }) => { seedSql(store!, "goal-rename-origin.sql", import.meta.url, `SELECT count(*) FROM goals.goals WHERE goal_id = '${GOAL}'`); await withToken(page, token); });
  const settled = async (page: Page) => { await expect(page.locator('[data-origin="agent"] .mark')).toHaveText(/^m$/i, { timeout: 30_000 }); await expect(page.getByText("불러오는 중")).toHaveCount(0, { timeout: 30_000 }); };

  test("a goal's 결정 box reads one decision of each origin", async ({ page }, info) => {
    await page.goto(`/app/#/items/${GOAL}`);
    await page.getByRole("tab", { name: "질문·승인" }).click();
    const box = page.getByTestId("item-decided");
    const rows = box.getByTestId("decision-row");
    await expect(rows.locator(".decision-text")).toHaveText(["모임은 금요일 저녁에 한다", "장소는 회사 근처에서 먼저 찾는다", "기본값 · 예산은 한 사람에 삼만 원으로 잡는다"], { timeout: 30_000 });
    expect(await rows.evaluateAll((all) => all.map((r) => [r.getAttribute("data-origin"), r.querySelector(".mark") !== null]))).toEqual([["person", false], ["agent", true], ["default", false]]);
    await expect(box).toBeInViewport({ ratio: 1 });
    await settled(page);
    await coreShot(page, info, `decided-${info.project.name}.png`);
  });
});

test.describe("reopen-todo", () => {
  test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
  const open = (page: Page, title: string) => page.getByTestId("todo-row").filter({ hasText: title });
  const finished = (page: Page, title: string) => page.getByTestId("finished-row").filter({ hasText: title });
  const openFinished = async (page: Page) => { const t = page.getByTestId("todo-finished-toggle"); if ((await t.count()) && (await t.getAttribute("aria-expanded")) !== "true") await t.click(); };

  test("a to-do the person ended opens again from 완료, before and after a reload", async ({ page }, info) => {
    test.setTimeout(120_000);
    const [title, width] = [`${info.project.name} 우표 사기`, page.viewportSize()?.width];
    const checkReopened = async () => { await expect(open(page, title)).toBeVisible({ timeout: 30_000 }); await expectCounts([[finished(page, title), 0]]); };
    await withToken(page, token, "/app/#/todos");
    await page.getByTestId("todo-quick-add").getByRole("textbox", { name: "할 일", exact: true }).fill(`@mock ${title}`);
    await page.getByTestId("todo-quick-add").getByRole("button", { name: "저장" }).click();
    await open(page, title).getByRole("button", { name: /완료로 표시$/ }).click();
    await expect(open(page, title)).toHaveCount(0, { timeout: 30_000 });
    await page.reload();
    await openFinished(page);
    await expect(finished(page, title)).toBeVisible({ timeout: 30_000 });
    if (process.env.LINA_SHOTS) await page.screenshot({ path: `${process.env.LINA_SHOTS}/reopen-todo-before-${width}.png` });
    await finished(page, title).getByRole("button", { name: /다시 열기$/ }).click();
    await checkReopened();
    await page.reload();
    await openFinished(page);
    await checkReopened();
    await open(page, title).scrollIntoViewIfNeeded();
    if (process.env.LINA_SHOTS) await page.screenshot({ path: `${process.env.LINA_SHOTS}/reopen-todo-after-${width}.png` });
  });
});

test.describe("state-word-once", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "state-word-once.sql", import.meta.url, "SELECT count(*) FROM goals.goals WHERE agent = 'mock'"));

  test("a goal and a to-do waiting on the person say 결정 필요 once in their detail, before and after a reload", async ({ page, request }, info) => {
    const { items } = (await (await request.get("/api/lina/goals/items", { headers })).json()) as { items: { id: string; kind: string; title: string }[] };
    const goal = items.find((each) => each.kind === "goal" && each.title === "모임 날짜 정하기")!;
    const todo = items.find((each) => each.kind === "todo" && each.title === "언제가 좋아요?")!;
    await withToken(page, token);
    const checkOnce = async (place: Locator, label: string) => { await expect(place).toContainText("결정 필요", { timeout: 30_000 }); expect((await place.innerText()).match(/결정 필요|승인 필요/g)?.length, label).toBe(1); };
    for (const [label, id] of [["goal", goal.id], ["to-do", todo.id]] as const) {
      await page.goto(`/app/#/todos?detail=${id}`);
      await checkOnce(page.locator("article.detail"), `${label} detail before reload`);
      await page.reload();
      await checkOnce(page.locator("article.detail"), `${label} detail after reload`);
      if (label === "goal") await coreShot(page, info, `goal-detail-${page.viewportSize()?.width}.png`);
    }
  });
});

test.describe("stored-title", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "stored-title.sql", import.meta.url, "SELECT count(*) FROM goals.goals WHERE goal_id = '00000000-0000-4000-8000-000000000011'"));

  test("a goal's and a task's stored title is drawn as stored, before and after a reload", async ({ page }, info) => {
    test.setTimeout(240_000);
    const id = (kind: 1 | 2 | 3, i: number) => `00000000-0000-4000-8000-0000000000${kind}${i}`;
    const GOALS = ["ISRC/UPC 발급 방법 조사", "API 문서 정리", "Release notes draft"].map((title, index) => ({ title, ask: `${title} · 문제 생김`, goal: id(1, index + 1), task: id(2, index + 1), todo: id(3, index + 1) }));
    await withToken(page, token, "/app/#/todos");
    const reads = async (state: string, el: Locator, text: string) => { await expect(el).toBeVisible({ timeout: 15_000 }); await expect(el).toHaveText(text); seen(info, state, await el.innerText()); };
    const twice = async (state: string, read: (state: string) => Promise<void>) => { for (const when of ["before", "after"]) { if (when === "after") await page.reload(); await read(`${state} ${when} reload`); await expect(page.locator("body")).not.toContainText("제목 없음"); await coreShot(page, info, `stored-title-${state}-${when}-${page.viewportSize()?.width}.png`); } };
    await twice("todos", async (s) => {
      for (const each of GOALS) {
        const row = page.locator(`[data-testid="todo-row"][data-id="${each.todo}"]`);
        const checks: readonly (readonly [string, Locator, string])[] = phoneViewport(page)
          ? [[`${s} row title`, row.locator(".title"), each.ask], [`${s} row goal tag`, row.locator(".todo-goal"), each.title]]
          : [[`${s} row title`, row.locator(".title"), each.ask], [`${s} row goal tag`, row.locator(".todo-goal"), each.title], [`${s} goal row`, page.locator(`[data-testid="goal-row"][data-id="${each.goal}"] .title`), each.title]];
        for (const [label, el, txt] of checks) await reads(label, el, txt);
      }
    });
    if (phoneViewport(page)) {
      await page.goto("/app/#/talk");
      await twice("home", async (s) => {
        for (const each of GOALS) await reads(`${s} goal row`, page.locator(`[data-testid="goal-list"] [data-goal="${each.goal}"] .wrap-line`), each.title);
      });
    }
    const cardTitle = (item: string) => page.locator(`[data-testid="item-card"][data-item="${item}"] .item-card-title`);
    await page.goto("/app/#/talk/mock");
    await twice("chat", async (s) => { for (const each of GOALS) { await reads(`${s} goal card`, cardTitle(each.goal), each.title); await reads(`${s} task card`, cardTitle(each.task), each.title); await reads(`${s} to-do card`, cardTitle(each.todo), each.ask); } });
    const open = async (item: string) => { await page.goto("/app/#/talk/mock"); await cardTitle(item).click(); };
    for (const [index, each] of GOALS.entries()) {
      const n = index + 1;
      await open(each.goal);
      await twice(`goal-detail-${n}`, async (s) => { await reads(`${s} head`, page.getByTestId("screen-goal").locator(".detail-title"), each.title); await reads(`${s} task row`, page.getByTestId("screen-goal").getByTestId("row").locator(".title"), each.title); });
      await open(each.task);
      await twice(`task-detail-${n}`, async (s) => reads(`${s} head`, page.getByTestId("screen-item").locator(".detail-title"), `${each.title} › ${each.title}`));
      await open(each.todo);
      await twice(`todo-detail-${n}`, async (s) => reads(`${s} head`, page.getByTestId("screen-item").locator(".detail-title"), `${each.title} › 문제 생김`));
    }
  });
});

test.describe("stuck-card", () => {
  test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "stuck-card.sql", import.meta.url, "SELECT count(*) FROM goals.goals WHERE agent = 'mock'"));

  test("a stuck goal's row reads the agent's line after the stuck word, or the stuck word alone", async ({ page }, info) => {
    if (phoneViewport(page)) {
      await withToken(page, token, "/app/#/talk");
      const home = page.getByTestId("goal-list");
      const homeRow = (title: string) => home.locator(".goal-row").filter({ hasText: title });
      await expect(homeRow("가계부 자동 정리").locator(".state-pill")).toHaveText("중단됨", { timeout: 30_000 });
      await expect(homeRow("이름 짓기").locator(".state-pill")).toHaveText("중단됨", { timeout: 30_000 });
      seen(info, "home", await home.innerText());
      await expect(home).not.toContainText(/plan|decide what is next|person:/);
      await page.screenshot({ path: info.outputPath(`stuck-card-${info.project.name}.png`) });

      const checkStuck = async (title: string, line: string | null) => {
        await page.goto("/app/#/talk");
        await homeRow(title).locator("a").click();
        const thread = page.getByTestId("goal-thread");
        const progress = thread.getByTestId("thread-progress");
        await expect(progress.locator("strong")).toHaveText("중단됨", { timeout: 30_000 });
        if (line) await expect(progress.locator("small")).toHaveText(line);
        else await expect(progress.locator("small")).toHaveCount(0);
        seen(info, `${title} thread-progress`, await progress.innerText());
        await expect(thread).not.toContainText(/plan|decide what is next|person:/);
        await progress.click();
        const detail = page.getByTestId("screen-goal");
        await expect(detail.getByTestId("state")).toHaveText("중단됨", { timeout: 30_000 });
        if (line) await expect(detail.getByTestId("goal-line")).toHaveText(line);
        else await expect(detail.getByTestId("goal-line")).toHaveCount(0);
        seen(info, `${title} detail`, await detail.innerText());
        await expect(detail).not.toContainText(/plan|decide what is next|person:/);
      };
      await checkStuck("가계부 자동 정리", "은행 파일이 안 열려 다른 내보내기를 찾는 중");
      await checkStuck("이름 짓기", null);
      return;
    }
    await withToken(page, token, "/app/#/todos");
    const status = (title: string) => page.getByTestId("goal-row").filter({ hasText: title }).locator(".goal-status");
    await expect(status("가계부 자동 정리")).toHaveText("문제 생김 · 은행 파일이 안 열려 다른 내보내기를 찾는 중", { timeout: 30_000 });
    await expect(status("이름 짓기")).toHaveText("문제 생김", { timeout: 30_000 });
    await expect(page.getByTestId("screen-todos")).not.toContainText(/plan|decide what is next|person:/);
    await page.screenshot({ path: info.outputPath(`stuck-card-${info.project.name}.png`) });
  });
});

test.describe("todo-detail-core", () => {
  test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
  interface Row { id: string; title: string; state: string; todo?: { answer: string | null; options: string[] } }
  const fetchItem = async (request: APIRequestContext, id: string) => (await (await request.get(`/api/lina/goals/items/${id}`, { headers })).json()) as Row;
  const note = (info: TestInfo, line: string) => { const text = `${info.project.name}\t${line}`; console.log(text); appendFileSync(process.env.LINA_CHECK_LOG || info.outputPath("core-check.log"), `${text}\n`); };
  const detailOf = (page: Page) => page.locator("article[data-testid=screen-item]");
  const cardOf = (page: Page, id: string) => page.getByTestId("agent-talk").locator(`[data-testid=item-card][data-item="${id}"]`);

  async function boxes(page: Page, info: TestInfo, step: string) {
    await expect(page.getByTestId("talk-loading")).toHaveCount(0);
    // A question without options has a field of its own (lina#2926); what is left is for talking.
    const shown = page.locator(":not([data-testid=own-answer] *)").and(page.getByRole("textbox")).filter({ visible: true });
    const [all, quick, message, detail] = await Promise.all([shown.count(), page.getByTestId("todo-quick-add").getByRole("textbox").filter({ visible: true }).count(), page.getByRole("textbox", { name: "메시지" }).filter({ visible: true }).count(), detailOf(page).locator(shown).count()]);
    note(info, `${step}\tall=${all} message=${message} quick-add=${quick} detail=${detail}\t${new URL(page.url()).hash}`);
    expect(all - quick, `${step}: boxes besides quick-add`).toBeLessThanOrEqual(1);
    expect(all - quick, `${step}: a box that is not 메시지`).toBe(message);
    expect(detail, `${step}: boxes in the detail`).toBe(0);
  }

  async function expectDetail(page: Page, beside: boolean, own: boolean) {
    const detail = detailOf(page);
    await expect(detail.getByTestId("item-keeper")).toHaveText("mock 챙김");
    await expectCounts([[detail.getByTestId("talk"), 0], [page.getByTestId("decision-answer"), 0], [detail.getByTestId("item-chat"), beside ? 0 : 1]]);
    if (!beside) await expect(detail.getByTestId("item-chat")).toHaveText("mock와 대화 ›");
    if (own) { await expect(detail.getByTestId("item-due")).toBeVisible(); await expect(page.locator("body")).not.toContainText("결정 필요"); }
  }

  async function takeWay(page: Page, info: TestInfo, id: string, hash: string, carded: boolean, step: string) {
    await detailOf(page).getByTestId("item-chat").click();
    await expect.poll(() => new URL(page.url()).hash).toBe(hash);
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
    await expect(detailOf(page)).toHaveCount(0);
    if (carded) { await expect(cardOf(page, id)).toHaveClass(/is-marked/); await expect.soft(cardOf(page, id), `${step}: the card in view`).toBeInViewport(); }
    else await expect(cardOf(page, id)).toHaveCount(0);
    await boxes(page, info, step);
  }

  async function detailStep(page: Page, info: TestInfo, each: { id: string; carded: boolean; own: boolean }, beside: boolean, shot: string, step: string, way?: string) {
    await expectDetail(page, beside, each.own);
    await boxes(page, info, step);
    await coreShot(page, info, shot);
    if (way) await takeWay(page, info, each.id, way, each.carded, `${step}>way`);
  }

  test("each kind of to-do is opened and answered with one text box for talking on screen", async ({ page, request }, info) => {
    test.skip(info.project.name === "wide-dark", "1280 and 390 only");
    test.setTimeout(240_000);
    const [tag, width] = [info.project.name, page.viewportSize()?.width] as const;
    const fresh = async (url: string) => { await page.goto("about:blank"); await page.goto(url); };
    const titles = { choices: `${tag} 점심 고르기`, open: `${tag} 모임 날짜 알려 주기`, ask: `${tag} 파일 이름을 무엇으로 할까요?`, own: `${tag} 우산 챙기기` };
    for (const msg of [`${tag}: 점심`, `${tag}: 모임`, `${tag}: 파일`]) { const res = await request.post("/api/lina/agents/mock/talk", { headers: { ...headers, "X-Lina-Client": "web" }, data: { parts: [{ type: "text", text: msg }] }, timeout: 60_000 }); expect(res.ok(), `talk ${msg}: ${res.status()}`).toBe(true); await res.text(); }
    expect((await request.post("/api/lina/goals/items", { headers: { ...headers, "X-Lina-Client": "web" }, data: { text: titles.own, agent: "mock", due: new Date().toLocaleDateString("en-CA") } })).status()).toBe(201);
    const seeded = ((await (await request.get("/api/lina/goals/items", { headers })).json()) as { items: Row[] }).items;
    const idOf = (t: string) => { const found = seeded.find((r) => r.title === t); expect(found, `seeded ${t}`).toBeTruthy(); return found!.id; };
    const cases = [{ name: "choices", id: idOf(titles.choices), carded: true, own: false, question: true }, { name: "open", id: idOf(titles.open), carded: true, own: false, question: true }, { name: "ask", id: idOf(titles.ask), carded: true, own: false, question: true }, { name: "own", id: idOf(titles.own), carded: false, own: true, question: false }];
    await withToken(page, token);

    for (const each of cases) {
      await page.goto("/app/#/talk/mock");
      await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
      await boxes(page, info, `${each.name} chat`);
      if (each.carded) {
        await cardOf(page, each.id).locator("button.item-card-title").click();
        await detailStep(page, info, each, true, `${each.name}-${width}.png`, `${each.name} chat>detail`);
        await page.getByTestId("side-close").click();
        await expect(page).toHaveURL(/#\/talk\/mock$/);
        await expectCounts([[detailOf(page), 0]]);
      } else { await expectCounts([[cardOf(page, each.id), 0]]); note(info, `${each.name} chat\tno card in the chat`); }

      await fresh(`/app/#/items/${each.id}`);
      await detailStep(page, info, each, false, `${each.name}${each.carded ? "-address" : ""}-${width}.png`, `${each.name} address detail`, `#/talk/mock?card=${each.id}`);

      await fresh("/app/#/todos");
      const row = page.locator(`[data-testid=todo-row][data-id="${each.id}"]`);
      await expect(row).toBeVisible();
      if (each.own) await expect(row).not.toContainText("결정 필요");
      await boxes(page, info, `${each.name} todos`);
      await row.locator("button.row-button").click();
      if (!each.question) { await expect(row.getByTestId("todo-open")).toBeVisible(); await boxes(page, info, `${each.name} todos>row open`); await row.getByTestId("todo-talk").click(); }
      await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
      await boxes(page, info, `${each.name} todos>panel chat`);
      if (each.carded) { await expect(cardOf(page, each.id)).toHaveClass(/is-marked/); await cardOf(page, each.id).locator("button.item-card-title").click(); }
      else await page.goto(`/app/#/todos?detail=${each.id}`);
      await expect.poll(() => new URL(page.url()).hash).toBe(`#/todos?detail=${each.id}`);
      await detailStep(page, info, each, false, `${each.name}-todos-${width}.png`, `${each.name} todos>panel detail`, `#/todos?${new URLSearchParams({ chat: "mock", card: each.id })}`);
    }

    const [choices, open, ask, own] = cases;
    const idle = () => expect.poll(async () => ((await (await request.get("/api/lina/agents/mock/talk", { headers })).json()) as { messages: { state?: string }[] }).messages.filter((m) => m.state === "running" || m.state === "queued").length).toBe(0);
    await fresh(`/app/#/talk/mock?card=${choices.id}`);
    await cardOf(page, choices.id).locator(".item-card-tile", { hasText: "덮밥" }).click();
    await expect.poll(async () => (await fetchItem(request, choices.id)).state, { timeout: 30_000 }).toBe("done");
    const chosen = await fetchItem(request, choices.id);
    expect(chosen.todo?.answer).toBe("덮밥");
    note(info, `choices tile\tstate=${chosen.state} answer=${chosen.todo?.answer}`);
    await expect(page.getByTestId("agent-talk")).toContainText(`${tag} tile noted`, { timeout: 30_000 });
    await idle();
    await boxes(page, info, "choices answered");
    await coreShot(page, info, `choices-answered-${width}.png`);

    await sendChat(page.getByTestId("agent-talk"), `${tag}: 여름 보고서`);
    await expect(page.getByTestId("agent-talk")).toContainText(`${tag} message noted`, { timeout: 30_000 });
    await idle();
    for (const each of [ask, open, own]) { const now = await fetchItem(request, each.id); note(info, `${each.name} after the next message\tstate=${now.state} answer=${now.todo?.answer ?? "null"}`); }
    expect((await fetchItem(request, ask.id)).state).toBe("done");
    await boxes(page, info, "ask answered");
    await coreShot(page, info, `ask-answered-${width}.png`);

    await fresh("/app/#/todos");
    await page.locator(`[data-testid=todo-row][data-id="${own.id}"] button.item-card-mark`).click();
    await expect.poll(async () => (await fetchItem(request, own.id)).state, { timeout: 30_000 }).toBe("done");
    note(info, "own checkbox\tstate=done");
  });
});
