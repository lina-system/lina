import { expect, test, type Page, type Response } from "@playwright/test";
import { coreEnv, coreShot, runSql, seedSql, withToken } from "./helpers";
import { RUN_STATE_WORD, W } from "../src/words";

const { token, store } = coreEnv();
test.use({ serviceWorkers: "block" });

const GOAL = "51750000-0000-4000-8000-000000000001", DONE_TASK = "51750000-0000-4000-8000-000000000011";
const RUNNING = { wide: { task: "51750000-0000-4000-8000-000000000012", run: "51750000-0000-4000-8000-000000000022" },
  phone: { task: "51750000-0000-4000-8000-000000000013", run: "51750000-0000-4000-8000-000000000023" } } as const;

/** Every answer of the core's run routes while the page is open; none may be 404, which is how a missing route answers. */
function runAnswers(page: Page): Response[] {
  const answers: Response[] = [];
  page.on("response", (r) => { if (new URL(r.url()).pathname.startsWith("/api/lina/runs/")) answers.push(r); });
  return answers;
}

test.describe("worker-activity", () => {
  test.skip(!token || !store, "needs a local core (LINA_APP_TOKEN, LINA_STORE)");
  test.beforeAll(() => seedSql(store!, "worker-activity.sql", import.meta.url, `SELECT count(*) FROM goals.goals WHERE goal_id = '${GOAL}'`));

  test("a finished task reads its stored activity and its pull request by branch; its goal opens with no missing route", async ({ page }, info) => {
    test.setTimeout(120_000);
    const answers = runAnswers(page), width = page.viewportSize()?.width;
    await withToken(page, token, `/app/#/items/${DONE_TASK}`);
    const activity = page.getByRole("region", { name: W.runs });
    await expect(activity.getByText("notes/changes.md").first()).toBeVisible({ timeout: 30_000 });
    const proof = activity.locator(".act-block").filter({ hasText: "PR" });
    await expect(proof.locator(".act-row").first()).toContainText("notes/release");
    await expect(activity).not.toContainText("/forge/pulls");
    await expect(activity.getByRole("alert")).toHaveCount(0);
    await coreShot(page, info, `activity-done-${width}.png`, true);

    await page.goto(`/app/#/items/${GOAL}`);
    await expect(page.getByTestId("screen-goal")).toContainText("릴리스 노트 정리", { timeout: 30_000 });
    await coreShot(page, info, `activity-goal-${width}.png`, true);
    expect(answers.length).toBeGreaterThan(0);
    expect(answers.map((r) => `${r.status()} ${new URL(r.url()).pathname}`).filter((a) => a.startsWith("404"))).toEqual([]);
  });

  test("stop ends the live run on the core and queues no other attempt", async ({ page }, info) => {
    test.setTimeout(120_000);
    const { task, run } = RUNNING[info.project.name === "phone" ? "phone" : "wide"], width = page.viewportSize()?.width;
    await withToken(page, token, `/app/#/items/${task}`);
    const activity = page.getByRole("region", { name: W.runs });
    await expect(activity.getByText("초안의 첫 문단을 쓰고 있어요.")).toBeVisible({ timeout: 30_000 });
    await expect(activity.getByRole("status")).toContainText(RUN_STATE_WORD.running);
    await coreShot(page, info, `activity-running-${width}.png`, true);

    const cancel = page.waitForResponse((r) => r.request().method() === "POST" && new URL(r.url()).pathname === `/api/lina/runs/${run}/cancel`);
    await activity.getByRole("button", { name: W.talkStop }).click();
    const answer = await cancel;
    expect(answer.status()).toBe(204);
    expect(new URL(answer.url()).searchParams.has("retry_silent")).toBe(false);
    await expect(activity.getByRole("status")).toContainText(RUN_STATE_WORD.cancelled, { timeout: 30_000 });
    await expect(activity.getByRole("button", { name: W.talkStop })).toHaveCount(0);
    expect(runSql(store!, `SELECT string_agg(state, ',' ORDER BY attempt) FROM goals.runs WHERE task_id = '${task}'`)).toBe("cancelled");
    await coreShot(page, info, `activity-stopped-${width}.png`, true);
  });
});
