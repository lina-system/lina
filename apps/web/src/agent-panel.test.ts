import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentSettings, Automation } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(cleanup);

const settings = (extra: object = {}) => ({ kind: "data" as const, at: 1, data: { timezone: "UTC", reasoning_effort: "medium", relationship: "아직 관계 기록이 없어요.", ...extra } as AgentSettings });
const automation = (fields: Partial<Automation>): Automation => ({ id: "00000000-0000-4000-8000-0000000b0001", revision: 1, kind: "routine", name: "Routine", when: "0 8 * * * UTC", state: "on", next_run: null, fires: [], ...fields });

function withAutomations(source: SyntheticSource, automations: readonly Automation[]): void {
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (...args: Parameters<typeof read>) =>
    args[0] === "automations" ? { kind: "data", at: 1, data: { automations } } : read(...args)) as typeof source.read);
}

test("the agent page says what the agent does now and its tastes, and never a mood, a step or the fixed relationship line", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "agentSettings").mockResolvedValue(settings({ taste_summary: "Tends to favor quiet jazz.", relationship: "친밀도 4단계", mood: "glad", affection: 4 }));
  const view = await openApp("#/talk/ag-1/me", { source });
  const side = await view.findByTestId("side-panel"), panel = within(side);
  expect((await panel.findByRole("list", { name: "취향" })).textContent).toBe("Tends to favor quiet jazz.");
  const now = panel.getByRole("list", { name: "지금 하는 일" });
  expect(now.textContent).toBe("릴리스 노트 정리진행 중");
  expect(side.textContent).not.toMatch(/친밀도|요즘 사이|glad|affection/);
  expect(side.querySelector("meter, progress, [role=meter], [role=progressbar]")).toBeNull();
  fireEvent.click(within(now).getByRole("button"));
  await waitFor(() => expect(location.hash).toBe("#/talk/ag-1/items/G1"));
});

test("an agent with no running goal rests, and what has no data or is refused draws no section", async () => {
  const source = new SyntheticSource();
  for (const row of source.scene.rows) if (row.agent === "ag-2" && row.kind === "goal" && row.state === "running") row.state = "waiting";
  const read = vi.spyOn(source, "agentSettings").mockResolvedValue({ kind: "failed", denied: true, offline: false, at: 1 });
  const view = await openApp("#/talk/ag-2/me", { source });
  const panel = within(await view.findByTestId("side-panel"));
  expect((await panel.findByRole("list", { name: "지금 하는 일" })).textContent).toBe("쉬는 중");
  await waitFor(() => expect(panel.getByRole("button", { name: /^반복 작업/ }).textContent).toContain("없음"));
  expect(read).toHaveBeenCalledWith("ag-2");
  expect(panel.getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent)).toEqual(["지금 하는 일", "목표", "기록과 설정"]);
});

test("a pause on the agent page is the state the automations screen shows, and a resume there comes back", async () => {
  const view = await openApp("#/talk/ag-1/me");
  const panel = within(await view.findByTestId("side-panel"));
  fireEvent.click(await panel.findByRole("button", { name: "아침 요약 일시 중지" }));
  await panel.findByRole("button", { name: "아침 요약 재개" });
  fireEvent.click(panel.getByRole("button", { name: /^반복 작업/ }));
  const row = await within(await panel.findByRole("list", { name: "반복 작업" })).findByRole("button", { name: /아침 요약/ });
  expect(row.textContent).toContain("일시 중지됨");
  fireEvent.click(row);
  fireEvent.click(await panel.findByRole("button", { name: "재개" }));
  await panel.findByRole("button", { name: "일시 중지" });
  fireEvent.click(panel.getByTestId("side-back"));
  fireEvent.click(panel.getByTestId("side-back"));
  await panel.findByRole("button", { name: "아침 요약 일시 중지" });
});

test("live routines and watches read in plain words, and a refused pause says so and keeps the record", async () => {
  const source = new SyntheticSource();
  withAutomations(source, [
    automation({ id: "a", name: "Weekday mail", when: "30 9 * * 1-5 UTC" }),
    automation({ id: "b", name: "Odd hours", when: "5,35 9-17 * * 1 UTC", next_run: 1_767_225_600 }),
    automation({ id: "c", name: "Price", kind: "monitor", when: "price below 10", state: "watching" }),
    automation({ id: "d", name: "Old watch", kind: "monitor", state: "ended" }),
    automation({ id: "e", name: "Look again", kind: "follow_up", state: "waiting" }),
  ]);
  vi.spyOn(source, "changeAutomation").mockResolvedValue({ ok: false, status: 403, detail: null });
  const view = await openApp("#/talk/ag-1/me", { source });
  const list = within(await view.findByTestId("side-panel")).findByRole("list", { name: "반복 작업과 모니터" });
  const rows = within(await list).getAllByRole("listitem");
  expect(rows).toHaveLength(3);
  expect(rows[0].textContent).toContain("평일 09:30 UTC");
  expect(rows[1].textContent).toMatch(/다음 실행 · /);
  expect(rows[1].textContent).not.toContain("9-17");
  expect(rows[2].textContent).toBe("Price모니터 · 감시 중price below 10");
  expect(within(rows[2]).getAllByRole("button")).toHaveLength(1);
  fireEvent.click(within(rows[0]).getByRole("button", { name: "Weekday mail 일시 중지" }));
  expect(await within(rows[0]).findByRole("alert")).toBeTruthy();
  expect(rows[0].textContent).toContain("사용 중");
});
