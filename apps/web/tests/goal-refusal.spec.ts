import { expect, test } from "@playwright/test";
import { agentTalkPath, talkPath, type TalkRequest } from "../../client/src/api/client";
import { LIST_ROUTES, serveCore } from "./helpers";

test.use({ serviceWorkers: "block" });

for (const status of [429, 409]) test(`a late ${status} keeps the picture with its goal and the new draft in ordinary chat`, async ({ page }, info) => {
  const posts: { path: string; body: TalkRequest }[] = [];
  let release = () => {};
  const gate = new Promise<void>(resolve => { release = resolve; });
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["item", "G1"]],
    onApi: async (route, url) => {
      if (route.request().method() !== "POST" || !url.pathname.endsWith("/talk")) return false;
      posts.push({ path: url.pathname, body: route.request().postDataJSON() });
      if (posts.length === 1) {
        await gate;
        await route.fulfill({ status, json: { code: status === 409 ? "goal_unavailable" : "rate_limited" } });
      } else await route.fulfill({ contentType: "text/event-stream", body: "event: done\ndata: {}\n\n" });
      return true;
    },
  });
  await page.goto("/app/#/talk/ag-1");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
  const send = talk.getByRole("button", { name: "보내기", exact: true });
  await talk.getByTestId("choose-goal").click();
  await talk.getByTestId("goal-options").getByText("릴리스 노트 정리", { exact: true }).click();
  await field.fill("이 사진을 넣어 주세요");
  const picture = await page.screenshot({ clip: { x: 0, y: 0, width: 12, height: 12 } });
  await talk.getByTestId("talk-picker").setInputFiles({ name: "sample.png", mimeType: "image/png", buffer: picture });
  await expect(talk.getByTestId("attach-picture")).toBeVisible();
  await send.click();
  await expect.poll(() => posts.length).toBe(1);
  await field.fill("오늘 일정은?");
  release();
  await expect(talk.getByTestId("write-error")).toBeVisible();
  await expect(field).toHaveValue("오늘 일정은?");
  const original = talk.getByTestId("talk-mine").filter({ hasText: "이 사진을 넣어 주세요" });
  await expect(original.getByTestId("talk-picture")).toBeVisible();
  await expect(original.getByTestId("talk-to-goal")).toContainText("릴리스 노트 정리");
  await page.screenshot({ path: `captures/goal-refusal-${status}-${info.project.name}.png` });
  await page.goto("/app/#/talk/ag-2");
  await expect(field).toHaveValue("");
  await expect(original).toHaveCount(0);
  await page.goto("/app/#/talk/ag-1");
  await expect(field).toHaveValue("오늘 일정은?");
  await expect(original.getByTestId("talk-resend")).toBeVisible();
  expect(posts.map(post => post.path)).toEqual([talkPath("G1")]);
  if (status === 409) return;
  await send.click();
  await expect.poll(() => posts.length).toBe(2);
  expect(posts[1].body.parts).toEqual([{ type: "text", text: "오늘 일정은?" }]);
  await original.getByTestId("talk-resend").click();
  await expect.poll(() => posts.map(post => post.path)).toEqual([talkPath("G1"), agentTalkPath("ag-1"), talkPath("G1")]);
  expect(posts[0].body.parts).toEqual([{ type: "text", text: "이 사진을 넣어 주세요" }, { type: "image", url: expect.stringMatching(/^data:image\//) }]);
  expect(posts[2].body).toEqual(posts[0].body);
});
