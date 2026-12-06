import { expect, test, type Page } from "@playwright/test";

// lina-app#371: a reload while a turn runs, steers before and after it, and a turn that ends in a report card and
// three closing bubbles. It runs against a local core with the mock model, from a checkout of lina-system/lina:
//   scripts/mock-core.sh <app>/tests/reload-steer.mock.json -- npm --prefix <app> exec -- playwright test tests/reload-steer.spec.ts --workers=1
// The mock script holds one such turn for each project.
const token = process.env.LINA_APP_TOKEN;
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

/** The conversation as it reads: each message and card in order. */
function conversation(page: Page): Promise<string[]> {
  return page
    .getByTestId("agent-talk")
    .locator("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=report-card]")
    .evaluateAll((nodes) => nodes.map((node) => `${node.getAttribute("data-testid")}: ${(node as HTMLElement).innerText.trim()}`));
}

/** Whether the core's history has a turn running: a steer sent before that opens a turn of its own. */
async function running(page: Page): Promise<boolean> {
  const response = await page.request.get("/api/lina/agents/mock/talk", { headers: { "X-Hermes-Session-Token": token ?? "" } });
  const history = (await response.json()) as { messages: { role: string; state?: string }[] };
  return history.messages.some((message) => message.role === "user" && message.state === "running");
}

async function send(page: Page, message: string) {
  const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
  await field.fill(message);
  await field.press("Enter");
  const mine = page.getByTestId("agent-talk").getByTestId("talk-mine").filter({ hasText: message });
  await expect(mine).toHaveCount(1);
  await expect(mine).not.toHaveAttribute("data-state", "sending");
}

test("a reload while a turn runs keeps every steer, and the turn's end is drawn without another", async ({ page }, info) => {
  test.setTimeout(120_000);
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  await page.goto("/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk");
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  const earlier = await conversation(page);
  const tag = info.project.name;

  await send(page, `${tag}: check the release`);
  await expect.poll(() => running(page)).toBe(true);
  await send(page, `${tag}: steer one`);
  const sent = [...earlier, `talk-mine: ${tag}: check the release`, `talk-mine: ${tag}: steer one`];
  await expect.poll(() => conversation(page).then((lines) => lines.filter((line) => line.startsWith("talk-mine") || earlier.includes(line)))).toEqual(sent);

  await page.reload();
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  await expect.poll(() => conversation(page)).toEqual(sent);
  await expect(talk.getByTestId("talk-stop")).toBeVisible();
  await send(page, `${tag}: steer two`);
  await expect.poll(() => conversation(page)).toEqual([...sent, `talk-mine: ${tag}: steer two`]);

  const shape = (lines: string[]) => lines.map((line) => (line.startsWith("report-card") ? "report-card" : line));
  const ended = shape([...sent, `talk-mine: ${tag}: steer two`, "report-card", "talk-reply: First closing line.", "talk-reply: Second closing line.", "talk-reply: Third closing line."]);
  await expect.poll(() => conversation(page).then(shape), { timeout: 60_000 }).toEqual(ended);
  await expect(talk.getByTestId("talk-stop")).toHaveCount(0);
  const before = await conversation(page);

  await page.reload();
  await expect(talk.getByTestId("talk-loading")).toHaveCount(0);
  await expect.poll(() => conversation(page)).toEqual(before);
  await page.screenshot({ path: info.outputPath(`reload-steer-${tag}.png`) });
});
