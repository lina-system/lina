import { expect, test, type Locator } from "@playwright/test";
import { gotoSynthetic, onTop } from "./helpers";

// A message that got no answer stays in the thread, marked not sent, and sending it again posts it once (lina#32).
// The synthetic scene's `&talk=lost` drops the first send on the way, and `&talk=arrived` takes it in full and gives the page no answer, as a dropped link does.
// Runs at the desktop widths and on the phone (the projects wide, wide-dark and phone).
const rectOf = (target: Locator) => target.evaluate((el) => { const { left, right, top, bottom, height } = el.getBoundingClientRect(); return { left, right, top, bottom, height }; });
const SENT = "오늘 어디까지 했어요?";

test("a send nobody answered stays marked not sent, and sending it again shows one message with its reply", async ({ page }, info) => {
  await gotoSynthetic(page, "#/talk/ag-1", "&talk=lost");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" }), composer = talk.locator(".agent-talk-form");
  const unsent = talk.locator("[data-testid=talk-mine][data-state=unsent]"), asked = talk.getByTestId("talk-mine").filter({ hasText: SENT });

  await field.fill(SENT);
  await field.press("Enter");
  await expect(unsent).toHaveCount(1);
  await expect(unsent).toContainText(SENT);
  await expect(unsent).toHaveAccessibleName("보내지 못한 메시지");
  await expect(unsent.getByText("보내지 못함")).toBeVisible();
  const again = unsent.getByRole("button", { name: "다시 보내기" });
  await expect(again).toBeVisible();
  await expect(field).toHaveValue("");
  await expect(field).toBeEditable();
  await expect(talk.getByTestId("write-error")).toHaveCount(0);

  const mark = await rectOf(unsent.locator(".talk-bubble")), button = await rectOf(again), now = await rectOf(composer);
  expect(button.height).toBeGreaterThanOrEqual(44);
  expect(button.bottom).toBeLessThanOrEqual(now.top);
  expect(mark.right).toBeLessThanOrEqual(page.viewportSize()!.width);
  expect(await onTop(page, "[data-testid=talk-resend]")).toBe(true);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
  await page.screenshot({ path: info.outputPath(`unsent-${info.project.name}.png`) });

  await again.click();
  await expect(unsent).toHaveCount(0);
  await expect(asked).toHaveCount(1);
  await expect(talk.getByTestId("talk-reply").last()).toContainText("알려 드릴게요.", { timeout: 10_000 });
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect(talk.getByTestId("talk-live")).toHaveCount(0);
  await expect(talk.getByTestId("write-error")).toHaveCount(0);
  await page.screenshot({ path: info.outputPath(`sent-again-${info.project.name}.png`) });
});

test("no delivery line stands under a sent message: only a send nobody answered is marked", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill(SENT);
  await field.press("Enter");
  const asked = talk.getByTestId("talk-mine").filter({ hasText: SENT });
  await expect(talk.getByTestId("talk-reply").last()).toContainText("알려 드릴게요.", { timeout: 10_000 });
  await expect(asked).toHaveCount(1);
  await expect(asked).not.toHaveAttribute("data-state", /./);
  await expect(asked.locator("> *")).toHaveCount(1);
  await expect(talk.getByTestId("talk-unsent")).toHaveCount(0);
  await expect(talk.getByTestId("talk-resend")).toHaveCount(0);
});

test("a send nobody answered that the core had taken is found in the history: one message, its reply, no mark and no button", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1", "&talk=arrived");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill(SENT);
  await field.press("Enter");
  await expect(talk.getByTestId("talk-reply").last()).toContainText("알려 드릴게요.", { timeout: 10_000 });
  await expect(talk.getByTestId("talk-mine").filter({ hasText: SENT })).toHaveCount(1);
  await expect(talk.getByTestId("talk-reply")).toHaveCount(2);
  await expect(talk.locator("[data-testid=talk-mine][data-state=unsent]")).toHaveCount(0);
  await expect(talk.getByTestId("talk-resend")).toHaveCount(0);
  await expect(talk.getByTestId("write-error")).toHaveCount(0);
  await expect(field).toHaveValue("");
});
