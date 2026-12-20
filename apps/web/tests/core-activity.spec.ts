import { expect, test, type Page, type Response } from "@playwright/test";
import { coreEnv, coreShot, runSql, seedSql, withToken } from "./helpers";
import { RUN_STATE_WORD, W } from "../../client/src/words";

const { token, store } = coreEnv();
test.use({ serviceWorkers: "block" });

const GOAL = "51750000-0000-4000-8000-000000000001", DONE_TASK = "51750000-0000-4000-8000-000000000011";

/** A new live task of the goal for each test, so every project and every rerun stops a run no other test touched. */
function liveRun(project: string): { task: string; run: string } {
  const [task, run] = runSql(store!, `WITH t AS (
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, after, state)
    SELECT gen_random_uuid(), '${GOAL}', max(n) + 1, '초안 쓰기 ' || ${sqlText(project)}, '초안이 저장됨', 'other', '', '{1}', 'planned'
    FROM goals.tasks WHERE goal_id = '${GOAL}' RETURNING task_id
  ), r AS (
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, claim, lease_until)
    SELECT gen_random_uuid(), task_id, 1, '', 'plan', 'running', gen_random_uuid(), now() + interval '1 hour' FROM t RETURNING run_id, task_id
  ), a AS (
    INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
    SELECT run_id, seq, kind, data::jsonb, now() - interval '1 minute' * (10 - seq) FROM r CROSS JOIN (VALUES
      (1, 'step', '{"id": "s1", "name": "Draft", "phase": "start", "intent": "초안 문단 쓰기", "failed": null}'),
      (2, 'subagent', '{"id": "a1", "agent": "writer", "state": "start", "model": "mock", "tokens": 1200}'),
      (3, 'file', '{"path": "notes/draft.md", "added": 18, "removed": 0}'),
      (4, 'command', '{"command": "npm run check:notes", "exit_code": null, "tail": []}'),
      (5, 'usage', '{"model": "mock", "tokens": 3400}'),
      (6, 'text', '{"message": "m1", "text": "초안의 첫 문단을 쓰고 있어요."}')
    ) AS line(seq, kind, data)
  )
  SELECT task_id || ' ' || run_id FROM r`).split(" ");
  return { task, run };
}
const sqlText = (text: string) => `'${text.replaceAll("'", "''")}'`;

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
    const answers = runAnswers(page), shot = info.project.name;
    await withToken(page, token, `/app/#/items/${DONE_TASK}`);
    const activity = page.getByRole("region", { name: W.runs });
    await expect(activity.getByText("notes/changes.md").first()).toBeVisible({ timeout: 30_000 });
    const proof = activity.locator(".act-block").filter({ hasText: "PR" });
    await expect(proof.locator(".act-row").first()).toContainText("notes/release");
    await expect(activity).not.toContainText("/forge/pulls");
    await expect(activity.getByRole("alert")).toHaveCount(0);
    await coreShot(page, info, `activity-done-${shot}.png`, true);

    await page.goto(`/app/#/items/${GOAL}`);
    await expect(page.getByTestId("screen-goal")).toContainText("릴리스 노트 정리", { timeout: 30_000 });
    await coreShot(page, info, `activity-goal-${shot}.png`, true);
    expect(answers.length).toBeGreaterThan(0);
    expect(answers.map((r) => `${r.status()} ${new URL(r.url()).pathname}`).filter((a) => a.startsWith("404"))).toEqual([]);
  });

  test("stop ends the live run on the core and queues no other attempt", async ({ page }, info) => {
    test.setTimeout(120_000);
    const { task, run } = liveRun(info.project.name), shot = info.project.name;
    await withToken(page, token, `/app/#/items/${task}`);
    const activity = page.getByRole("region", { name: W.runs });
    await expect(activity.getByText("초안의 첫 문단을 쓰고 있어요.")).toBeVisible({ timeout: 30_000 });
    await expect(activity.getByRole("status")).toContainText(RUN_STATE_WORD.running);
    await coreShot(page, info, `activity-running-${shot}.png`, true);

    const cancel = page.waitForResponse((r) => r.request().method() === "POST" && new URL(r.url()).pathname === `/api/lina/runs/${run}/cancel`);
    await activity.getByRole("button", { name: W.talkStop }).click();
    const answer = await cancel;
    expect(answer.status()).toBe(204);
    expect(new URL(answer.url()).searchParams.has("retry_silent")).toBe(false);
    await expect(activity.getByRole("status")).toContainText(RUN_STATE_WORD.cancelled, { timeout: 30_000 });
    await expect(activity.getByRole("button", { name: W.talkStop })).toHaveCount(0);
    expect(runSql(store!, `SELECT string_agg(state, ',' ORDER BY attempt) FROM goals.runs WHERE task_id = '${task}'`)).toBe("cancelled");
    await coreShot(page, info, `activity-stopped-${shot}.png`, true);
  });
});
