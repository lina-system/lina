import { expect, test } from "@playwright/test";
import { gotoSynthetic, phoneViewport, settledAnimations } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

const QUESTION = "T12";
const PLACES = [["chat", "#/talk/ag-3"], ["todos", "#/todos"], ["detail", `#/items/${QUESTION}`]] as const;

for (const [place, hash] of PLACES) test(`a question without options is answered in its own field: ${place} (lina#2926)`, async ({ page }, info) => {
  await gotoSynthetic(page, hash, "&todos=list");
  const at = place === "chat" ? page.getByTestId("agent-talk").locator(`.item-card[data-item="${QUESTION}"]`)
    : place === "todos" ? page.locator(`[data-testid=todo-row][data-id="${QUESTION}"]`) : page.getByTestId("screen-item");
  if (place === "todos") await at.locator(".todo-decision").click();
  const field = at.getByRole("textbox", { name: "답 달기" }), send = at.getByRole("button", { name: "답하기" });
  await field.scrollIntoViewIfNeeded();
  await settledAnimations(page);
  const [box, button, pane] = [(await field.boundingBox())!, (await send.boundingBox())!, (await at.boundingBox())!];
  // One line: the field takes the room and its button stands beside it, inside the card.
  expect(Math.abs(box.y + box.height / 2 - (button.y + button.height / 2))).toBeLessThanOrEqual(1);
  expect(box.width).toBeGreaterThan(160);
  expect(button.x + button.width).toBeLessThanOrEqual(pane.x + pane.width + 0.5);
  if (phoneViewport(page)) for (const { height } of [box, button]) expect(height).toBeGreaterThanOrEqual(44);
  await page.screenshot({ path: info.outputPath(`own-answer-${place}.png`) });
  await field.fill("배송, 환불, 교환");
  await page.screenshot({ path: info.outputPath(`own-answer-${place}-typed.png`) });
  await field.press("Enter");
  await expect(field).toHaveCount(0);
  const row = await page.evaluate((id) => (window as unknown as { __linaScene: { rows: { id: string; todo?: { answer: string } }[] } }).__linaScene.rows.find((each) => each.id === id)!, QUESTION);
  expect(row.todo!.answer).toBe("배송, 환불, 교환");
});

test("a goal that is held back leads from the list and its page to the judgements it waits for (lina#2926)", async ({ page }, info) => {
  await gotoSynthetic(page, "#/talk", "&todos=list");
  const row = page.locator('.goal-row[data-goal="G12"]');
  await expect(row.locator(".state-pill")).toHaveText("결정 대기");
  await row.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath("held-list.png") });
  await row.locator("a").click();
  const held = page.getByTestId("thread-held");
  await expect(held).toContainText("답을 기다리는 판단 1개");
  await settledAnimations(page);
  await page.screenshot({ path: info.outputPath("held-page.png") });
  await held.click();
  await expect(page).toHaveURL(/#\/todos$/);
  await expect(page.locator(`[data-testid=todo-row][data-id="${QUESTION}"]`).getByTestId("todo-kind")).toHaveText("판단");
});
