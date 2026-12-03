import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, type Locator, type Page, test } from "@playwright/test";

// lina-app#388: a to-do the core raises about a goal reads the goal's title and the app's word until the agent's
// sentence is there, then the sentence; its choices read the app's labels and a tap sends the code. It runs against a
// local core with the mock model, from a checkout of lina-system/lina, seeded with tests/goal-limit.sql. The mock
// answers in order and the answer wakes the goal, so each width runs against its own core (build the app first):
//   for p in wide phone; do TMPDIR=<dir> scripts/mock-core.sh <app>/tests/goal-limit.mock.json -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/goal-limit.spec.ts --workers=1 --project='$p || exit 1; done
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const TITLE = "가계부 자동 정리";
const WAITING = `${TITLE} · 한도 도달`;
const SENTENCE = "실행을 너무 많이 깨워서 멈췄어요.";
const CODES = /\b(stopped|stuck|continue|change|stop|wakes|runs)\b/i;

test.beforeAll(() => {
  const seed = fileURLToPath(new URL("goal-limit.sql", import.meta.url));
  execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", `host=${store} user=lina dbname=lina`, "-f", seed]);
});

async function noCodes(...places: Locator[]) {
  for (const place of places) {
    const text = await place.innerText();
    expect.soft(text).not.toMatch(CODES);
    const labels = await place.locator("[aria-label]").evaluateAll((nodes) => nodes.map((node) => node.getAttribute("aria-label")).join("\n"));
    expect.soft(labels).not.toMatch(CODES);
  }
}

function seen(state: string, text: string) {
  console.log(`SEEN ${test.info().project.name} ${state}: ${JSON.stringify(text)}`);
}

async function shot(page: Page, state: string) {
  const width = page.viewportSize()?.width;
  await page.screenshot({ path: test.info().outputPath(`goal-limit-${state}-${width}.png`) });
}

test("a stopped goal's to-do reads the app's words, then the agent's sentence, and folds with the answer's label", async ({ page }) => {
  test.setTimeout(150_000);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");

  // Before the sentence.
  await page.goto("/app/#/todos");
  const row = page.getByTestId("todo-row");
  await expect(row.locator(".title")).toHaveText(WAITING, { timeout: 15_000 });
  seen("todos before", await row.innerText());
  await noCodes(row);
  await shot(page, "todos-waiting");

  await page.goto("/app/#/talk/mock");
  const card = page.getByTestId("item-card");
  const title = card.locator(".item-card-title");
  const tiles = card.locator(".item-card-tile");
  await expect(title).toHaveText(WAITING);
  await expect(tiles).toHaveText(["계속하기", "그만두기"]);
  seen("card before", await card.innerText());
  await noCodes(card);
  await shot(page, "card-waiting");

  // With the sentence, without a reload.
  await expect(title).toHaveText(SENTENCE, { timeout: 60_000 });
  await expect(tiles).toHaveText(["계속하기", "그만두기"]);
  seen("card sentence", await card.innerText());
  await noCodes(card);
  await shot(page, "card-sentence");

  await page.goto("/app/#/todos");
  await expect(row.locator(".title")).toHaveText(SENTENCE);
  seen("todos sentence", await row.innerText());
  await noCodes(row);
  await shot(page, "todos-sentence");

  // Its detail.
  await page.goto("/app/#/talk/mock");
  await title.click();
  const detail = page.getByTestId("screen-item");
  await expect(detail.locator(".detail-title")).toHaveText(`${TITLE} › ${SENTENCE}`);
  // No choices and no talk box: its keeper, and the way to the chat unless that chat is beside it (lina-app#386).
  await expect(detail.getByTestId("item-keeper")).toHaveText("mock 챙김");
  const way = detail.getByTestId("item-chat");
  const beside = test.info().project.name === "wide";
  await expect(way).toHaveCount(beside ? 0 : 1);
  if (!beside) await expect(way).toHaveText("mock와 대화 ›");
  await expect(page.getByTestId("decision-answer")).toHaveCount(0);
  await expect(detail.locator(".choice")).toHaveCount(0);
  await expect(detail.getByTestId("talk")).toHaveCount(0);
  seen("detail", await detail.innerText());
  await noCodes(detail);
  await shot(page, "detail");
  // The labelled pane or sheet that holds the detail is named without a code either.
  const region = page.locator("[aria-label]").filter({ has: detail });
  await expect(region).not.toHaveCount(0);
  const names = await region.evaluateAll((nodes) => nodes.map((node) => node.getAttribute("aria-label") ?? ""));
  seen("detail region", names.join(" | "));
  for (const name of names) expect.soft(name).not.toMatch(CODES);

  // Its card page, opened by its row in 수신함.
  await page.goto("/app/#/talk/mock");
  const id = await card.getAttribute("data-item");
  expect(id).toBeTruthy();
  await page.goto("/app/#/inbox");
  await page.locator(`a[href="#/cards/${id}"]`).click();
  await expect(page).toHaveURL(new RegExp(`#/cards/${id}$`));
  const cardPage = page.getByTestId("screen-card");
  await expect(cardPage.locator(".detail-title")).toHaveText(SENTENCE);
  const choices = cardPage.getByTestId("decision-answer").locator(".choice");
  await expect(choices).toHaveText([/^계속하기\s*추천$/, "그만두기"]);
  await expect(choices.nth(0)).toHaveAttribute("aria-label", "계속하기 · 추천");
  await expect(choices.nth(1)).toHaveAttribute("aria-label", "그만두기");
  seen("card page", await cardPage.innerText());
  const cardNames = await page.locator("[aria-label]").evaluateAll((nodes) => nodes.map((node) => node.getAttribute("aria-label")));
  seen("card page labels", cardNames.join(" | "));
  await noCodes(page.locator("body"));
  // The sheet rises and the row's selection fades in: take the picture once both have settled.
  await page.evaluate(() => Promise.all(document.getAnimations().filter((each) => each.effect?.getTiming().iterations !== Infinity).map((each) => each.finished.catch(() => null))));
  await shot(page, "card-page");

  // The tap sends the code.
  await page.goto("/app/#/talk/mock");
  await page.reload();
  await expect(title).toHaveText(SENTENCE);
  const sent = page.waitForRequest((request) => request.method() === "POST" && request.url().includes("/api/lina/") && (request.postData() ?? "").includes("continue"));
  await tiles.filter({ hasText: "계속하기" }).click();
  const request = await sent;
  seen("request", `${new URL(request.url()).pathname} ${request.postData()}`);

  const fold = async (state: string) => {
    await expect(card).toHaveClass(/is-folded/, { timeout: 30_000 });
    await expect(card.locator(".item-card-text")).toHaveText(`${SENTENCE} · 계속하기`);
    await expect(tiles).toHaveCount(0);
    seen(state, await card.innerText());
    await noCodes(card);
  };
  await fold("fold before reload");
  await shot(page, "fold");
  await page.reload();
  await fold("fold after reload");
  await shot(page, "fold-reload");
});
