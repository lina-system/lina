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
  const conversation = () => page.getByTestId("agent-talk").locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=report-card]").evaluateAll((nodes) => nodes.flatMap((n) => {
    const text = (n.querySelector<HTMLElement>(".talk-bubble") ?? (n as HTMLElement)).innerText.trim();
    // History can restore the typing dots before the live tool status arrives. Neither is a message.
    return !text && n.querySelector("[data-testid=talk-live]") ? [] : [`${n.getAttribute("data-testid")}: ${text}`];
  }));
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
  await expect.poll(running).toBe(true);
  await expect(talk.getByTestId("talk-stop")).toBeVisible();
  await sendAndConfirm(page, `${tag}: steer two`);
  await expect.poll(conversation).toEqual([...sent, `talk-mine: ${tag}: steer two`]);

  const shape = (lines: string[]) => lines.map((l) => (l.startsWith("report-card") ? "report-card" : l));
  await expect.poll(() => conversation().then(shape), { timeout: 60_000 }).toEqual(shape([...sent, `talk-mine: ${tag}: steer two`, "report-card", "talk-reply: First closing line.", "talk-reply: Second closing line.", "talk-reply: Third closing line."]));
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  await expect(talk.getByTestId("tool-steps").locator(".steps-row .is-done")).toHaveCount(1);
  const before = await conversation();
  await expect(talk.getByTestId("talk-live")).toHaveCount(0);
  const steps = await talk.getByTestId("tool-steps").innerText();
  await reloadTalk(page);
  await expect.poll(conversation).toEqual(before);
  await expect.poll(() => talk.getByTestId("tool-steps").innerText()).toEqual(steps);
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

// Run with its own core, scripted by safe-retry.mock.json, one project at a time (a second post would use up another scripted reply):
// scripts/mock-core.sh app/tests/safe-retry.mock.json -- <playwright> -g "lost its answer" --workers=1.
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

// The first post goes through to the core and its answer is cut on the page's side, as a flaky link does. After `hold()` the
// page's reads of the history wait until `release()`, so a test can choose when the page learns what the core holds.
async function loseFirstAnswer(page: Page) {
  const ids: (string | undefined)[] = [], gate = { open: () => {}, wait: Promise.resolve() };
  await page.route("**/api/lina/agents/mock/talk", async (route) => {
    if (route.request().method() === "GET") { await gate.wait; return route.fallback(); }
    ids.push((route.request().postDataJSON() as { id?: string }).id);
    if (ids.length > 1) return route.fallback();
    await route.fetch();
    return route.abort("connectionfailed");
  });
  const hold = () => { gate.wait = new Promise<void>((resolve) => { gate.open = resolve; }); };
  return { ids, hold, release: () => gate.open() };
}

async function history(page: Page) {
  const messages = ((await (await page.request.get("/api/lina/agents/mock/talk", { headers: { "X-Lina-Token": token ?? "" } })).json()) as { messages: { id: string; role: string; text?: string; content: string }[] }).messages;
  return messages;
}

test("a send that reached the core and lost its answer shows once when the page reads the history, without sending again", async ({ page }, info) => {
  test.setTimeout(90_000);
  const tag = info.project.name, typed = `${tag}: ship it by itself`, lost = await loseFirstAnswer(page);
  await withToken(page, token, "/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" }), mine = talk.getByTestId("talk-mine").filter({ hasText: typed });
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  const repliesBefore = await talk.getByTestId("talk-reply").filter({ hasText: "Posted once." }).count();
  // The most copies of the message the thread ever drew, watched from inside the page, so a moment of two cannot slip between polls.
  await page.evaluate((text) => {
    const seen = { most: 0 };
    (window as unknown as { __mostCopies: typeof seen }).__mostCopies = seen;
    const count = () => { seen.most = Math.max(seen.most, [...document.querySelectorAll("[data-testid=talk-mine]")].filter((el) => el.textContent?.includes(text)).length); };
    new MutationObserver(count).observe(document.body, { childList: true, subtree: true, characterData: true });
  }, typed);

  await field.fill(typed);
  await field.press("Enter");
  await expect(talk.getByTestId("talk-reply").filter({ hasText: "Posted once." })).toHaveCount(repliesBefore + 1, { timeout: 30_000 });
  await expect(mine).toHaveCount(1);
  await expect(talk.locator("[data-testid=talk-mine][data-state=unsent]")).toHaveCount(0);
  await expect(talk.getByTestId("talk-resend")).toHaveCount(0);
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  await expect(talk.getByTestId("write-error")).toHaveCount(0);
  await expect(field).toHaveValue("");
  expect(await page.evaluate(() => (window as unknown as { __mostCopies: { most: number } }).__mostCopies.most)).toBe(1);
  expect(lost.ids).toHaveLength(1);
  expect(lost.ids[0]).toMatch(UUID);
  expect((await history(page)).filter((m) => m.role === "user" && m.text === typed).map((m) => m.id)).toEqual([`agent:mock:${lost.ids[0]!.replaceAll("-", "")}`]);
  await page.screenshot({ path: info.outputPath(`reconciled-${tag}.png`) });

  await reloadTalk(page);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-reply").filter({ hasText: "Posted once." })).toHaveCount(repliesBefore + 1);
});

test("a send that reached the core and lost its answer is posted once when sent again from the button", async ({ page }, info) => {
  test.setTimeout(90_000);
  const tag = info.project.name, typed = `${tag}: ship it once`, lost = await loseFirstAnswer(page);
  await withToken(page, token, "/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk"), field = talk.getByRole("textbox", { name: "메시지" });
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  const repliesBefore = await talk.getByTestId("talk-reply").filter({ hasText: "Posted once." }).count();

  lost.hold();
  await field.fill(typed);
  await field.press("Enter");
  const unsent = talk.locator("[data-testid=talk-mine][data-state=unsent]").filter({ hasText: typed });
  await expect(unsent).toHaveCount(1);
  await expect(field).toHaveValue("");
  await page.screenshot({ path: info.outputPath(`lost-${tag}.png`) });

  // The page has not read what the core holds, so the button is what ends it: the core answers duplicate to the same id.
  await unsent.getByRole("button", { name: "다시 보내기" }).click();
  lost.release();
  const mine = talk.getByTestId("talk-mine").filter({ hasText: typed });
  await expect(unsent).toHaveCount(0);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-reply").filter({ hasText: "Posted once." })).toHaveCount(repliesBefore + 1, { timeout: 30_000 });
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  await expect(talk.getByTestId("write-error")).toHaveCount(0);
  expect(lost.ids).toHaveLength(2);
  expect(lost.ids[0]).toMatch(UUID);
  expect(lost.ids[1]).toBe(lost.ids[0]);

  // What the core holds: the message once, with one reply under it.
  const kept = await history(page), at = kept.findIndex((m) => m.role === "user" && m.text === typed);
  expect(kept.filter((m) => m.role === "user" && m.text === typed)).toHaveLength(1);
  expect(kept.slice(at + 1).filter((m) => m.role === "assistant" && m.content.includes("Posted once."))).toHaveLength(1);

  await reloadTalk(page);
  await expect(mine).toHaveCount(1);
  await expect(talk.getByTestId("talk-reply").filter({ hasText: "Posted once." })).toHaveCount(repliesBefore + 1);
  await page.screenshot({ path: info.outputPath(`sent-once-${tag}.png`) });
});
