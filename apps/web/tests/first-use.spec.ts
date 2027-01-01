import { expect, test, type Page } from "@playwright/test";
import { agentTalkPath, EVENTS_PATH, routePath, type AgentTalkHistory } from "../../client/src/api/client";
import { findClippedText, gotoSynthetic, phoneViewport, serveCore, settledAnimations } from "./helpers";

// What a person meets on the first day (lina#2954), in both schemes.
test.use({ serviceWorkers: "block" });
const inEnglish = (page: Page) => page.addInitScript(() => localStorage.setItem("lina-app:language", "en"));
const bothSchemes = async (page: Page, look: (scheme: "light" | "dark") => Promise<void>) => {
  for (const scheme of ["light", "dark"] as const) { await page.emulateMedia({ colorScheme: scheme }); await settledAnimations(page); await look(scheme); }
};
/** The first day's window is 1440 px wide; the phone keeps its own size. */
const firstDaySize = async (page: Page) => { if (!phoneViewport(page)) await page.setViewportSize({ width: 1440, height: 900 }); };

const said = (id: string, role: "user" | "assistant", content: string, timestamp: number, more = {}) => ({ id, role, content, timestamp, ...more }) as AgentTalkHistory["messages"][number];

test("the line about a chat kept on this device stays inside the message box beside a side panel", async ({ page }, info) => {
  await firstDaySize(page); await inEnglish(page);
  const now = Math.floor(Date.now() / 1000);
  let away = false;
  await serveCore(page, { onApi: async (route, url) => {
    if (url.pathname !== agentTalkPath("ag-1")) return false;
    if (away) await route.abort(); else await route.fulfill({ json: { agent: "ag-1", session_id: "app-ag-1", messages: [said("u1", "user", "Hello", now - 60), said("a1", "assistant", "Hello, I am here.", now - 50)] } });
    return true;
  } });
  // When the event stream opens, the app drops its kept chats and reads them again. A stream that opened after the
  // check below left the reload without a copy (lina#3236), so here it stays closed.
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, () => {});
  await page.goto("/app/#/talk/ag-1");
  await expect(page.getByTestId("talk-reply")).toBeVisible();
  await expect.poll(() => page.evaluate(() => Object.keys(localStorage).some((key) => key.endsWith(":talks")))).toBe(true);
  away = true;
  await page.reload();
  const copy = page.getByTestId("talk-copy");
  await expect(copy).toHaveText("Chat saved on this device · Could not read the latest messages");
  if (!phoneViewport(page)) {
    await page.getByTestId("talk-panel").click();
    await expect(page.locator(".side-panel")).toBeVisible();
    // The person drags the panel as wide as it goes: the chat is at its narrowest.
    const edge = (await page.getByTestId("side-resize").boundingBox())!, [x, y] = [edge.x + edge.width / 2, edge.y + 300];
    await page.mouse.move(x, y); await page.mouse.down(); await page.mouse.move(400, y, { steps: 5 }); await page.mouse.up();
  }
  await bothSchemes(page, async (scheme) => {
    const out = await copy.evaluate((line) => {
      const range = document.createRange(), box = line.closest(".agent-talk-form")!.getBoundingClientRect();
      range.selectNodeContents(line);
      return [...range.getClientRects()].filter((words) => words.right > box.right || words.left < box.left || words.bottom > line.getBoundingClientRect().bottom).length;
    });
    await page.screenshot({ path: info.outputPath(`offline-line-${info.project.name}-${scheme}.png`) });
    expect(out).toBe(0);
  });
});

test("a first conversation shows what was remembered, no note of its own, and the answered card after its announcement", async ({ page }, info) => {
  await firstDaySize(page); await inEnglish(page);
  const now = Math.floor(Date.now() / 1000), at = now - 600;
  const used = (tool_name: string, step: string, preview: string, state: string) => ({ call_id: `${tool_name}-${state}`, tool_name, step, preview, state, ms: 20 });
  await serveCore(page, { talk: { agent: "ag-1", session_id: "app-ag-1", messages: [
    said("u0", "user", "Good morning.", at - 60, { state: "complete" }),
    said("a0", "assistant", "Good morning to you.", at - 55, { kind_label: "Proceed with operations", tools: [used("kind", "other", "write", "done")] }),
    said("u1", "user", "I drink green tea in the morning. Then clean the old folder.", at, { state: "complete" }),
    said("a1", "assistant", "I will keep that in mind.", at + 5, { tools: [used("kind", "other", "write", "done")] }),
    said("a2", "assistant", "Kept.", at + 10, { tools: [used("remember", "memory", "Jun drinks green tea every morning", "failed"), used("remember", "memory", "Jun drinks green tea every morning", "done")] }),
    said("c1", "assistant", "recursive delete", at + 20, { role: "approval", target: "", question: { options: ["approve", "reject"], recommend: null, state: "answered", answer: "approve", answered_by: "person", answered_at: at + 60 } }),
    said("a3", "assistant", "A card for it is waiting for you.", at + 25),
  ] } });
  await page.goto("/app/#/talk/ag-1");
  const talk = page.getByTestId("agent-talk"), card = talk.getByTestId("talk-answered"), steps = talk.getByTestId("tool-steps");
  await expect(card).toBeVisible();
  await expect(steps).toHaveCount(1);
  await expect(talk.getByText("Proceed with operations")).toHaveCount(0);
  await expect(steps).toContainText("Remembered · Jun drinks green tea every morning");
  await expect(steps).not.toContainText("Failed");
  const words = (await talk.getByText("A card for it is waiting for you.").boundingBox())!, answered = (await card.boundingBox())!;
  expect(answered.y).toBeGreaterThanOrEqual(words.y + words.height);
  await bothSchemes(page, async (scheme) => { await page.screenshot({ path: info.outputPath(`first-chat-${info.project.name}-${scheme}.png`) }); });
});

test("the sign-in page carries LINA's name and the place of the app token", async ({ page }, info) => {
  await firstDaySize(page); await inEnglish(page);
  await page.addInitScript(() => localStorage.removeItem("lina-app:token"));
  await page.route("**/api/**", (route) => route.fulfill({ status: 401, json: { error: { code: "bad_token", message: "no" } } }));
  await page.goto("/app/");
  const entry = page.getByTestId("token-entry");
  await expect(entry.getByText("LINA", { exact: true })).toBeVisible();
  await expect(entry.getByText("~/lina-server/env")).toBeVisible();
  await bothSchemes(page, async (scheme) => {
    expect(await findClippedText(entry)).toEqual([]);
    await page.screenshot({ path: info.outputPath(`sign-in-${info.project.name}-${scheme}.png`) });
  });
});

test("the settings overview tells devices from nodes and gives tokens their unit", async ({ page }, info) => {
  await firstDaySize(page);
  await gotoSynthetic(page, "#/settings");
  await expect(page.getByTestId("index-devices").locator(".sub")).toHaveText("나침반");
  await expect(page.getByTestId("index-usage").locator(".sub")).toHaveText(/토큰 · 이번 달 [\d,]+ 토큰$/);
  // The menu beside a wide overview holds the row of the nodes; a phone's overview holds it itself.
  const nodes = page.getByTestId(phoneViewport(page) ? "index-nodes" : "menu-nodes");
  await expect(nodes).toBeVisible();
  await bothSchemes(page, async (scheme) => { await page.screenshot({ path: info.outputPath(`settings-${info.project.name}-${scheme}.png`) }); });
  await nodes.getByRole("link").click();
  await expect(page.getByTestId("screen-nodes")).toBeVisible();
});

test("an agent keeps its colour when others are added before it", async ({ page }) => {
  await firstDaySize(page);
  let added: string[] = [];
  await serveCore(page, { onApi: async (route, url, source) => {
    if (url.pathname !== routePath("agents")) return false;
    const { agents } = source.scene.agents;
    await route.fulfill({ json: { agents: [...added.map((id) => ({ ...agents[0], id, name: id })), ...agents] } });
    return true;
  } });
  const colours = async (count: number) => {
    const faces = page.locator(".goal-filters button[title] .mark");
    await expect(faces).toHaveCount(count);
    return faces.evaluateAll((marks) => Object.fromEntries(marks.map((mark) => [mark.closest("button")!.title, getComputedStyle(mark).backgroundColor])));
  };
  await page.goto("/app/#/");
  const before = await colours(3);
  added = ["new-a", "new-b"];
  // Clear the copy before the new page reads it. The old page can still save its three agents until it unloads.
  await page.addInitScript(() => { for (const key of Object.keys(localStorage)) if (key !== "lina-app:token") localStorage.removeItem(key); });
  await page.reload();
  expect(await colours(5)).toMatchObject(before);
});
