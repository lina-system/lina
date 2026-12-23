import { expect, test } from "@playwright/test";
import { findClippedText, gotoSynthetic, phoneViewport } from "./helpers";

test("an agent's notebook shares the detail frame and prepares a request in the same chat", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1");
  const field = page.getByRole("textbox", { name: "메시지", exact: true });
  await field.fill("Draft");
  await page.getByTestId("talk-panel").click();
  const side = page.getByTestId("side-panel");
  await side.getByRole("button", { name: "실험 노트" }).click();
  await expect(side).toHaveAttribute("data-form", phoneViewport(page) ? "page" : "aside");
  const ideas = side.getByRole("list", { name: "실험 노트" });
  await expect(ideas.getByRole("button")).toHaveCount(3);
  expect(await findClippedText(side)).toEqual([]);
  await ideas.getByText("이미지 크기 줄이기").click();
  await expect(side).toHaveCount(1);
  await expect(side.getByRole("listitem")).toHaveText([/첫 화면 3초/, /새 압축 방식 지원.*첫 화면 2초/]);
  expect(await findClippedText(side)).toEqual([]);
  await side.getByTestId("side-back").click();
  await ideas.getByText("주간 묶음 발송").click();
  await side.getByRole("button", { name: "다시 열기" }).click();
  await expect(side).toHaveCount(0);
  await expect(field).toHaveValue(/다시 열어 줘.*000000000002/);
  await expect(field).toBeFocused();
  await page.locator(".agent-talk-form").getByRole("button", { name: "취소", exact: true }).click();
  await expect(field).toHaveValue("Draft");
});

test("the activity and the notes fit a panel 320 px wide", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 844 });
  for (const [route, content] of [["activity", ".side-activity"], ["notebook", ".note-list"], ["notebook/00000000-0000-4000-8000-000000000001", ".note-page"]]) {
    await gotoSynthetic(page, `#/talk/ag-1/${route}`);
    const shown = page.locator(content);
    await expect(shown).toBeVisible();
    expect(await shown.evaluate((el) => el.scrollWidth - el.clientWidth), route).toBe(0);
    expect(await findClippedText(shown), route).toEqual([]);
  }
});
