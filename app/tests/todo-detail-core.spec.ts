import { appendFileSync } from "node:fs";
import { expect, test, type APIRequestContext, type Page, type TestInfo } from "@playwright/test";

// lina-app#386: a to-do's detail has no field and no 대화 box; the agent's chat is the one place to talk. It runs
// against a local core with the mock model, from a checkout of lina-system/lina. The question with no choices becomes
// a to-do only when its wait runs out, so the core is served with a short --question-limit (a copy of
// scripts/mock-core.sh that passes it to `lina-core serve`):
//   <mock-core copy> <app>/tests/todo-detail-core.mock.json -- sh -c 'cd <app> && npx playwright test tests/todo-detail-core.spec.ts --project=wide --project=phone --workers=1'
// The mock script holds one round for wide, then one for phone. LINA_SHOTS (a folder) and LINA_CHECK_LOG (a file) keep
// the screenshots and the text box counts outside the test's output.
const token = process.env.LINA_APP_TOKEN;
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

const headers = { "X-Hermes-Session-Token": token ?? "" };

interface Row {
  id: string;
  title: string;
  state: string;
  todo?: { answer: string | null; options: string[] };
}

async function items(request: APIRequestContext): Promise<Row[]> {
  return ((await (await request.get("/api/lina/work/items", { headers })).json()) as { items: Row[] }).items;
}

async function item(request: APIRequestContext, id: string): Promise<Row> {
  return (await (await request.get(`/api/lina/work/items/${id}`, { headers })).json()) as Row;
}

async function talk(request: APIRequestContext, message: string) {
  const response = await request.post("/api/lina/agents/mock/talk", { headers, data: { message }, timeout: 60_000 });
  expect(response.ok(), `talk ${message}: ${response.status()}`).toBe(true);
  await response.text();
}

async function idle(request: APIRequestContext) {
  await expect
    .poll(async () => {
      const history = (await (await request.get("/api/lina/agents/mock/talk", { headers })).json()) as { messages: { state?: string }[] };
      return history.messages.filter((message) => message.state === "running" || message.state === "queued").length;
    })
    .toBe(0);
}

function note(info: TestInfo, line: string) {
  const text = `${info.project.name}\t${line}`;
  console.log(text);
  appendFileSync(process.env.LINA_CHECK_LOG || info.outputPath("core-check.log"), `${text}\n`);
}

async function shot(page: Page, info: TestInfo, name: string) {
  const file = `${name}-${page.viewportSize()?.width}.png`;
  // After the slide or the sheet's rise, not during it.
  await page.waitForFunction(() => document.getAnimations().every((each) => each.playState !== "running" || each.effect?.getTiming().iterations === Infinity));
  await page.screenshot({ path: process.env.LINA_SHOTS ? `${process.env.LINA_SHOTS}/${file}` : info.outputPath(file) });
}

/**
 * The text boxes on the whole screen. The 할 일 list's quick-add field adds a to-do and talks to no one, so it is
 * counted apart: at most one other box, the chat's 메시지, and none in a to-do's detail.
 */
async function boxes(page: Page, info: TestInfo, step: string) {
  await expect(page.getByTestId("talk-loading")).toHaveCount(0);
  const all = await page.getByRole("textbox").filter({ visible: true }).count();
  const quick = await page.getByTestId("todo-quick-add").getByRole("textbox").filter({ visible: true }).count();
  const message = await page.getByRole("textbox", { name: "메시지" }).filter({ visible: true }).count();
  const detail = await page.locator("article[data-testid=screen-item]").getByRole("textbox").filter({ visible: true }).count();
  note(info, `${step}\tall=${all} message=${message} quick-add=${quick} detail=${detail}\t${new URL(page.url()).hash}`);
  expect(all - quick, `${step}: boxes besides quick-add`).toBeLessThanOrEqual(1);
  expect(all - quick, `${step}: a box that is not 메시지`).toBe(message);
  expect(detail, `${step}: boxes in the detail`).toBe(0);
}

const detailOf = (page: Page) => page.locator("article[data-testid=screen-item]");
const cardOf = (page: Page, id: string) => page.getByTestId("agent-talk").locator(`[data-testid=item-card][data-item="${id}"]`);

/** What every opened to-do reads: no field, no 대화 box, its keeper, and the way to the chat unless that chat is beside it. */
async function expectDetail(page: Page, beside: boolean, own: boolean) {
  const detail = detailOf(page);
  await expect(detail.getByTestId("item-keeper")).toHaveText("mock 챙김");
  await expect(detail.getByTestId("talk")).toHaveCount(0);
  await expect(page.getByTestId("decision-answer")).toHaveCount(0);
  await expect(detail.getByTestId("item-chat")).toHaveCount(beside ? 0 : 1);
  if (!beside) await expect(detail.getByTestId("item-chat")).toHaveText("mock와 대화 ›");
  if (own) {
    await expect(detail.getByTestId("item-due")).toBeVisible();
    await expect(page.locator("body")).not.toContainText("결정 필요");
  }
}

/** Clicks the detail's way: the chat, with the to-do's card marked and in view when the chat has one. */
async function takeWay(page: Page, info: TestInfo, id: string, hash: string, carded: boolean, step: string) {
  await detailOf(page).getByTestId("item-chat").click();
  await expect.poll(() => new URL(page.url()).hash).toBe(hash);
  await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
  await expect(detailOf(page)).toHaveCount(0);
  if (carded) {
    await expect(cardOf(page, id)).toHaveClass(/is-marked/);
    // Soft: a card out of view fails the test and the rest of the round still runs.
    await expect.soft(cardOf(page, id), `${step}: the card in view`).toBeInViewport();
  } else await expect(cardOf(page, id)).toHaveCount(0);
  await boxes(page, info, step);
}

test("each kind of to-do is opened and answered with one text box on screen", async ({ page, request }, info) => {
  test.skip(info.project.name === "wide-dark", "1280 and 390 only");
  test.setTimeout(240_000);
  const tag = info.project.name;
  const wide = tag === "wide";
  const titles = { choices: `${tag} 점심 고르기`, open: `${tag} 모임 날짜 알려 주기`, ask: `${tag} 파일 이름을 무엇으로 할까요?`, own: `${tag} 우산 챙기기` };

  await talk(request, `${tag}: 점심`);
  await talk(request, `${tag}: 모임`);
  // The clarify call waits out the question limit, then it is the person's to-do.
  await talk(request, `${tag}: 파일`);
  const due = new Date().toLocaleDateString("en-CA");
  const added = await request.post("/api/lina/work/items", { headers, data: { text: titles.own, agent: "mock", due } });
  expect(added.status()).toBe(201);

  const seeded = await items(request);
  const id = (title: string) => {
    const found = seeded.find((row) => row.title === title);
    expect(found, `seeded ${title}`).toBeTruthy();
    return found!.id;
  };
  const cases = [
    { name: "choices", id: id(titles.choices), title: titles.choices, carded: true, own: false, question: true },
    { name: "open", id: id(titles.open), title: titles.open, carded: true, own: false, question: false },
    { name: "ask", id: id(titles.ask), title: titles.ask, carded: true, own: false, question: false },
    { name: "own", id: id(titles.own), title: titles.own, carded: false, own: true, question: false },
  ];

  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");

  for (const each of cases) {
    // From the agent's chat, by the card's title.
    await page.goto("/app/#/talk/mock");
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
    await expect(page.getByTestId("talk-loading")).toHaveCount(0);
    await boxes(page, info, `${each.name} chat`);
    if (each.carded) {
      await cardOf(page, each.id).locator("button.item-card-title").click();
      await expectDetail(page, wide, each.own);
      await boxes(page, info, `${each.name} chat>detail`);
      await shot(page, info, each.name);
      if (!wide) await takeWay(page, info, each.id, `#/talk/mock?card=${each.id}`, true, `${each.name} chat>detail>way`);
    } else {
      await expect(cardOf(page, each.id)).toHaveCount(0);
      note(info, `${each.name} chat\tno card in the chat`);
    }

    // The detail by its own address, with no chat beside it: the way is drawn at both widths.
    await page.goto("about:blank");
    await page.goto(`/app/#/items/${each.id}`);
    await expectDetail(page, false, each.own);
    await boxes(page, info, `${each.name} address detail`);
    if (!each.carded) await shot(page, info, each.name);
    else await shot(page, info, `${each.name}-address`);
    await takeWay(page, info, each.id, `#/talk/mock?card=${each.id}`, each.carded, `${each.name} address detail>way`);

    // From the 할 일 view: a question's row opens the panel's chat; any other opens in place, with its way there.
    await page.goto("about:blank");
    await page.goto("/app/#/todos");
    const row = page.locator(`[data-testid=todo-row][data-id="${each.id}"]`);
    await expect(row).toBeVisible();
    if (each.own) await expect(row).not.toContainText("결정 필요");
    await boxes(page, info, `${each.name} todos`);
    await row.locator("button.row-button").click();
    if (!each.question) {
      await expect(row.getByTestId("todo-open")).toBeVisible();
      await boxes(page, info, `${each.name} todos>row open`);
      await row.getByTestId("todo-talk").click();
    }
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeVisible();
    await expect(page.getByTestId("talk-loading")).toHaveCount(0);
    await boxes(page, info, `${each.name} todos>panel chat`);
    if (each.carded) {
      await expect(cardOf(page, each.id)).toHaveClass(/is-marked/);
      await cardOf(page, each.id).locator("button.item-card-title").click();
    } else {
      // No card and no row link leads to this detail: the panel's own address.
      await page.goto(`/app/#/todos?detail=${each.id}`);
    }
    await expect.poll(() => new URL(page.url()).hash).toBe(`#/todos?detail=${each.id}`);
    await expectDetail(page, false, each.own);
    await boxes(page, info, `${each.name} todos>panel detail`);
    await shot(page, info, `${each.name}-todos`);
    await takeWay(page, info, each.id, `#/todos?${new URLSearchParams({ chat: "mock", card: each.id })}`, each.carded, `${each.name} todos>panel detail>way`);
  }

  // A to-do with choices: a tile on its chat card.
  const [choices, open, ask, own] = cases;
  await page.goto("about:blank");
  await page.goto(`/app/#/talk/mock?card=${choices.id}`);
  await cardOf(page, choices.id).locator(".item-card-tile", { hasText: "덮밥" }).click();
  await expect.poll(async () => (await item(request, choices.id)).state, { timeout: 30_000 }).toBe("done");
  const chosen = await item(request, choices.id);
  expect(chosen.todo?.answer).toBe("덮밥");
  note(info, `choices tile\tstate=${chosen.state} answer=${chosen.todo?.answer}`);
  await expect(page.getByTestId("agent-talk")).toContainText(`${tag} tile noted`, { timeout: 30_000 });
  await idle(request);
  await boxes(page, info, "choices answered");
  await shot(page, info, "choices-answered");

  // A question with no choices: the next message in the chat.
  const words = `${tag}: 여름 보고서`;
  const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
  await field.fill(words);
  await field.press("Enter");
  await expect(page.getByTestId("agent-talk")).toContainText(`${tag} message noted`, { timeout: 30_000 });
  await idle(request);
  for (const each of [ask, open, own]) {
    const now = await item(request, each.id);
    note(info, `${each.name} after the next message\tstate=${now.state} answer=${now.todo?.answer ?? "null"}`);
  }
  expect((await item(request, ask.id)).state).toBe("done");
  await boxes(page, info, "ask answered");
  await shot(page, info, "ask-answered");

  // The person's own to-do ends by its checkbox.
  await page.goto("about:blank");
  await page.goto("/app/#/todos");
  await page.locator(`[data-testid=todo-row][data-id="${own.id}"] button.item-card-mark`).click();
  await expect.poll(async () => (await item(request, own.id)).state, { timeout: 30_000 }).toBe("done");
  note(info, "own checkbox\tstate=done");
});
