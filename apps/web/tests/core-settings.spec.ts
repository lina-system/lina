import { expect, test } from "@playwright/test";
import { coreEnv, coreShot, findClippedText, runSql, withToken } from "./helpers";
import type { DndState, DndStatus, ModelUsesView, Routes } from "../../client/src/api/client";

const { token, store } = coreEnv();
const api = "/api/lina/settings";
const dnd = `${api}/dnd`;
const owner = { "X-Forwarded-For": "100.64.0.1" };
test.use({ serviceWorkers: "block", extraHTTPHeaders: owner });
test.skip(!token || !store || process.env.LINA_DISPOSABLE_SETTINGS !== "1", "Requires a disposable core and owner device");

test("shared quiet hours, timed changes, retry and settings after reopening", async ({ page, request }, info) => {
  const headers = { ...owner, "X-Lina-Token": token! };
  async function read<T>(path: string): Promise<T> {
    const response = await request.get(path, { headers });
    expect(response.status()).toBe(200);
    return response.json();
  }
  const state = () => read<DndStatus>(dnd);
  const set = async (data: DndState) => expect((await request.put(dnd, { headers, data })).status()).toBe(200);
  const person = page.getByTestId("person"), toggle = page.getByTestId("dnd-toggle"), hours = page.getByTestId("settings-dnd");
  const start = hours.getByLabel("시작"), end = hours.getByLabel("종료");
  const save = hours.getByRole("button", { name: "저장" });
  const capture = async (name: string) => {
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    for (const target of await page.locator("[data-testid=dnd-toggle], .dnd-hours input, .model-use-fields select").all()) {
      const style = await target.evaluate((el) => ({ radius: getComputedStyle(el).borderRadius, token: getComputedStyle(el).getPropertyValue("--r-block").trim(), height: el.getBoundingClientRect().height }));
      expect(style.radius).toBe(style.token);
      expect(style.height).toBeGreaterThanOrEqual(44);
    }
    await coreShot(page, info, `${info.project.name}-${name}.png`);
  };
  const section = (name: string) => page.goto(`/app/#/settings/${name}`);
  const alerts = async () => { await page.getByTestId("profile-settings").click(); await page.getByTestId("index-alerts").getByRole("link").click(); };
  await set({ enabled: false, zone: "UTC" });
  await withToken(page, token, "/app/#/talk");
  await page.getByTestId("nav-settings").click();
  await person.click();
  await page.getByTestId("profile-menu").waitFor();
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  await capture("off");
  await set({ enabled: true, until: new Date(Date.now() + 3500).toISOString(), zone: "UTC" });
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  await expect(toggle).toHaveAttribute("aria-checked", "false", { timeout: 8000 });
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  expect((await state()).enabled).toBe(true);
  await capture("on");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  const until = new Date(Date.now() + 3600000);
  await set({ enabled: true, until: until.toISOString(), zone: "UTC" });
  await expect(toggle).toContainText(`${await page.evaluate((iso) => new Date(iso).toTimeString().slice(0, 5), until.toISOString())}까지`);
  await capture("timed");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  expect((await state()).until).toBeUndefined();
  const time = (hours: number) => new Date(Date.now() + hours * 3600000).toISOString().slice(11, 16);
  const schedule = { daily_start: time(-1), daily_end: time(1), zone: "UTC" };
  await set(schedule);
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  const released = await state();
  expect(released).toMatchObject({ ...schedule, active: false, override_until_next_window: expect.any(String) });
  await alerts();
  await expect(start).toHaveValue(schedule.daily_start);
  const earlier = time(-2);
  await start.fill(earlier);
  await start.fill(schedule.daily_start);
  await save.click();
  await expect(hours.getByRole("button", { name: "시간 삭제" })).toBeVisible();
  expect(await state()).toMatchObject(released);
  await page.goto("/app/#/talk");
  await page.getByTestId("nav-settings").click();
  await person.click();
  await page.getByTestId("profile-menu").waitFor();
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  expect((await state()).override_until_next_window).toBeUndefined();
  await set({ ...schedule, override_until_next_window: new Date(Date.now() - 3600000).toISOString() });
  const resumed = await state();
  expect(resumed).toMatchObject({ ...schedule, enabled: false, active: true });
  expect(resumed.override_until_next_window).toBeUndefined();
  await alerts();
  await expect(start).toHaveValue(schedule.daily_start);
  await start.fill(earlier);
  const release = { ...schedule, enabled: false, override_until_next_window: released.override_until_next_window };
  await set(release);
  await save.click();
  await expect.poll(state).toMatchObject({ ...release, daily_start: earlier, active: false });
  await hours.getByRole("button", { name: "시간 삭제" }).click();
  await expect(start).toHaveValue("");
  const cleared = await state();
  expect(cleared.daily_start).toBeUndefined();
  expect(cleared.override_until_next_window).toBeUndefined();
  await expect(hours.getByRole("switch")).toHaveCount(0);
  await start.fill("22:15");
  await end.fill("07:10");
  await page.route("**/api/lina/settings/dnd", async (route) => {
    if (route.request().method() !== "PUT") return route.continue();
    await route.continue({ postData: JSON.stringify({ daily_start: "22:15" }) });
  });
  const failed = page.waitForResponse((r) => r.url().endsWith(dnd) && r.request().method() === "PUT");
  await save.click();
  expect((await failed).status()).toBe(422);
  await expect(hours.locator(".write-error")).toBeVisible();
  await expect(start).toHaveValue("22:15");
  expect((await state()).daily_start).toBeUndefined();
  await page.unroute("**/api/lina/settings/dnd");
  await save.click();
  await expect(save).toBeDisabled();
  await expect.poll(state).toMatchObject({ daily_start: "22:15", daily_end: "07:10", zone: "UTC" });
  await page.reload();
  await expect(start).toHaveValue("22:15");
  await expect(end).toHaveValue("07:10");
  await section("models");
  await expect(page.getByTestId("model-gateway")).toContainText("연결됨");
  await expect(page.getByTestId("model-use-embedding").locator("select,button")).toHaveCount(0);
  const goal = page.getByTestId("model-use-goal"), model = goal.locator("select").first();
  const previous = await model.inputValue();
  await model.selectOption({ index: previous ? 0 : 1 });
  const selected = await model.inputValue();
  if (selected) await goal.locator("select").last().selectOption("medium");
  const patched = page.waitForResponse((r) => r.url().endsWith("/settings/models/uses") && r.request().method() === "PATCH");
  await page.getByTestId("model-uses").getByRole("button", { name: "저장" }).click();
  expect((await patched).status()).toBe(200);
  expect((await read<ModelUsesView>(`${api}/models/uses`)).uses.goal?.model ?? "").toBe(selected);
  const usagePath = "/api/lina/usage/agents";
  const before = await read<Routes["agentUsage"]>(usagePath);
  await section("usage");
  await expect(page.getByTestId("usage-total")).toBeVisible();
  await page.goto("/app/#/talk");
  await expect(page.getByTestId("usage-total")).toHaveCount(0);
  const charged = runSql(store!, `INSERT INTO public.model_calls (agent_id, purpose, model, usage, started_at, duration_ms, failed, texts)
    SELECT agent_id, 'search', 'fixture', '{"total_tokens":137}', now(), 10, false, 1 FROM world.agents ORDER BY agent_id LIMIT 1
    RETURNING agent_id`);
  await page.getByTestId("nav-settings").click();
  await page.getByTestId("me-settings").getByRole("link").click();
  await page.getByTestId("index-models").getByRole("link").click();
  await expect(model).toHaveValue(selected);
  await capture("models");
  await section("alerts");
  await expect(start).toHaveValue("22:15");
  await capture("settings");
  await section("usage");
  const usage = await read<Routes["agentUsage"]>(usagePath);
  expect(usage.total.today).toBe(before.total.today + 137);
  expect(usage.agents.find((a) => a.agent === charged)?.today).toBe((before.agents.find((a) => a.agent === charged)?.today ?? 0) + 137);
  const connections = await read<Routes["connections"]>("/api/lina/connections");
  const agents = page.getByTestId("usage-agent");
  await expect(agents).toHaveCount(usage.agents.length);
  for (const [index, agent] of usage.agents.entries()) {
    await expect(agents.nth(index).locator(".usage-period")).toHaveCount(3);
    for (const [column, period] of (["today", "week", "month"] as const).entries()) {
      await expect(agents.nth(index).locator(".usage-period").nth(column)).toContainText(agent[period].toLocaleString("ko-KR"));
    }
  }
  for (const [column, period] of (["today", "week", "month"] as const).entries()) {
    await expect(page.getByTestId("usage-total").locator(".usage-period").nth(column)).toContainText(usage.total[period].toLocaleString("ko-KR"));
  }
  await capture("usage");
  for (const [name, id] of [["usage", "settings-usage"], ["connections", "settings-connections"], ["models", "model-use-goal"], ["models", "model-use-embedding"], ["alerts", "settings-dnd"]] as const) {
    await section(name);
    await expect(page.getByTestId(id)).toBeVisible();
    if (name === "connections") await expect(page.getByTestId("connection")).toHaveCount(connections.connections.length);
    expect(await findClippedText(page.getByTestId(id)), id).toEqual([]);
  }
  await hours.getByRole("button", { name: "시간 삭제" }).click();
  await expect(start).toHaveValue("");
  expect((await state()).daily_start).toBeUndefined();
});
