import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, type Locator, type Page, test } from "@playwright/test";

// lina-app#508: the keep and change choices of a to-do a goal's end opened for an agent's decision read 그대로 두기 and
// 바꾸기 on its card, and its detail tells the answer in them, never the codes. It runs against a local core with the
// mock model, from a checkout of lina-system/lina, seeded with tests/decision-choice.sql. The tap on 그대로 두기 ends the
// to-do, so each width runs against its own core (build the app first):
//   for p in wide phone; do TMPDIR=<dir> scripts/mock-core.sh -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/decision-choice.spec.ts --workers=1 --project='$p || exit 1; done
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const TODO = "50800000-0000-4000-8000-000000000509";
const TITLE = "카드사 두 곳만 연결함";
const CODES = /\b(keep|change)\b/i;

test.beforeAll(() => {
  const seed = fileURLToPath(new URL("decision-choice.sql", import.meta.url));
  execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", `host=${store} user=lina dbname=lina`, "-f", seed]);
});

async function noCodes(...places: Locator[]) {
  for (const place of places) {
    expect.soft(await place.innerText()).not.toMatch(CODES);
    const labels = await place.locator("[aria-label]").evaluateAll((nodes) => nodes.map((node) => node.getAttribute("aria-label")).join("\n"));
    expect.soft(labels).not.toMatch(CODES);
  }
}

function seen(state: string, text: string) {
  console.log(`SEEN ${test.info().project.name} ${state}: ${JSON.stringify(text)}`);
}

async function shot(page: Page, state: string) {
  await page.screenshot({ path: test.info().outputPath(`decision-${state}-${page.viewportSize()?.width}.png`) });
}

test("a goal-end decision's choices read the app's words on its row, its detail and its card, and a tap sends keep", async ({ page }) => {
  test.setTimeout(120_000);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");

  await page.goto("/app/#/todos");
  const row = page.getByTestId("todo-row");
  await expect(row.locator(".title")).toHaveText(TITLE, { timeout: 30_000 });
  seen("row", await row.innerText());
  await noCodes(row);
  await shot(page, "row");

  await page.goto("/app/#/talk/mock");
  const card = page.getByTestId("item-card");
  const tiles = card.locator(".item-card-tile");
  await expect(card.locator(".item-card-title")).toHaveText(TITLE, { timeout: 30_000 });
  await expect(tiles).toHaveText(["그대로 두기", "바꾸기"]);
  seen("card", await card.innerText());
  await noCodes(card);
  await shot(page, "card");

  // Its detail draws no choices (the card answers it), and holds no code before the answer.
  await page.goto(`/app/#/items/${TODO}`);
  const detail = page.getByTestId("screen-item");
  await expect(detail.locator(".detail-title")).toHaveText(`가계부 자동 정리 › ${TITLE}`, { timeout: 30_000 });
  await expect(detail.locator(".choice")).toHaveCount(0);
  seen("detail open", await detail.innerText());
  await noCodes(detail);
  await page.goto("/app/#/talk/mock");

  const sent = page.waitForRequest((request) => request.method() === "POST" && request.url().includes("/api/lina/") && (request.postData() ?? "").includes("keep"));
  await tiles.filter({ hasText: "그대로 두기" }).click();
  const request = await sent;
  seen("request", `${new URL(request.url()).pathname} ${request.postData()}`);
  await expect(card).toHaveClass(/is-folded/, { timeout: 30_000 });
  await expect(card.locator(".item-card-text")).toHaveText(`${TITLE} · 그대로 두기`);
  seen("fold", await card.innerText());
  await noCodes(card);

  // Its detail tells the answer in the app's word.
  await page.goto(`/app/#/items/${TODO}`);
  const told = detail.getByRole("listitem").filter({ hasText: `${TITLE} · 그대로 두기` });
  await expect(told).toHaveCount(1, { timeout: 30_000 });
  await told.scrollIntoViewIfNeeded();
  seen("detail answered", await detail.innerText());
  await noCodes(detail);
  await shot(page, "detail");
});
