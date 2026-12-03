import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { expect, type Locator, type Page, test } from "@playwright/test";

// lina-app#394: a goal's and a task's stored title with Latin words is drawn as stored, never 제목 없음: on its chat
// cards, its 할 일 rows, its details and the pinned bar, before and after a reload. It runs against a local core with the
// mock model, from a checkout of lina-system/lina, seeded with tests/stored-title.sql. The core asks the model nothing,
// so it needs no script file; each width runs against its own core (build the app first):
//   for p in wide phone; do TMPDIR=<dir> scripts/mock-core.sh -- sh -c 'cd <app> && LINA_STORE=$(ls -d "$TMPDIR"/mock-core.*) npx playwright test tests/stored-title.spec.ts --workers=1 --project='$p || exit 1; done
const token = process.env.LINA_APP_TOKEN;
const store = process.env.LINA_STORE;
test.skip(!token || !store, "needs a local core with the mock model (LINA_APP_TOKEN, LINA_STORE)");
test.use({ serviceWorkers: "block" });

const UNTITLED = "제목 없음";
const id = (kind: 1 | 2 | 3, i: number) => `00000000-0000-4000-8000-0000000000${kind}${i}`;
const GOALS = ["ISRC/UPC 발급 방법 조사", "API 문서 정리", "Release notes draft"].map((title, index) => ({
  title,
  // The stuck goal's to-do reads its goal's title and the state's word.
  ask: `${title} · 문제 생김`,
  goal: id(1, index + 1),
  task: id(2, index + 1),
  todo: id(3, index + 1),
}));

test.beforeAll(() => {
  const seed = fileURLToPath(new URL("stored-title.sql", import.meta.url));
  execFileSync("psql", ["-Xq", "-v", "ON_ERROR_STOP=1", `host=${store} user=lina dbname=lina`, "-f", seed]);
});

async function reads(state: string, element: Locator, text: string) {
  await expect(element).toBeVisible({ timeout: 15_000 });
  await expect(element).toHaveText(text);
  console.log(`SEEN ${test.info().project.name} ${state}: ${JSON.stringify(await element.innerText())}`);
}

async function shot(page: Page, state: string) {
  const width = page.viewportSize()?.width;
  await page.evaluate(() => Promise.all(document.getAnimations().filter((each) => each.effect?.getTiming().iterations !== Infinity).map((each) => each.finished.catch(() => null))));
  await page.screenshot({ path: test.info().outputPath(`stored-title-${state}-${width}.png`) });
}

/** Reads a screen, then reloads it and reads it again; neither read may say 제목 없음 anywhere. */
async function twice(page: Page, state: string, read: (state: string) => Promise<void>) {
  for (const when of ["before", "after"]) {
    if (when === "after") await page.reload();
    await read(`${state} ${when} reload`);
    await expect(page.locator("body")).not.toContainText(UNTITLED);
    await shot(page, `${state}-${when}`.replaceAll(" ", "-"));
  }
}

test("a goal's and a task's stored title is drawn as stored, before and after a reload", async ({ page }) => {
  test.setTimeout(240_000);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");

  await page.goto("/app/#/todos");
  await twice(page, "todos", async (state) => {
    for (const each of GOALS) {
      const row = page.locator(`[data-testid="todo-row"][data-id="${each.todo}"]`);
      await reads(`${state} row title`, row.locator(".title"), each.ask);
      await reads(`${state} row goal tag`, row.locator(".todo-goal"), each.title);
      await reads(`${state} goal row`, page.locator(`[data-testid="goal-row"][data-id="${each.goal}"] .title`), each.title);
    }
  });

  const cardTitle = (item: string) => page.locator(`[data-testid="item-card"][data-item="${item}"] .item-card-title`);
  await page.goto("/app/#/talk/mock");
  await twice(page, "chat", async (state) => {
    for (const each of GOALS) {
      await reads(`${state} goal card`, cardTitle(each.goal), each.title);
      await reads(`${state} task card`, cardTitle(each.task), each.title);
      await reads(`${state} to-do card`, cardTitle(each.todo), each.ask);
    }
  });

  await twice(page, "pinned", async (state) => {
    const bar = page.getByTestId("pinned-bar");
    await bar.locator("summary").click();
    await expect(bar.locator("li button")).toHaveCount(GOALS.length);
    for (const each of GOALS) await reads(`${state} line`, bar.getByRole("button", { name: each.ask, exact: true }), each.ask);
  });

  // Each detail, opened by the title on its card in the chat.
  const open = async (item: string) => {
    await page.goto("/app/#/talk/mock");
    await cardTitle(item).click();
  };
  for (const [index, each] of GOALS.entries()) {
    const n = index + 1;
    const goal = page.getByTestId("screen-goal");
    await open(each.goal);
    await twice(page, `goal-detail-${n}`, async (state) => {
      await reads(`${state} head`, goal.locator(".detail-title"), each.title);
      await reads(`${state} task row`, goal.getByTestId("row").locator(".title"), each.title);
    });

    // The task's card page, by its row in the goal's detail.
    await goal.getByTestId("row").locator("a").click();
    const taskPage = page.getByTestId("screen-card");
    await twice(page, `task-page-${n}`, async (state) => {
      await reads(`${state} head`, taskPage.locator(".detail-title"), each.title);
    });

    // The task's and the to-do's detail head: the goal's title, then their own.
    const item = page.getByTestId("screen-item");
    await open(each.task);
    await twice(page, `task-detail-${n}`, async (state) => {
      await reads(`${state} head`, item.locator(".detail-title"), `${each.title} › ${each.title}`);
    });
    await open(each.todo);
    await twice(page, `todo-detail-${n}`, async (state) => {
      await reads(`${state} head`, item.locator(".detail-title"), `${each.title} › ${each.ask}`);
    });
  }
});
