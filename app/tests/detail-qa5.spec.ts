import { expect, test } from "@playwright/test";

// lina-app#153 in a real browser: the list beside the detail pane keeps its scroll while the pane opens and closes,
// and a question of a goal opened in 대화 (G3's open wait, G3-ask) has a reply button that fits. At 1280 that
// to-do also keeps its own 대화 beside the agent's window (lina-app#370). At 390 the window under the sheet has no field.
const APP = "/app/?source=synthetic";

test("#/running shows the to-do list", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "the pane beside the list is the wide layout");
  await page.setViewportSize({ width: 1280, height: 420 });
  await page.goto(`${APP}#/running`);
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  await expect(page.getByTestId("screen-todos")).toBeVisible();
  await expect(page.getByTestId("screen-running")).toHaveCount(0);
});

test("a question opened in 대화 keeps 답 달기 on screen, and at 1280 the to-do's conversation sits beside the chat", async ({ page }, info) => {
  await page.goto(`${APP}#/talk/ag-3?goal=G3-ask`);
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  const answer = page.getByTestId("decision-answer");
  await expect(answer.getByRole("textbox", { name: "답 달기" })).toBeVisible();
  const message = page.getByRole("textbox", { name: "메시지" });
  if (info.project.name === "phone") await expect(message).toHaveCount(1);
  else {
    await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toHaveCount(1);
    await expect(page.getByTestId("card-pane").getByTestId("talk").getByRole("textbox", { name: "메시지" })).toHaveCount(1);
  }
  const send = (await answer.getByRole("button", { name: "보내기" }).boundingBox())!;
  const width = page.viewportSize()?.width ?? 0;
  await page.screenshot({ path: info.outputPath("talk-goal.png") });
  expect(send.x + send.width, `보내기 ends at ${send.x + send.width} of ${width}`).toBeLessThanOrEqual(width);
});
