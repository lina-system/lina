import { expect, test } from "@playwright/test";
import { coreEnv, coreShot, runSql, seedSql, withToken } from "./helpers";

const { token, store } = coreEnv();
const review = "SELECT goal FROM goals.reports WHERE report_id = 'rep_760000000001'";

test("a goal keeps parallel steps, their evidence and the chat destination through a stop", async ({ page }, info) => {
  test.skip(!token || !store, "Requires the disposable core and its test database");
  if (!store) return;
  seedSql(store, "goal-plan.sql", import.meta.url, `SELECT count(*) FROM (${review}) AS plan`);
  const change = (stop: boolean) => runSql(store, `WITH changed AS (
    UPDATE goals.runs r SET state = '${stop ? "cancelled" : "running"}', claim = ${stop ? "NULL" : "gen_random_uuid()"},
      line = ${stop ? "'Three entries confirmed'" : "NULL"}, state_at = now()
    FROM goals.tasks t WHERE t.task_id = r.task_id AND t.goal_id::text = (${review}) AND t.n = 2 RETURNING t.task_id)
    INSERT INTO public.events (source, kind, id) SELECT 'goals', 'task', task_id::text FROM changed`);
  const records = () => runSql(store, `SELECT string_agg(i.title || '/' || i.state || '/' || coalesce(r.state, '-'), ',' ORDER BY t.n)
    FROM goals.items i JOIN goals.tasks t ON i.item_id = t.task_id LEFT JOIN goals.runs r ON r.task_id = t.task_id
    WHERE t.goal_id::text = (${review})`);
  const setGoal = (stop: boolean) => runSql(store, `WITH changed AS (
    UPDATE goals.goals SET state = '${stop ? "stopped" : "open"}', line = '${stop ? "Review stopped" : "Review in progress"}',
      state_why = '${stop ? "Paused" : ""}' WHERE goal_id::text = (${review}) RETURNING goal_id)
    INSERT INTO public.events (source, kind, id) SELECT 'goals', 'goal', goal_id::text FROM changed`);
  setGoal(false);
  change(false);
  await withToken(page, token, "/app/#/talk/mock");
  const card = (title: string) => page.getByTestId("item-card").getByText(title, { exact: true });
  const plan = page.getByTestId("goal-plan"), rows = plan.getByTestId("row"), states = rows.getByTestId("state");
  await card("New assignment").click();
  await expect(plan).toHaveText("계획 없음");
  await page.getByTestId("side-close").click();
  await card("Review records").click();
  await expect(rows.locator(".title")).toHaveText(["Collect records", "Review entries", "Check dates", "Choose format", "Publish notes"]);
  await expect(states).toHaveText(["완료", "진행 중", "진행 중", "대기", "예정"]);
  await expect(plan.locator("summary").first()).toHaveText("계획");
  await expect(rows.nth(2)).toBeInViewport({ ratio: 1 });
  await expect(plan.getByText("Review plan")).toBeVisible();
  await expect(plan.getByText("Which format?")).toBeVisible();
  const before = records();
  expect(before).toContain("Review entries/running/running,Check dates/running/running,Choose format/waiting/-,Publish notes/not_started/-");
  console.log("Before stop", before);
  await coreShot(page, info, `plan-${info.project.name}.png`);
  change(true);
  await expect(states).toHaveText(["완료", "중단됨", "진행 중", "대기", "예정"], { timeout: 10000 });
  const after = records();
  expect(after).toMatch(/Review entries\/(running|stopped)\/cancelled,Check dates\/running\/running/);
  console.log("After stop", after);
  const head = page.getByTestId("screen-goal").getByTestId("state").first();
  await expect(head).toHaveText("진행 중");
  await coreShot(page, info, `stop-${info.project.name}.png`);
  await rows.nth(1).getByRole("link").click();
  await expect(page.getByTestId("item-history")).toContainText("Three entries confirmed");
  await page.getByTestId("side-back").click();
  await plan.getByText("Review plan").click();
  await expect(page.getByTestId("report")).toContainText("Review dates and entries separately.");
  await page.getByTestId("side-close").click();
  await expect(page).toHaveURL(/#\/talk\/mock$/);
  const chat = page.getByTestId("item-card").filter({ hasText: "Review records" });
  const list = page.getByTestId("goal-row").filter({ hasText: "Review records" });
  for (const stop of [false, true]) {
    if (stop) setGoal(true);
    const line = stop ? "Review stopped" : "Review in progress";
    await expect(chat.locator(".item-card-status")).toHaveText(line);
    await page.goto("/app/#/todos");
    await expect(list.locator(".goal-status")).toHaveText(line);
    await list.getByText("Review records", { exact: true }).click();
    await expect(page.getByTestId("goal-line")).toHaveText(line);
    await expect(head).toHaveText(stop ? "중단됨" : "진행 중");
    await coreShot(page, info, `goal-${stop ? "stopped" : "partial"}-${info.project.name}.png`);
    await page.goto("/app/#/talk/mock");
  }
});
