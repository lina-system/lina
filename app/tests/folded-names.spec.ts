import { expect, test, type Page } from "@playwright/test";

// lina-app#399: a folded question and a folded approval are found by their role and the words they show, before and
// after a reload. It runs against a local core with the mock model, from a checkout of lina-system/lina:
//   scripts/mock-core.sh <app>/tests/folded-names.mock.json -- npm --prefix <app> exec -- playwright test tests/folded-names.spec.ts --project=wide --project=phone --workers=1
// The mock script holds one question and one approval for each project. LINA_SHOTS (a folder) keeps the screenshots.
const token = process.env.LINA_APP_TOKEN;
test.skip(!token, "needs a local core with the mock model (LINA_APP_TOKEN)");
test.use({ serviceWorkers: "block" });

// Both projects share the agent's one conversation, so each folds its approval to its own answer.
const ASKED: Record<string, { question: string; answer: string; command: string; decision: string; reply: string }> = {
  wide: { question: "어느 색으로 할까요?", answer: "빨강", command: "mkdir -p wide-demo && rm -r wide-demo", decision: "거절", reply: "지우지 않았어요." },
  phone: { question: "어느 요일로 할까요?", answer: "화요일", command: "mkdir -p phone-demo && rm -r phone-demo", decision: "승인", reply: "지웠어요." },
};

async function send(page: Page, message: string) {
  const field = page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
  await field.fill(message);
  await field.press("Enter");
}

test("a folded question and a folded approval are found by role and name, before and after a reload", async ({ page }, info) => {
  test.setTimeout(120_000);
  const asked = ASKED[info.project.name];
  test.skip(!asked, "one question and one approval for each of wide and phone");
  await page.addInitScript((kept) => localStorage.setItem("lina-app:token", kept), token ?? "");
  await page.goto("/app/#/talk/mock");
  const talk = page.getByTestId("agent-talk");

  await send(page, `${info.project.name}: 색을 골라 주세요`);
  await talk.getByRole("group", { name: asked.question }).getByRole("button", { name: asked.answer }).click();
  const question = talk.getByRole("group", { name: `${asked.question} · ${asked.answer}` });
  await expect(question).toBeVisible({ timeout: 30_000 });

  await send(page, `${info.project.name}: 폴더를 지워 주세요`);
  const card = talk.getByTestId("approval-card").filter({ hasText: asked.command });
  await card.getByRole("button", { name: asked.decision }).click({ timeout: 30_000 });
  const approval = talk.getByRole("group", { name: `폴더째 삭제 · ${asked.decision}` });
  await expect(approval).toBeVisible({ timeout: 30_000 });
  await expect(talk.getByTestId("talk-reply").last()).toHaveText(asked.reply, { timeout: 30_000 });

  await page.reload();
  await expect(question).toBeVisible({ timeout: 30_000 });
  await expect(approval).toBeVisible();
  await approval.scrollIntoViewIfNeeded();
  const file = `folded-names-${page.viewportSize()?.width}.png`;
  await page.screenshot({ path: process.env.LINA_SHOTS ? `${process.env.LINA_SHOTS}/${file}` : info.outputPath(file) });
});
