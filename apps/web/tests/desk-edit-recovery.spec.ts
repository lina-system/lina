import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test("an unsaved edit survives a visit to a goal, a reload warns first, and one save makes one version (lina#2497)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), draft = file.getByLabel("내 초안");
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
