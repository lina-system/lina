import { expect, test } from "@playwright/test";

// lina-app#370: at 1280 a click on a to-do card's title in the chat opens that to-do's conversation.
// At 390 the same click already does. The card is the synthetic `&cards=demo` to-do.
const APP = "/app/?source=synthetic&cards=demo#/talk/ag-1";

test("a click on a to-do's title in the chat opens its conversation", async ({ page }, info) => {
  test.skip(info.project.name === "wide-dark", "1280 and 390 only");
  await page.goto(APP);
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  const card = page.locator('[data-testid=item-card][data-item="c-todo"]');
  await card.locator("button.item-card-title").click();
  const frame = info.project.name === "phone" ? page.getByTestId("detail-frame") : page.getByTestId("card-pane");
  await expect(frame.getByTestId("screen-item")).toBeVisible();
  await expect(frame.getByTestId("talk")).toBeVisible();
  await expect(frame.getByRole("textbox", { name: "메시지" })).toBeVisible();
  expect(new URL(page.url()).hash).toBe("#/items/c-todo");
});
