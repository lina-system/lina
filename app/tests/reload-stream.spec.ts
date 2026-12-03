import { expect, test, type Page } from "@playwright/test";

// lina-app#368: a reload while a reply streams draws the words so far, then the rest, as one reply.
// It runs against a local core with the mock model, from a checkout of lina-system/lina:
//   scripts/mock-core.sh <app>/tests/reload-stream.mock.json -- npm --prefix <app> exec -- playwright test tests/reload-stream.spec.ts --workers=1
// The mock script holds one slow reply for each project.
const token = process.env.LINA_APP_TOKEN;
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

const FULL = "one two three four five six seven eight.";

async function replyText(page: Page): Promise<string> {
  return (await page.getByTestId("agent-talk").getByTestId("talk-reply").last().innerText()).replace(/\s+/g, " ").trim();
}

test("a reload mid-reply draws the words so far and then the rest, once", async ({ page }, info) => {
  test.setTimeout(90_000);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  await page.goto("/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  if (await talk.getByTestId("talk-stop").count()) {
    await talk.getByTestId("talk-stop").click();
    await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  }
  const tag = info.project.name;
  const message = `${tag}: where is the release`;
  const repliesBefore = await talk.getByTestId("talk-reply").count();
  const finishedBefore = await talk.getByTestId("talk-reply").filter({ hasText: FULL }).count();

  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill(message);
  await field.press("Enter");
  const mine = talk.getByTestId("talk-mine").filter({ hasText: message });
  await expect(mine).toHaveCount(1);
  await expect(mine).not.toHaveAttribute("data-state", "sending");

  await expect.poll(() => replyText(page), { timeout: 20_000 }).toContain("one");
  const streamed = await replyText(page);
  expect(streamed.startsWith("one")).toBe(true);
  expect(streamed).not.toContain("eight");
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);

  await page.reload();
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  await expect.poll(() => replyText(page), { timeout: 1_000 }).toContain("one");
  const restored = await replyText(page);
  for (const word of streamed.split(" ")) expect(restored).toContain(word);
  expect(restored).not.toContain("eight");
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-stop")).toBeVisible();
  await page.screenshot({ path: info.outputPath(`reload-stream-${tag}.png`) });

  await expect.poll(() => replyText(page), { timeout: 20_000 }).toContain("four");
  const mid = await replyText(page);
  expect(mid.startsWith("one")).toBe(true);
  expect(mid.includes("one one") || mid.includes("two two")).toBe(false);
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);

  await expect.poll(() => replyText(page), { timeout: 20_000 }).toBe(FULL);
  expect(await talk.getByTestId("talk-reply").filter({ hasText: FULL }).count()).toBe(finishedBefore + 1);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);

  await page.reload();
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  await expect.poll(() => replyText(page)).toBe(FULL);
  expect(await talk.getByTestId("talk-reply").filter({ hasText: FULL }).count()).toBe(finishedBefore + 1);
  await expect(mine).toHaveCount(1);
});
