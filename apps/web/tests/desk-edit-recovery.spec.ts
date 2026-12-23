import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test("an unsaved edit survives a visit to a goal, a reload warns first, and one save makes one version (lina#2497)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), draft = file.getByLabel("텍스트 편집");
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill("my own line");
  await page.evaluate(() => { window.location.hash = "#/goals/G1"; });
  await expect(file).toHaveCount(0);
  await page.goBack();
  await expect(draft).toHaveValue("my own line");
  await page.screenshot({ path: info.outputPath("returned.png") });
  await file.getByRole("button", { name: "저장", exact: true }).click();
  await expect(file.getByRole("button", { name: "v4 현재", exact: true })).toBeVisible();
  await expect(draft).toHaveCount(0);
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill("lost by a reload");
  const asked = page.waitForEvent("dialog"), reload = page.reload(), dialog = await asked;
  expect(dialog.type()).toBe("beforeunload");
  await dialog.accept();
  await reload;
  await expect(file.getByRole("button", { name: "편집", exact: true })).toBeVisible();
});

test("line numbers stay level with wrapped lines, and typing at the end of a long text keeps the caret in view", async ({ page }) => {
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), draft = file.getByLabel("텍스트 편집");
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill([...Array.from({ length: 60 }, (_, i) => `${i} ${"긴 줄 a-long-word/".repeat(i % 3 * 12)}`), "\tend"].join("\n"));
  const lines = draft.locator("xpath=../ol/li");
  await expect(lines).toHaveCount(61);
  const heights = () => draft.evaluate((el) => {
    const list = el.parentElement!.querySelector("ol")!;
    el.style.height = "0"; // a textarea's scrollHeight is never less than its own height
    const typed = el.scrollHeight;
    el.style.height = "";
    return { typed, numbered: list.scrollHeight, wraps: list.children[2].getBoundingClientRect().height > list.children[0].getBoundingClientRect().height };
  });
  const seen = await heights();
  expect(seen.wraps).toBe(true);
  expect(Math.abs(seen.typed - seen.numbered)).toBeLessThanOrEqual(1);
  await draft.press("ControlOrMeta+End");
  await draft.press("End");
  await page.keyboard.type("\nlast");
  await expect(lines).toHaveCount(62);
  await expect(lines.last()).toBeInViewport();
});
