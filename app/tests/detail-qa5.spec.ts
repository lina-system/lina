import { expect, test } from "@playwright/test";

// lina-app#153 in a real browser: the list beside the detail pane keeps its scroll while the pane opens and closes,
// and a question of a goal opened in 대화 (G3's open wait, G3-ask) has no answer field and no 대화 box of its own
// (lina-app#386). It opens in ag-3's sidebar (a sheet at 390) over its chat: one 메시지 field, and no way to the chat is drawn (lina-app#514).
const APP = "/app/?source=synthetic";

test("a question opened in 대화 has no answer field and no 대화 box of its own", async ({ page }, info) => {
  await page.goto(`${APP}#/talk/ag-3?goal=G3-ask`);
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  await expect(page.getByTestId("item-keeper")).toHaveText(/ 챙김$/);
  await expect(page.getByTestId("decision-answer")).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: "답 달기" })).toHaveCount(0);
  await expect(page.getByTestId("talk")).toHaveCount(0);
  const message = page.getByRole("textbox", { name: "메시지" });
  const way = page.getByTestId("item-chat");
  await page.screenshot({ path: info.outputPath("talk-goal.png") });
  // The chat stays put under the sidebar or the sheet: its one 메시지 field is the only one, and no way to the chat is drawn.
  await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toHaveCount(1);
  await expect(message).toHaveCount(1);
  await expect(way).toHaveCount(0);
});
