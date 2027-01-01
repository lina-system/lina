import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, talkPath, type TalkRequest } from "../../client/src/api/client";
import { gotoSynthetic, LIST_ROUTES, phoneViewport, serveCore } from "./helpers";

test.use({ serviceWorkers: "block" });

const TEXT = "금요일 일정을 다시 봐 주세요", GOAL = "릴리스 노트 정리";
const talkOf = (page: Page) => page.getByTestId("agent-talk"), fieldOf = (page: Page) => talkOf(page).locator(".agent-talk-form textarea");
const go = (page: Page, hash: string) => page.evaluate((to) => { window.location.hash = to; }, hash);
const selection = (page: Page) => fieldOf(page).evaluate((area: HTMLTextAreaElement) => [area.selectionStart, area.selectionEnd]);
const select = (page: Page) => fieldOf(page).evaluate((area: HTMLTextAreaElement) => { area.focus(); area.setSelectionRange(4, 7); });
const noOverflow = async (page: Page) => expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(0);

test("a draft for a goal comes back with its selection, file and goal after another agent, a goal, a report and a change of width, and goes out once", async ({ page }, info) => {
  const posts: { path: string; body: TalkRequest }[] = [];
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (route.request().method() !== "POST" || !url.pathname.endsWith("/talk")) return false;
      posts.push({ path: url.pathname, body: route.request().postDataJSON() });
      await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  await talkOf(page).getByTestId("choose-goal").click();
  await talkOf(page).getByTestId("goal-options").getByText(GOAL, { exact: true }).click();
  await fieldOf(page).fill(TEXT);
  const picture = await page.screenshot({ clip: { x: 0, y: 0, width: 12, height: 12 } });
  await talkOf(page).getByTestId("talk-picker").setInputFiles({ name: "sample.png", mimeType: "image/png", buffer: picture });
  await expect(talkOf(page).getByTestId("attach-picture")).toBeVisible();
  await select(page);
  const back = async () => {
    await go(page, "#/talk/ag-1");
    await expect(fieldOf(page)).toHaveValue(TEXT);
    expect(await selection(page)).toEqual([4, 7]);
    await expect(talkOf(page).getByTestId("talk-target")).toContainText(GOAL);
    await expect(talkOf(page).getByTestId("attach-picture")).toHaveCount(1);
  };
  await go(page, "#/talk/ag-2");
  await expect(fieldOf(page)).toHaveValue("");
  await back();
  for (const away of ["#/threads/ag-1/G1", "#/reports/r-1", "#/todos"]) {
    await go(page, away);
    await expect(talkOf(page)).toHaveCount(0);
    await back();
  }
  const size = page.viewportSize()!;
  await page.setViewportSize(phoneViewport(page) ? { width: 1280, height: 800 } : { width: 390, height: 844 });
  await expect(page.locator("[data-layout=wide]")).toHaveCount(phoneViewport(page) ? 0 : 1);
  await expect(fieldOf(page)).toHaveValue(TEXT);
  expect(await selection(page)).toEqual([4, 7]);
  await expect(talkOf(page).getByTestId("talk-target")).toContainText(GOAL);
  await page.setViewportSize(size);
  await expect(fieldOf(page)).toHaveValue(TEXT);
  await noOverflow(page);
  await page.screenshot({ path: `captures/draft-return-goal-${info.project.name}.png`, animations: "disabled" });
  expect(decodeURIComponent(page.url())).not.toMatch(/일정|sample/);
  expect(posts).toEqual([]);
  await talkOf(page).getByRole("button", { name: "보내기", exact: true }).click();
  await expect.poll(() => posts.map((post) => post.path)).toEqual([talkPath("G1")]);
  expect(posts[0].body).toMatchObject({ expected_agent: "ag-1", parts: [{ type: "text", text: TEXT }, { type: "image" }] });
  expect(posts.map((post) => post.path)).not.toContain(agentTalkPath("ag-1"));
});

test("a goal, a saved page and a reply are chosen, read and taken back with the keyboard alone", async ({ page }, info) => {
  await gotoSynthetic(page, "#/talk/ag-1", "&todos=list");
  const talk = talkOf(page), field = fieldOf(page), said = page.getByTestId("talk-destination");
  await field.fill(TEXT);
  await select(page);

  await talk.getByTestId("choose-goal").focus();
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("goal-options")).toBeVisible();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Escape");
  await expect(talk.getByTestId("goal-options")).toHaveCount(0);
  await expect(talk.getByTestId("choose-goal")).toBeFocused();
  await page.keyboard.press("Enter");
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("talk-target")).toBeVisible();
  await expect(said).toContainText("보낼 곳");
  await expect(field).toBeFocused();
  await talk.getByRole("button", { name: "목표 지정 해제" }).focus();
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("talk-target")).toHaveCount(0);
  await expect(said).toHaveText("Pesk에게 메시지");
  await expect(field).toBeFocused();

  await talk.getByTestId("talk-quote-open").focus();
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("talk-quote-option")).toBeVisible();
  await page.keyboard.press("Tab");
  await expect(talk.getByTestId("talk-quote-option")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("talk-quote-excerpt")).toBeVisible();
  await noOverflow(page);
  await page.screenshot({ path: `captures/draft-return-quote-${info.project.name}.png`, animations: "disabled" });
  await talk.getByTestId("talk-quote-cancel").focus();
  await page.keyboard.press("Enter");
  await expect(field).toHaveValue(TEXT);
  await expect(field).toBeFocused();
  expect(await selection(page)).toEqual([4, 7]);

  await talk.getByRole("button", { name: "답장", exact: true }).first().focus();
  await page.keyboard.press("Enter");
  const line = talk.getByTestId("talk-reply-to");
  await expect(line).toContainText("Pesk");
  await noOverflow(page);
  await page.screenshot({ path: `captures/draft-return-reply-${info.project.name}.png`, animations: "disabled" });
  await line.getByRole("button", { name: /원래 메시지로 이동/ }).focus();
  await page.keyboard.press("Enter");
  await expect(talk.getByTestId("talk-reply").first()).toBeFocused();
  await expect(talk.getByTestId("talk-reply").first()).toBeInViewport();
  await line.getByRole("button", { name: "답장 취소" }).focus();
  await page.keyboard.press("Enter");
  await expect(line).toHaveCount(0);
  await expect(field).toHaveValue(TEXT);
});
