import { expect, test, type Page } from "@playwright/test";

// The screenshots of lina-app#514 (docs/pr/514-<state>-<width>.png): the chat list and the sidebar, in each state, at
// 1280x800 and 390x844 on the synthetic scene, light. It writes nothing unless it is asked to:
//   LINA_PR_SCREENS=1 npx playwright test tests/pr-514-screens.spec.ts
// In the dark project the files go to the test's own output folder (test-results), to be looked at and not kept.
const ASK = process.env.LINA_PR_SCREENS === "1";
const LIST = "/app/?source=synthetic&chats=demo";
const CHAT = "/app/?source=synthetic&chats=demo&cards=demo&reports=demo#/talk/ag-1";

test.skip(!ASK, "set LINA_PR_SCREENS=1 to write the screenshots");

async function settled(page: Page): Promise<void> {
  await page.evaluate(() => Promise.all(document.getAnimations().filter((each) => each.effect?.getComputedTiming().endTime !== Infinity).map((each) => each.finished.catch(() => undefined))));
  await page.waitForTimeout(250);
}

function shooter(page: Page, project: string, outputPath: (name: string) => string) {
  const width = project === "phone" ? 390 : 1280;
  return async (state: string) => {
    await settled(page);
    const path = project === "wide-dark" ? outputPath(`514-${state}-${width}-dark.png`) : `docs/pr/514-${state}-${width}.png`;
    await page.screenshot({ path, animations: "disabled" });
  };
}

test("the screenshots of the chat list and the sidebar", async ({ page }, info) => {
  const phone = info.project.name === "phone";
  const shoot = shooter(page, info.project.name, (name) => info.outputPath(name));
  const side = page.getByTestId("side-panel");

  // The first screen: a phone's list alone, a wide window's list and the chat of the agent set as lina_agent.
  await page.goto(`${LIST}#/talk`);
  await expect(page.getByTestId("nav-talk-0")).toBeVisible();
  if (!phone) await expect(page.getByTestId("agent-talk")).toBeVisible();
  await shoot("list");

  // The search palette over the list.
  await page.getByTestId("chat-search").click();
  await expect(page.getByTestId("search-palette")).toBeVisible();
  await page.getByTestId("search-palette").getByRole("textbox", { name: "검색" }).fill("정리");
  await expect(page.getByTestId("search-row").first()).toBeVisible();
  await shoot("search");
  await page.getByTestId("search-close").click();

  // The bell's list over the chat list.
  await page.getByTestId("bell").click();
  await expect(page.getByTestId("notices")).toBeVisible();
  await shoot("bell");

  // The agent's page, the item opened from a card, the activity and a report, each in the sidebar (a sheet on a phone).
  await page.goto(CHAT);
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await page.getByTestId("talk-panel").click();
  await expect(side.getByTestId("side-agent")).toBeVisible();
  await shoot("agent-page");
  if (phone) {
    const grab = (await page.getByTestId("side-grab").boundingBox())!;
    await page.mouse.move(grab.x + grab.width / 2, grab.y + grab.height / 2);
    await page.mouse.down();
    await page.mouse.move(grab.x + grab.width / 2, grab.y - 300, { steps: 8 });
    await page.mouse.up();
    await expect(side).toHaveAttribute("data-height", "full");
    await shoot("sheet-full");
  }

  await page.goto(CHAT);
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await page.locator('[data-testid=item-card][data-item="G7"]').getByRole("button", { name: "가족 사진첩 정리" }).click();
  await expect(side.getByTestId("side-title")).toHaveText("목표");
  await expect(side.getByTestId("side-back")).toBeVisible();
  await shoot("item");

  await page.goto(CHAT);
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await page.getByTestId("doing-line").click();
  await expect(side.getByTestId("side-activity")).toBeVisible();
  await shoot("activity");

  await page.goto(CHAT);
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await page.getByTestId("agent-talk").getByTestId("report-card").first().click();
  await expect(side.getByTestId("side-title")).toHaveText("보고서");
  await expect(side.getByRole("heading", { level: 1 })).toBeVisible();
  await shoot("report");
});
