import { expect, test } from "@playwright/test";

const APP = "/app/?source=synthetic#/talk/ag-1";

test("중단됨 stands under the person's bubble, which keeps its right edge", async ({ page }) => {
  await page.goto(APP);
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-mine").first()).toBeVisible();
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill("멈춰 주세요");
  await field.press("Enter");
  await talk.getByTestId("talk-live").waitFor({ timeout: 5_000 });
  await talk.getByRole("button", { name: "중단" }).click();
  const stoppedRow = talk.locator("[data-testid=talk-mine]:has([data-testid=talk-stopped-turn])");
  const heldRow = talk.locator("[data-testid=talk-mine]:not(:has([data-testid=talk-stopped-turn]))").first();
  await expect(stoppedRow.getByTestId("talk-stopped-turn")).toHaveText("중단됨");
  const bubble = (await stoppedRow.locator(".talk-bubble").boundingBox())!;
  const mark = (await stoppedRow.getByTestId("talk-stopped-turn").boundingBox())!;
  const held = (await heldRow.locator(".talk-bubble").boundingBox())!;
  expect(mark.y).toBeGreaterThanOrEqual(bubble.y + bubble.height - 1);
  expect(Math.abs(bubble.x + bubble.width - (held.x + held.width))).toBeLessThanOrEqual(1);
});
