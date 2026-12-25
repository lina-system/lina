import { expect, test } from "@playwright/test";
import { routePath } from "../../client/src/api/client";
import { findClippedText, gotoSynthetic, phoneViewport, serveCore } from "./helpers";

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

test("an agent's faces in its activity are rounded squares", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1/activity");
  const faces = page.getByTestId("side-activity").locator(".mark");
  await expect(faces).toHaveCount(2);
  for (const [radius, half] of await faces.evaluateAll((marks) => marks.map((mark) => {
    const corner = getComputedStyle(mark).borderTopLeftRadius, width = mark.getBoundingClientRect().width;
    return [corner.endsWith("%") ? (parseFloat(corner) / 100) * width : parseFloat(corner), width / 2];
  }))) {
    expect(radius).toBeGreaterThan(0);
    expect(radius).toBeLessThan(half);
  }
});

test.describe("a goal in the activity", () => {
  test.use({ serviceWorkers: "block" });

  test("a long goal title in the activity keeps to one line beside its time, and its button and its goal give it whole", async ({ page }) => {
    const name = "분기별 고객 문의 답변 품질 확인";
    await serveCore(page, { prepare: (source) => {
      const goal = source.scene.rows.find((row) => row.id === "G1")!;
      Object.assign(goal, { title: name, since: goal.since - 3 * 86_400 });
    }, onApi: async (route, url, source) => {
      if (url.pathname !== routePath("item", "G1")) return false;
      const goal = await source.read("item", "G1");
      if (goal.kind !== "data") throw new Error("no synthetic goal");
      await route.fulfill({ json: goal.data });
      return true;
    } });
    await page.goto("/app/#/talk/ag-1/activity");
    const goal = page.getByTestId("side-activity").getByRole("button", { name }), title = goal.locator(".title"), time = goal.locator(".activity-when");
    await expect(time).toHaveText(/^\d{1,2}월 \d{1,2}일 \d{2}:\d{2}$/);
    const [shown, when] = [(await title.boundingBox())!, (await time.boundingBox())!];
    expect([shown.y, shown.height]).toEqual([when.y, when.height]);
    expect(when.x).toBeGreaterThanOrEqual(shown.x + shown.width);
    await expect(title).toHaveCSS("text-overflow", "ellipsis");
    await goal.click();
    const whole = page.getByTestId("side-panel").locator(".detail-title");
    await expect(whole).toHaveText(name);
    expect(await findClippedText(whole.locator(".."))).toEqual([]);
  });
});

test("a note's heading stands a line above its text and further from the section before it", async ({ page }) => {
  for (const id of [1, 3]) {
    await gotoSynthetic(page, `#/talk/ag-1/notebook/00000000-0000-4000-8000-00000000000${id}`);
    const note = page.locator(".note-page");
    await expect(note).toBeVisible();
    const gaps = await note.evaluate((el) => [...el.querySelectorAll("h4")].map((heading) => {
      const box = heading.getBoundingClientRect(), text = heading.nextElementSibling!, first = text.querySelector("li > *") ?? text;
      return { above: box.top - heading.previousElementSibling!.getBoundingClientRect().bottom, below: first.getBoundingClientRect().top - box.bottom, line: box.height };
    }));
    expect(gaps).toHaveLength(2);
    for (const { above, below, line } of gaps) {
      expect(below).toBeGreaterThanOrEqual(line);
      expect(above).toBeGreaterThan(below);
    }
  }
});

test("the activity and the notes fit a panel 320 px wide", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 844 });
  for (const [route, content] of [["activity", ".side-activity"], ["notebook", ".note-list"], ["notebook/00000000-0000-4000-8000-000000000001", ".note-page"]]) {
    await gotoSynthetic(page, `#/talk/ag-1/${route}`);
    const shown = page.locator(content);
    await expect(shown).toBeVisible();
    expect(await shown.evaluate((el) => el.scrollWidth - el.clientWidth), route).toBe(0);
    // A goal's title gives way to its time by design; everything else is drawn whole.
    expect(await findClippedText(shown, ".activity-target > .title"), route).toEqual([]);
    if (route !== "activity") continue;
    const title = shown.locator(".activity-target > .title").first();
    await expect(title).toHaveCSS("text-overflow", "ellipsis");
    const { width, hidden } = await title.evaluate((el) => ({ width: el.clientWidth, hidden: el.scrollHeight - el.clientHeight }));
    expect(width).toBeGreaterThan(40);
    expect(hidden).toBeLessThanOrEqual(1);
  }
});
