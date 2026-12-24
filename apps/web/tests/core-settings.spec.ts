import { expect, test } from "@playwright/test";
import { coreEnv, coreShot, findClippedText, runSql, withToken } from "./helpers";
import type { DndState, DndStatus, Routes, SettingsModels } from "../../client/src/api/client";

const { token, store } = coreEnv();
const api = "/api/lina/settings";
const dnd = `${api}/dnd`;
const owner = { "X-Forwarded-For": "100.64.0.1" };
test.use({ serviceWorkers: "block", extraHTTPHeaders: owner });
test.skip(!token || !store || process.env.LINA_DISPOSABLE_SETTINGS !== "1", "Requires a disposable core and owner device");

test("shared do-not-disturb, timed changes and settings after reopening", async ({ page, request }, info) => {
  const headers = { ...owner, "X-Lina-Token": token! };
  async function read<T>(path: string): Promise<T> {
    const response = await request.get(path, { headers });
    expect(response.status()).toBe(200);
    return response.json();
  }
  const state = () => read<DndStatus>(dnd);
  const set = async (data: DndState) => expect((await request.put(dnd, { headers, data })).status()).toBe(200);
  const person = page.getByTestId("person"), toggle = page.getByTestId("dnd-toggle");
  const capture = async (name: string) => {
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    for (const target of await page.locator("[data-testid=dnd-toggle]").all()) {
      const style = await target.evaluate((el) => ({ radius: getComputedStyle(el).borderRadius, token: getComputedStyle(el).getPropertyValue("--r-block").trim(), height: el.getBoundingClientRect().height }));
      expect(style.radius).toBe(style.token);
      expect(style.height).toBeGreaterThanOrEqual(44);
    }
    await coreShot(page, info, `${info.project.name}-${name}.png`);
  };
  const section = (name: string) => page.goto(`/app/#/settings/${name}`);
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
  await set({ enabled: false, zone: "UTC" });
  // The app has no page for the models by use. The core keeps their route and the saved choices.
  const usesPath = `${api}/models/uses`, { provider, id } = (await read<SettingsModels>(`${api}/models`)).models[0];
  const goal = { model: `${provider}/${id}`, reasoning_effort: "medium" }, revision = (await request.get(api, { headers })).headers().etag;
  expect((await request.patch(usesPath, { headers: { ...headers, "If-Match": revision }, data: { goal } })).status()).toBe(200);
  await section("models");
  await expect(page.getByTestId("screen-settings")).toBeVisible();
  await expect(page).toHaveURL(/#\/settings$/);
  await section("connections");
  await expect(page.getByTestId("model-gateway")).toContainText("연결됨");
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
  await page.getByTestId("index-connections").getByRole("link").click();
  await expect(page.getByTestId("settings-connections")).toBeVisible();
  await capture("connections");
  await section("alerts");
  await expect(page.getByTestId("push-row")).toBeVisible();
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
    await expect(page.getByTestId("usage-total").locator(".usage-period, dd").nth(column)).toContainText(usage.total[period].toLocaleString("ko-KR"));
  }
  await capture("usage");
  for (const [name, id] of [["usage", "settings-usage"], ["connections", "settings-connections"], ["connections", "settings-gateway"], ["alerts", "push-row"]] as const) {
    await section(name);
    await expect(page.getByTestId(id)).toBeVisible();
    if (name === "connections") await expect(page.getByTestId("connection")).toHaveCount(connections.connections.length);
    expect(await findClippedText(page.getByTestId(id)), id).toEqual([]);
  }
  expect(await read(usesPath)).toMatchObject({ uses: { goal } });
});
