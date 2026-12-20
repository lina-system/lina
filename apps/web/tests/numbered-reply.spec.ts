import { expect, test } from "@playwright/test";
import { agentTalkPath, type AgentTalkHistory } from "../../client/src/api/client";
import { withToken } from "./helpers";
import { ownerCore } from "./owner-core";

test.use({ serviceWorkers: "block", storageState: { cookies: [], origins: [] } });

test("a numbered reply changes only the older list's to-do", async ({ page }, info) => {
  await ownerCore("todo::numbered_reply_to_an_older_message", "LINA_TEST_REPLY_PORT", async ({ origin, owner, token }) => {
    page.setDefaultTimeout(15_000);
    const talk = origin + agentTalkPath("alpha");
    await page.route(`${origin}/**`, route => route.continue({ headers: { ...route.request().headers(), "x-forwarded-for": owner } }));
    const read = page.waitForResponse(r => r.url() === talk && r.request().method() === "GET");
    await withToken(page, token, origin + "/app/#/talk/alpha");
    const history: AgentTalkHistory = await (await read).json();
    const older = history.messages.find(m => m.role === "assistant" && m.content.startsWith("Morning"));
    expect(older?.id).toBeTruthy();
    const answers = page.getByTestId("talk-reply");
    await expect(answers.last()).toContainText("Water the plants");
    const morning = page.getByTestId("talk-group").filter({ hasText: "Call the plumber" });
    const reply = morning.locator(".talk-by").getByRole("button", { name: "답장", exact: true });
    await expect(reply).toHaveText("답장");
    await reply.click();
    await expect(page.locator(".talk-target")).toContainText("Morning");
    await page.getByRole("textbox", { name: "메시지" }).fill("1 done");
    await page.screenshot({ path: info.outputPath("reply.png") });
    const posted = page.waitForResponse(r => r.url() === talk && r.request().method() === "POST");
    await page.getByRole("button", { name: "보내기", exact: true }).click();
    const response = await posted;
    expect(response.status()).toBe(200);
    expect(response.request().postDataJSON().reply_to).toBe(older?.id);
    await response.finished();
    // The Rust fixture checks both persisted states after this callback returns.
  });
});
