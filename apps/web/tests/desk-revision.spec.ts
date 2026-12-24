import { expect, test } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

test("an earlier version keeps its address over Back and a reload, and a missing one never shows the current file (lina#1669)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), revision = /take-1\.txt\?commit=/;
  await file.getByRole("button", { name: "v1", exact: true }).click();
  await file.getByRole("link", { name: "v1 열기", exact: true }).click();
  await expect(page).toHaveURL(revision);
  await expect(file).toContainText("vocal -2 dB");
  await expect(file).not.toContainText("drums +1 dB");
  await page.reload();
  await expect(file).toContainText("vocal -2 dB");
  await expect(file.getByTestId("version-line")).toContainText("v1");
  await page.evaluate(() => { window.location.hash = "#/goals/G1"; });
  await expect(file).toHaveCount(0);
  await page.goBack();
  await expect(page).toHaveURL(revision);
  await expect(file).toContainText("vocal -2 dB");
  await file.getByRole("link", { name: "최신 보기", exact: true }).click();
  await expect(page).toHaveURL(/take-1\.txt$/);
  await expect(file).toContainText("drums +1 dB");
  await expect(file.getByRole("button", { name: "v3 현재", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(file.getByTestId("version-diff")).toHaveCount(0);
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt?commit=gone", "&desk=versions");
  await expect(file).toContainText("찾을 수 없음");
  await expect(file).not.toContainText("take 1");
});
