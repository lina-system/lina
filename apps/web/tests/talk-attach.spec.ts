import { expect, test, type Locator, type Page } from "@playwright/test";
import { agentTalkPath, type TalkRequest } from "../../client/src/api/client";
import { gotoSynthetic, serveCore } from "./helpers";

// Pictures and @ references in the write field and in the thread (lina#91), on the synthetic scene with its fixture message
// (`&attached=demo`), at the desktop widths and on the phone (the projects wide, wide-dark and phone).
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAGElEQVQYV2NkYPhfz0AEYBxVSF+FABJADveWkH6oAAAAAElFTkSuQmCC", "base64");
const FILE = "docs/release-notes.md";

const drawnImage = (image: Locator) => expect.poll(() => image.evaluate((el: HTMLImageElement) => el.complete && el.naturalWidth > 0)).toBe(true);
const rectOf = (target: Locator) => target.evaluate((el) => { const { left, right, top, bottom } = el.getBoundingClientRect(); return { left, right, top, bottom }; });

async function pick(page: Page, name = "화면.png") {
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "파일 추가" }).click();
  await (await chooser).setFiles({ name, mimeType: "image/png", buffer: PNG });
}

test.describe("pasted text in the submitted message", () => {
  test.use({ serviceWorkers: "block" });

  const multiline = "A\r\nB";
  for (const [selected, pasted] of [["B", "X"], ["BCD", "X"], ["B", "XYZ"], ["B", "B"], ["BC", "BX"], ["", "X"], ["B", multiline]]) {
    const cases = [
      { clipboard: false, data: null, count: 1 },
      { clipboard: true, data: null, count: 1 },
      ...(pasted === multiline ? [
        { clipboard: true, data: multiline, count: 1 },
        { clipboard: true, data: "A\nB", count: 1 },
        { clipboard: true, data: "A\nB", count: 2 },
        { clipboard: false, data: "A\nB", count: 1 },
      ] : []),
    ];
    for (const { clipboard, data, count } of cases) {
      test(`${selected || "insertion"} to ${JSON.stringify(pasted)}, paste event ${clipboard}, data ${JSON.stringify(data)}, count ${count}`, async ({ page }) => {
        const sent: TalkRequest[] = [];
        await serveCore(page, { onApi: async (route, url) => {
          if (url.pathname !== agentTalkPath("ag-1") || route.request().method() !== "POST") return false;
          sent.push(route.request().postDataJSON() as TalkRequest);
          await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
          return true;
        } });
        await page.goto("/app/#/talk/ag-1");
        const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
        const typed = `A${selected}C`;
        await field.fill(typed);
        await field.evaluate((area: HTMLTextAreaElement, length) => new Promise<void>((resolve) => {
          area.addEventListener("select", () => resolve(), { once: true });
          area.setSelectionRange(1, 1 + length);
        }), selected.length);
        for (let i = 0; i < count; i++) await field.evaluate((area: HTMLTextAreaElement, { clipboard, pasted, data }) => {
          if (clipboard) {
            const transfer = new DataTransfer();
            transfer.setData("text/plain", pasted);
            const event = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: transfer });
            area.dispatchEvent(event);
            if (!event.defaultPrevented) throw new Error("The composer did not handle the paste event");
          }
          area.setRangeText(pasted, area.selectionStart, area.selectionEnd, "end");
          area.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertFromPaste", data }));
        }, { clipboard, pasted, data });
        await talk.getByRole("button", { name: "보내기" }).click();
        await expect.poll(() => sent.length).toBe(1);
        const text = clipboard ? pasted : pasted.replace(/\r\n/g, "\n");
        expect(sent[0].parts).toEqual([{ type: "text", text: typed }, ...Array.from({ length: count }, () => ({ type: "pasted", text, source: "clipboard" }))]);
      });
    }
  }
});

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

  test("a chosen CSV and a dropped PDF show as chips above the field and go out with the message, and a file above the limit is refused with a line", async ({ page }) => {
    await gotoSynthetic(page, "#/talk/ag-1");
    const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" }), composer = talk.locator(".agent-talk-form");
    const choose = async (name: string, mimeType: string, buffer: Buffer) => {
      const chooser = page.waitForEvent("filechooser");
      await talk.getByRole("button", { name: "파일 추가" }).click();
      await (await chooser).setFiles({ name, mimeType, buffer });
    };
    await choose("합계.csv", "text/csv", Buffer.from("day,sum\n1,3\n"));
    const dropped = await page.evaluateHandle(() => { const data = new DataTransfer(); data.items.add(new File(["%PDF-1.4"], "contract.pdf", { type: "application/pdf" })); return data; });
    await composer.dispatchEvent("drop", { dataTransfer: dropped });
    const chips = talk.getByTestId("attach-file");
    await expect(chips).toHaveText(["합계.csv", "contract.pdf"]);
    await expect(chips.first().getByRole("button", { name: "합계.csv 빼기" })).toBeVisible();
    const row = await rectOf(talk.getByTestId("attach-row")), box = await rectOf(composer), input = await rectOf(field);
    expect(row.left).toBeGreaterThanOrEqual(box.left);
    expect(row.right).toBeLessThanOrEqual(box.right);
    expect(row.bottom).toBeLessThanOrEqual(input.top + 1);

    await choose("backup.zip", "application/zip", Buffer.alloc(8 * 1024 * 1024 + 1));
    await expect(talk.getByTestId("write-error")).toHaveText("backup.zip · 파일 하나는 8MB까지");
    await expect(chips).toHaveCount(2);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

    await field.fill("이 파일 봐 주세요");
    await talk.getByRole("button", { name: "보내기" }).click();
    const mine = talk.getByTestId("talk-mine").filter({ hasText: "이 파일 봐 주세요" });
    await expect(mine.getByTestId("talk-chip")).toHaveText(["합계.csv", "contract.pdf"]);
    await expect(talk.getByTestId("attach-row")).toHaveCount(0);
    await expect(talk.getByTestId("write-error")).toHaveCount(0);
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
