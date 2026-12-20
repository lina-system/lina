import { cleanup, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import type { RouteName, Routes } from "../../client/src/api/client";
import { App } from "./app";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { setWide } from "./test/helpers";
import { W } from "../../client/src/words";

class UsageSource extends SyntheticSource {
  readonly responses: Partial<Routes> = {};
  failedRoute?: RouteName;

  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    if (name === this.failedRoute) return { kind: "failed", offline: false, at: this.scene.now };
    const data = this.responses[name];
    return data === undefined ? super.read(name, id) : { kind: "data", data, at: this.scene.now };
  }
}

function settings(source: SyntheticSource, page = "usage") {
  setWide(false);
  window.history.replaceState(null, "", `/app/#/settings/${page}`);
  const store = new Store(source);
  return { ...render(<App store={store} />), store };
}

afterEach(cleanup);

test("a failed connection read stays distinct from an empty list and leaves usage available", async () => {
  const source = new UsageSource();
  source.failedRoute = "connections";
  const view = settings(source);
  await view.findByTestId("usage-total");
  navigate({ name: "setting", page: "connections" });
  await within(await view.findByTestId("settings-connections")).findByText(W.readFailed());
});

test("settings shows reported period totals, named agents, unattributed tokens and incomplete counts", async () => {
  const source = new UsageSource();
  const [first, second] = source.scene.agents.agents;
  const zero = { today: 0, week: 0, month: 0 };
  const counts = { unmeasured: { today: 0, week: 1, month: 1 }, failed: { today: 0, week: 0, month: 2 } };
  const empty = { ...zero, unmeasured: zero, failed: zero };
  source.responses.agentUsage = {
    at: source.scene.now, zone: "Asia/Seoul", version: 1, refinersIncluded: true, purposes: [],
    total: { today: 15, week: 62, month: 1234567, ...counts },
    agents: [
      { agent: second.id, today: 10, week: 57, month: 1234562, ...counts },
      { agent: first.id, ...empty },
    ],
    noAgent: { ...empty, today: 5, week: 5, month: 5 },
  };
  const view = settings(source);
  const total = await view.findByTestId("usage-total");
  for (const text of ["오늘 15", "이번 주 62", "미집계 1건", "이번 달 1,234,567", "실패 2건"]) expect(total.textContent).toContain(text);
  const rows = view.getAllByTestId("usage-agent");
  for (const text of [second.name, "오늘 10", "이번 주 57", "이번 달 1,234,562"]) expect(rows[0].textContent).toContain(text);
  for (const text of [first.name, "오늘 0", "이번 주 0", "이번 달 0"]) expect(rows[1].textContent).toContain(text);
  expect(view.getByTestId("usage-unassigned").textContent).toContain("오늘 5");
  navigate({ name: "setting", page: "connections" });
  await within(await view.findByTestId("settings-connections")).findByText(W.empty);
});

test("returning to settings refreshes period totals and the agent that used tokens", async () => {
  const source = new UsageSource();
  const agent = source.scene.agents.agents[0].id;
  const zero = { today: 0, week: 0, month: 0 };
  const sums = { ...zero, unmeasured: zero, failed: zero };
  const usage = { at: source.scene.now, zone: "UTC", version: 1, refinersIncluded: true, purposes: [], noAgent: sums };
  source.responses.agentUsage = { ...usage, total: sums, agents: [{ agent, ...sums }] };
  const view = settings(source);
  await view.findByTestId("usage-agent");
  await waitFor(() => expect(view.store.refreshes).toBeGreaterThan(1));
  expect(view.store.live).toBe("open");
  navigate({ name: "talks" });
  await waitFor(() => expect(view.queryByTestId("usage-total")).toBeNull());
  const updated = { ...sums, today: 37, week: 85, month: 109 };
  source.responses.agentUsage = { ...usage, total: updated, agents: [{ agent, ...updated }] };
  navigate({ name: "setting", page: "usage" });
  for (const id of ["usage-total", "usage-agent"]) {
    const row = within(await view.findByTestId(id));
    for (const value of ["37", "85", "109"]) await row.findByText(value);
  }
});

test("connection rows expose only names and status and neither group offers actions", async () => {
  const source = new UsageSource();
  const metadata = { at: source.scene.now, vault: "private-store" };
  source.responses.connections = { connections: [
    { ...metadata, name: "Calendar", ok: true, error: null },
    { ...metadata, name: "Mail", ok: false, error: "private-detail" },
  ] };
  const view = settings(source, "connections");
  const rows = await view.findAllByTestId("connection");
  expect(rows.map((row) => row.textContent)).toEqual([`Calendar${W.connected}`, `Mail${W.needsCheck}`]);
  const connections = view.getByTestId("settings-connections");
  expect(connections.innerHTML).not.toMatch(/private-store|private-detail/);
  expect(connections.querySelector("a, button, input, select, textarea")).toBeNull();
  navigate({ name: "setting", page: "usage" });
  await view.findByTestId("usage-total");
  expect(view.queryByTestId("usage-unassigned")).toBeNull();
  expect(view.getByTestId("settings-usage").querySelector("a, button, input, select, textarea")).toBeNull();
});
