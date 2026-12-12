import { expect, test, type Locator, type Page } from "@playwright/test";
import { gotoSynthetic } from "./helpers";

// Pictures and @ references in the write field and in the thread (lina#91), on the synthetic scene with its fixture message
// (`&attached=demo`), at the desktop widths and on the phone (the projects wide, wide-dark and phone).
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAGElEQVQYV2NkYPhfz0AEYBxVSF+FABJADveWkH6oAAAAAElFTkSuQmCC", "base64");
const FILE = "docs/release-notes.md";

const drawnImage = (image: Locator) => expect.poll(() => image.evaluate((el: HTMLImageElement) => el.complete && el.naturalWidth > 0)).toBe(true);
const rectOf = (target: Locator) => target.evaluate((el) => { const { left, right, top, bottom } = el.getBoundingClientRect(); return { left, right, top, bottom }; });

async function pick(page: Page, name = "화면.png") {
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "사진 붙이기" }).click();
  await (await chooser).setFiles({ name, mimeType: "image/png", buffer: PNG });
}

test.describe("pictures and @ in the write field", () => {
  test("a picture from the picker shows a preview inside the composer, @ names a file, and the sent message shows both in the thread", async ({ page }) => {
    await gotoSynthetic(page, "#/talk/ag-1", "&attached=demo");
    const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" }), composer = talk.locator(".agent-talk-form");

    await pick(page);
    const preview = talk.getByTestId("attach-picture");
    await expect(preview).toHaveCount(1);
    await drawnImage(preview.getByRole("img", { name: "사진 1" }));
    await expect(preview.getByRole("button", { name: "사진 1 빼기" })).toBeVisible();
    const row = await rectOf(talk.getByTestId("attach-row")), box = await rectOf(composer), input = await rectOf(field);
    expect(row.left).toBeGreaterThanOrEqual(box.left);
    expect(row.right).toBeLessThanOrEqual(box.right);
    expect(row.top).toBeGreaterThanOrEqual(box.top);
    expect(row.bottom).toBeLessThanOrEqual(input.top + 1);

    await field.fill("@");
    const list = talk.getByTestId("mention-list");
    await expect(list.getByRole("option")).toHaveCount(6);
    const open = await rectOf(list), now = await rectOf(composer), width = page.viewportSize()!.width;
    expect(open.bottom).toBeLessThanOrEqual(now.top);
    expect(open.left).toBeGreaterThanOrEqual(0);
    expect(open.right).toBeLessThanOrEqual(width);
    await field.press("Escape");
    await expect(list).toHaveCount(0);

    await field.fill("@release");
    await list.getByRole("option", { name: FILE }).click();
    await expect(talk.getByTestId("attach-chip")).toHaveText(FILE);
    await expect(field).toHaveValue("");
    await expect(list).toHaveCount(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

    await field.fill("이 파일 봐 주세요");
    await talk.getByRole("button", { name: "보내기" }).click();
    await expect(talk.getByTestId("attach-row")).toHaveCount(0);
    const mine = talk.getByTestId("talk-mine").filter({ hasText: "이 파일 봐 주세요" });
    await drawnImage(mine.getByTestId("talk-picture"));
    await expect(mine.getByTestId("talk-chip")).toHaveText(FILE);
    const sent = await rectOf(mine.getByTestId("talk-picture")), now2 = await rectOf(composer);
    expect(sent.bottom).toBeLessThanOrEqual(now2.top);
    await expect(talk.getByTestId("talk-reply").last()).toContainText("알려 드릴게요.", { timeout: 10_000 });
  });

  test("the arrow keys and Enter choose from the list, and a chip's remove button takes it away", async ({ page }) => {
    await gotoSynthetic(page, "#/talk/ag-1", "&attached=demo");
    const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
    await field.fill("@src");
    await expect(talk.getByRole("option")).toHaveCount(2);
    await field.press("ArrowDown");
    await expect(talk.getByRole("option").nth(1)).toHaveAttribute("aria-selected", "true");
    await field.press("Enter");
    await expect(talk.getByTestId("attach-chip")).toHaveText("src/search/index.ts");
    await expect(talk.getByTestId("talk-mine").filter({ hasText: "src/search" })).toHaveCount(0);
    await talk.getByRole("button", { name: "src/search/index.ts 빼기" }).click();
    await expect(talk.getByTestId("attach-row")).toHaveCount(0);
  });

  test("the fixture message of the history shows its picture and its reference, also after a reload", async ({ page }) => {
    await gotoSynthetic(page, "#/talk/ag-1", "&attached=demo");
    for (const time of ["first load", "reload"]) {
      const mine = page.getByTestId("agent-talk").getByTestId("talk-mine").filter({ hasText: "이 화면 좀 봐 주세요" });
      await expect(mine, time).toHaveCount(1);
      await drawnImage(mine.getByTestId("talk-picture"));
      await expect(mine.getByTestId("talk-chip")).toHaveText(FILE);
      if (time === "first load") { await page.reload(); await expect(page.getByTestId("freshness-line")).toHaveText(""); }
    }
  });
});
