import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import type { RouteName, Routes } from "../../client/src/api/client";
import { App } from "./app";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { setWide } from "./test/helpers";
import { usesOf, type UsageSums } from "../../client/src/model/usage";
import { SETTINGS_WORD as S } from "../../client/src/settings-words";
import { usageWords as U } from "../../client/src/usage-words";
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

function settings(source: SyntheticSource, page = "usage", wide = false) {
  setWide(wide);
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

test.each([true, false])("without a connected service the connections say so (wide %s)", async (wide) => {
  const view = settings(new UsageSource(), "connections", wide);
  await waitFor(() => expect(view.getByTestId("settings-connections").textContent).toBe(`${wide ? S.services : ""}${S.noServices}`));
});

test("settings shows reported period totals, named agents, unattributed tokens and incomplete counts", async () => {
  const source = new UsageSource();
  const [first, second] = source.scene.agents.agents;
  const zero = { today: 0, week: 0, month: 0 };
  const counts = { unmeasured: { today: 0, week: 1, month: 1 }, failed: { today: 0, week: 0, month: 2 } };
  const empty = { ...zero, unmeasured: zero, failed: zero };
  const total = { today: 15, week: 62, month: 1234567, ...counts };
  source.responses.agentUsage = {
    at: source.scene.now, zone: "Asia/Seoul", version: 1, refinersIncluded: true, purposes: [{ purpose: "turn", ...total }], total,
    agents: [
      { agent: second.id, today: 10, week: 57, month: 1234562, ...counts },
      { agent: first.id, ...empty },
    ],
    noAgent: { ...empty, today: 5, week: 5, month: 5 },
  };
  const view = settings(source);
  const shown = await view.findByTestId("usage-total");
  for (const text of ["오늘 15", "이번 주 62", "미집계 1건", "이번 달 1,234,567", "실패 2건"]) expect(shown.textContent).toContain(text);
  const rows = view.getAllByTestId("usage-agent");
  for (const text of [second.name, "오늘 10", "이번 주 57", "이번 달 1,234,562"]) expect(rows[0].textContent).toContain(text);
  for (const text of [first.name, "오늘 0", "이번 주 0", "이번 달 0"]) expect(rows[1].textContent).toContain(text);
  expect(view.getByTestId("usage-unassigned").textContent).toContain("오늘 5");
  navigate({ name: "setting", page: "connections" });
  await within(await view.findByTestId("settings-connections")).findByText(S.noServices);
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
  source.responses.agentUsage = { ...usage, purposes: [{ purpose: "turn", ...updated }], total: updated, agents: [{ agent, ...updated }] };
  navigate({ name: "setting", page: "usage" });
  for (const id of ["usage-total", "usage-agent"]) {
    const row = within(await view.findByTestId(id));
    for (const value of ["37", "85", "109"]) await row.findByText(value);
  }
});

test("connection rows expose only names and status, and usage offers nothing but the choice of a period", async () => {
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
  const controls = [...view.getByTestId("settings-usage").querySelectorAll("a, button, input, select, textarea")];
  expect(controls).toEqual(within(view.getByRole("radiogroup", { name: U.period })).getAllByRole("radio"));
});

type Purposes = Routes["agentUsage"]["purposes"];
const PURPOSES: readonly Purposes[number]["purpose"][] = ["turn", "goal_turn", "summary", "extraction", "promotion", "consolidation", "person", "sentence", "subagent", "comparison", "index", "search", "probe", "worker", "judge", "learning_review", "intake", "ask", "self"];
const OTHER: readonly (typeof PURPOSES)[number][] = ["sentence", "learning_review", "intake", "ask", "self"];

describe("usage by use", () => {
  const none = { today: 0, week: 0, month: 0 };
  const sums = (month: number, fields: Partial<UsageSums> = {}): UsageSums => ({ ...none, month, unmeasured: none, failed: none, ...fields });
  const add = (rows: readonly UsageSums[]) => rows.reduce((all, row) => {
    const plus = (a: typeof none, b: typeof none) => ({ today: a.today + b.today, week: a.week + b.week, month: a.month + b.month });
    return { ...plus(all, row), unmeasured: plus(all.unmeasured, row.unmeasured), failed: plus(all.failed, row.failed) };
  }, sums(0));
  const open = async (purposes: Purposes, wide: boolean) => {
    const source = new UsageSource(), total = add(purposes);
    source.responses.agentUsage = { at: source.scene.now, zone: "UTC", version: 1, refinersIncluded: true, purposes, total, noAgent: sums(0), agents: [{ agent: source.scene.agents.agents[0].id, ...total }] };
    const view = settings(source, "usage", wide);
    await view.findByTestId("usage-total");
    return view;
  };
  const rows = (view: ReturnType<typeof settings>) => view.queryAllByTestId("usage-use").map((row) => [...row.querySelectorAll(".usage-name, .usage-calls, .usage-share, .usage-tokens")].map((each) => each.textContent).join("|"));

  test.each([true, false])("each use says its share and its tokens in the chosen period, above the agents (wide %s)", async (wide) => {
    const view = await open([
      { purpose: "turn", ...sums(250, { today: 30, unmeasured: { today: 0, week: 0, month: 2 } }) },
      { purpose: "goal_turn", ...sums(500) }, { purpose: "worker", ...sums(100, { failed: { today: 1, week: 1, month: 1 } }) },
      { purpose: "judge", ...sums(150, { today: 10 }) },
    ], wide);
    expect(rows(view)).toEqual(["목표 작업|실패 1건|60%|600 토큰", "일반 대화|미집계 2건|25%|250 토큰", "하위 작업 · 검증|15%|150 토큰"]);
    fireEvent.click(view.getByRole("radio", { name: U.today }));
    expect(rows(view)).toEqual(["일반 대화|75%|30 토큰", "하위 작업 · 검증|25%|10 토큰", "목표 작업|실패 1건|0%|0 토큰"]);
    fireEvent.click(view.getByRole("radio", { name: U.week }));
    expect(rows(view)).toEqual(["목표 작업|실패 1건|0 토큰"]);
    expect(view.getByTestId("usage-uses").compareDocumentPosition(view.getByTestId("usage-agent")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  test.each([true, false])("a period without a call says so, with no share (wide %s)", async (wide) => {
    const view = await open([{ purpose: "turn", ...sums(5) }], wide);
    expect(rows(view)).toEqual(["일반 대화|100%|5 토큰"]);
    fireEvent.click(view.getByRole("radio", { name: U.today }));
    expect(rows(view)).toEqual([]);
    expect(view.getByTestId("usage-empty").textContent).toBe(S.noTokens);
    expect(view.getByTestId("usage-uses").textContent).not.toContain("%");
  });

  test("calls without a measure stay in sight and claim no share", async () => {
    const view = await open([{ purpose: "index", ...sums(0, { unmeasured: { today: 0, week: 0, month: 4 } }) }], true);
    expect(rows(view)).toEqual(["기억 임베딩|미집계 4건|0 토큰"]);
    expect(view.queryByTestId("usage-empty")).toBeNull();
  });

  test("a use too small for one per cent is not called nothing, and the rest is not called everything", async () => {
    const view = await open([{ purpose: "turn", ...sums(9_999) }, { purpose: "summary", ...sums(1) }], true);
    expect(rows(view)).toEqual(["일반 대화|99% 초과|9,999 토큰", "요약|1% 미만|1 토큰"]);
  });

  test("every purpose of the core counts once and the rows add up to the total, a purpose the contract does not list included", async () => {
    const sent = [...PURPOSES, "not_in_the_contract" as "turn"].map((purpose, index) => ({ purpose, ...sums(2 ** index, { failed: { today: 0, week: 0, month: 1 } }) }));
    const uses = usesOf({ purposes: sent }, "month");
    expect(uses.reduce((all, { tokens }) => all + tokens, 0)).toBe(add(sent).month);
    expect(uses.reduce((all, { failed }) => all + failed, 0)).toBe(sent.length);
    expect(uses.find(({ use }) => use === "other")!.tokens).toBe(OTHER.reduce((all, purpose) => all + 2 ** PURPOSES.indexOf(purpose), 2 ** PURPOSES.length));
    const view = await open(sent, true);
    expect(rows(view)).toHaveLength(uses.length);
    expect(uses).toHaveLength(7);
  });
});
