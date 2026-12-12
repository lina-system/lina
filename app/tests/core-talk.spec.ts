import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test, type Page } from "@playwright/test";
import { coreEnv, runSql, withToken } from "./helpers";

const { token, store } = coreEnv();
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

async function reloadTalk(page: Page) { await page.reload(); await expect(page.getByTestId("agent-talk").getByTestId("talk-loading")).toHaveCount(0); }

async function sendAndConfirm(page: Page, message: string) {
  const talk = page.getByTestId("agent-talk");
  const field = talk.getByRole("textbox", { name: "메시지" });
  await field.fill(message);
  await field.press("Enter");
  const mine = talk.getByTestId("talk-mine").filter({ hasText: message });
  await expect(mine).toHaveCount(1);
  await expect(mine).not.toHaveAttribute("data-state", "sending");
  return mine;
}

test("a reload while a turn runs keeps every steer, and the turn's end is drawn without another", async ({ page }, info) => {
  test.setTimeout(120_000);
  const conversation = () => page.getByTestId("agent-talk").locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=report-card]").evaluateAll((nodes) => nodes.map((n) => `${n.getAttribute("data-testid")}: ${(n as HTMLElement).innerText.trim()}`));
  const running = async () => ((await (await page.request.get("/api/lina/agents/mock/talk", { headers: { "X-Lina-Token": token ?? "" } })).json()) as { messages: { role: string; state?: string }[] }).messages.some((m) => m.role === "user" && m.state === "running");

  await withToken(page, token, "/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  const earlier = await conversation();
  const tag = info.project.name;
  await sendAndConfirm(page, `${tag}: check the release`);
  await expect.poll(running).toBe(true);
  await sendAndConfirm(page, `${tag}: steer one`);
  const sent = [...earlier, `talk-mine: ${tag}: check the release`, `talk-mine: ${tag}: steer one`];
  await expect.poll(() => conversation().then((lines) => lines.filter((l) => l.startsWith("talk-mine") || earlier.includes(l)))).toEqual(sent);

  await reloadTalk(page);
  await expect.poll(conversation).toEqual(sent);
  await expect(talk.getByTestId("talk-stop")).toBeVisible();
  await sendAndConfirm(page, `${tag}: steer two`);
  await expect.poll(conversation).toEqual([...sent, `talk-mine: ${tag}: steer two`]);

  const shape = (lines: string[]) => lines.map((l) => (l.startsWith("report-card") ? "report-card" : l));
  await expect.poll(() => conversation().then(shape), { timeout: 60_000 }).toEqual(shape([...sent, `talk-mine: ${tag}: steer two`, "report-card", "talk-reply: First closing line.", "talk-reply: Second closing line.", "talk-reply: Third closing line."]));
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  const before = await conversation();
  await reloadTalk(page);
  await expect.poll(conversation).toEqual(before);
  await page.screenshot({ path: info.outputPath(`reload-steer-${tag}.png`) });
});

test("a reload mid-reply draws the words so far and then the rest, once", async ({ page }, info) => {
  test.setTimeout(90_000);
  const FULL = "one two three four five six seven eight.";
  const replyText = async () => (await page.getByTestId("agent-talk").getByTestId("talk-reply").last().innerText()).replace(/\s+/g, " ").trim();
  await withToken(page, token, "/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  if (await talk.getByTestId("talk-stop").count()) { await talk.getByTestId("talk-stop").click(); await expect(talk.getByTestId("talk-stop")).toHaveCount(0); }
  const tag = info.project.name;
  const [repliesBefore, finishedBefore] = await Promise.all([talk.getByTestId("talk-reply").count(), talk.getByTestId("talk-reply").filter({ hasText: FULL }).count()]);
  const mine = await sendAndConfirm(page, `${tag}: where is the release`);

  await expect(talk.getByTestId("talk-reply").last().getByTestId("talk-live")).toBeVisible({ timeout: 20_000 });
  await page.waitForTimeout(2_500);
  expect(await replyText()).toBe("");
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);

  await reloadTalk(page);
  await expect.poll(replyText, { timeout: 1_000 }).toContain("one");
  const restored = await replyText();
  expect(restored.startsWith("one") && !restored.includes("eight")).toBe(true);
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-stop")).toBeVisible();
  await page.screenshot({ path: info.outputPath(`reload-stream-${tag}.png`) });

  await expect.poll(replyText, { timeout: 20_000 }).toContain("four");
  const mid = await replyText();
  expect(mid.startsWith("one") && !mid.includes("one one") && !mid.includes("two two")).toBe(true);
  expect(await talk.getByTestId("talk-reply").count()).toBe(repliesBefore + 1);

  await expect.poll(replyText, { timeout: 20_000 }).toBe(FULL);
  expect(await talk.getByTestId("talk-reply").filter({ hasText: FULL }).count()).toBe(finishedBefore + 1);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);

  await reloadTalk(page);
  await expect.poll(replyText).toBe(FULL);
  expect(await talk.getByTestId("talk-reply").filter({ hasText: FULL }).count()).toBe(finishedBefore + 1);
  await expect(mine).toHaveCount(1);
});

// Run with its own core, scripted by attach-reply.mock.json, one project at a time (the agent has one work folder at a time):
// scripts/mock-core.sh app/tests/attach-reply.mock.json -- <playwright> -g "picture and a file" --workers=1.
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAIAAAACUFjqAAAAEklEQVR4nGNISXmGBzGMSmNDAIeBp/lzIIINAAAAAElFTkSuQmCC", "base64");

test("a picture and a file named with @ reach the core, and the message shows both after a reload", async ({ page }, info) => {
  test.setTimeout(90_000);
  test.skip(!store, "needs the core's store directory (LINA_STORE) to give the agent a work folder");
  const tag = info.project.name, name = `release-plan-${tag}.txt`, path = `notes/${name}`, content = `ship the release on Friday (${tag})`, typed = `${tag}: read the plan`;
  const folder = mkdtempSync(join(tmpdir(), "attach-"));
  mkdirSync(join(folder, "notes"));
  writeFileSync(join(folder, path), content);
  runSql(store!, `UPDATE world.agents SET workdir = '${folder}' WHERE agent_id = 'mock'`);
  try {
    await withToken(page, token, "/app/#/talk/mock");
    const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
    await expect(talk.getByTestId("talk-loading")).toHaveCount(0);

    const chooser = page.waitForEvent("filechooser");
    await talk.getByRole("button", { name: "사진 붙이기" }).click();
    await (await chooser).setFiles({ name: "plan.png", mimeType: "image/png", buffer: PNG });
    await expect(talk.getByTestId("attach-picture")).toHaveCount(1);

    await field.fill("@");
    await talk.getByRole("option", { name: path }).click();
    await expect(talk.getByTestId("attach-chip")).toHaveText(path);
    await expect(field).toHaveValue("");

    await field.fill(typed);
    await talk.getByRole("button", { name: "보내기" }).click();
    const mine = talk.getByTestId("talk-mine").filter({ hasText: typed });
    await expect(mine.getByTestId("talk-chip")).toHaveText(path);
    await expect(talk.getByTestId("talk-reply").last()).toContainText("Plan read.", { timeout: 30_000 });
    await expect(talk.getByTestId("talk-stop")).toHaveCount(0);

    await reloadTalk(page);
    await expect(mine).toHaveCount(1);
    await expect(mine.getByTestId("talk-chip")).toHaveText(path);
    const picture = mine.getByTestId("talk-picture");
    await expect(picture).toHaveCount(1);
    await expect.poll(() => picture.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBeGreaterThan(0);

    // What the core stored: the typed words, the parts in the order sent, and the model's input with the file's content.
    const headers = { "X-Lina-Token": token ?? "" };
    const history = (await (await page.request.get("/api/lina/agents/mock/talk", { headers })).json()) as { messages: { id: string; role: string; text?: string; content: string; parts?: unknown[] }[] };
    const sent = history.messages.find((m) => m.role === "user" && m.text === typed);
    expect(sent?.parts).toEqual([{ type: "image" }, { type: "reference", kind: "file", target: path }]);
    expect(sent?.content).toContain(content);
    expect(sent?.text).not.toContain(content);
    const served = await page.request.get(`/api/lina/agents/mock/talk/messages/${encodeURIComponent(sent!.id)}/images/0`, { headers });
    expect([served.status(), served.headers()["content-type"]]).toEqual([200, "image/png"]);
    await page.screenshot({ path: info.outputPath(`attach-reload-${tag}.png`) });
  } finally {
    runSql(store!, "UPDATE world.agents SET workdir = NULL WHERE agent_id = 'mock'");
    rmSync(folder, { recursive: true, force: true });
  }
});
