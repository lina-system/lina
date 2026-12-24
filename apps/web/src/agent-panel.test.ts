import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentSettings, AgentTalkHistory, Automation } from "../../client/src/api/client";
import { dateClock } from "../../client/src/time";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate, parse } from "./router";
import { openApp, openGate } from "./test/helpers";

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
  const now = panel.getByRole("group", { name: "지금 하는 일" });
  expect(now.textContent).toBe("진행 중 · 릴리스 노트 정리");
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
  expect((await panel.findByRole("group", { name: "지금 하는 일" })).textContent).toBe("쉬는 중");
  await waitFor(() => expect(panel.getByRole("button", { name: /^반복 작업/ }).textContent).toContain("없음"));
  expect(read).toHaveBeenCalledWith("ag-2");
  expect(panel.getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent)).toEqual(["목표", "기록과 설정"]);
});

test("a pause in the agent's list is the state its detail and the agent page show, and a resume there comes back", async () => {
  const view = await openApp("#/talk/ag-1/automations");
  const panel = within(await view.findByTestId("side-panel")), pause = await panel.findByRole("switch", { name: "아침 요약 사용 중" });
  expect(pause.getAttribute("aria-checked")).toBe("true");
  fireEvent.click(pause);
  await waitFor(() => expect(pause.getAttribute("aria-checked")).toBe("false"));
  fireEvent.click(panel.getByRole("button", { name: /^아침 요약/ }));
  fireEvent.click(await panel.findByRole("button", { name: "재개" }));
  await panel.findByRole("button", { name: "일시 중지" });
  fireEvent.click(panel.getByTestId("side-back"));
  expect((await panel.findByRole("switch", { name: "아침 요약 사용 중" })).getAttribute("aria-checked")).toBe("true");
  fireEvent.click(panel.getByTestId("side-back"));
  expect((await panel.findByRole("button", { name: /^반복 작업/ })).textContent).toContain("사용 중 2");
});

test("a refresh that fails keeps the routines on the page and says so", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  const view = await openApp("#/talk/ag-1/automations", { source });
  const panel = within(await view.findByTestId("side-panel"));
  await panel.findByRole("button", { name: /^아침 요약/ });
  vi.spyOn(source, "read").mockImplementation((async (...args: Parameters<typeof read>) =>
    args[0] === "automations" ? { kind: "failed", denied: false, offline: false, at: 1 } : read(...args)) as typeof source.read);
  await act(async () => { await view.store.invalidate([["automations", "ag-1"]]); });
  expect(await panel.findByRole("alert")).toBeTruthy();
  expect(panel.getByRole("button", { name: /^아침 요약/ })).toBeTruthy();
});

test("routines and watches read in plain words by kind, and a refused pause says so and keeps the record", async () => {
  const source = new SyntheticSource();
  withAutomations(source, [
    automation({ id: "a", name: "Weekday mail", when: "30 9 * * 1-5 UTC" }),
    automation({ id: "b", name: "Odd hours", when: "5,35 9-17 * * 1 UTC", next_run: 1_767_268_800 }),
    automation({ id: "c", name: "Price", kind: "monitor", when: "price below 10", state: "watching" }),
  ]);
  vi.spyOn(source, "changeAutomation").mockResolvedValue({ ok: false, status: 403, detail: null });
  const view = await openApp("#/talk/ag-1/automations", { source });
  const panel = within(await view.findByTestId("side-panel"));
  const [mail, odd] = within(await panel.findByRole("list", { name: "정기 실행" })).getAllByRole("listitem");
  expect(mail.textContent).toContain("평일 09:30 UTC");
  expect(odd.textContent).toMatch(/다음 실행1월 1일 \(목\) \d\d:\d\d/);
  expect(odd.textContent).not.toContain("9-17");
  const [price] = within(panel.getByRole("list", { name: "모니터" })).getAllByRole("listitem");
  expect(price.textContent).toBe("Price감시 중price below 10");
  expect(within(price).queryByRole("switch")).toBeNull();
  const pause = within(mail).getByRole("switch");
  fireEvent.click(pause);
  expect(await within(mail).findByRole("alert")).toBeTruthy();
  expect(pause.getAttribute("aria-checked")).toBe("true");
});

test("on a phone the panel waits for the chat's history, then says the turn that is going", async () => {
  const source = new SyntheticSource(), history = openGate();
  for (const row of source.scene.rows) if (row.agent === "ag-2" && row.kind === "goal" && row.state === "running") row.state = "waiting";
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
    await history.promise;
    return { kind: "data", at: 1, data: { agent, session_id: "s", messages: [{ id: "m1", role: "user", content: "정리해 줘", timestamp: 1, state: "running" }] } as AgentTalkHistory };
  });
  const view = await openApp("#/talk/ag-2/me", { source, wide: false });
  const person = within(await view.findByTestId("agent-person"));
  await waitFor(() => expect(view.store.status("items")).toBe("ok"));
  expect(person.queryByRole("group", { name: "지금 하는 일" })).toBeNull();
  history.open();
  expect((await person.findByRole("group", { name: "지금 하는 일" })).textContent).toBe("답하는 중");
});

test("a monitor and a follow-up count as going, and read without the core's own notation", async () => {
  const due = Date.parse("2026-12-25T09:00:00+09:00") / 1000, source = new SyntheticSource();
  withAutomations(source, [
    automation({ id: "a", name: "Seats", kind: "monitor", when: "open_seats at_least 2 seats", measure: "open_seats", direction: "at_least", threshold: 2, unit: "seats", state: "watching", next_run: due }),
    automation({ id: "b", name: "Reply", kind: "follow_up", when: "2026-12-25T09:00:00+09:00 Asia/Seoul", state: "waiting", next_run: due + 60 }),
    automation({ id: "c", name: "Sent", kind: "follow_up", when: "2026-12-25T09:00:00+09:00 Asia/Seoul", state: "fired" }),
  ]);
  const view = await openApp("#/talk/ag-1/automations", { source });
  const panel = within(await view.findByTestId("side-panel"));
  expect((await panel.findByRole("list", { name: "모니터" })).textContent).toContain("open_seats 2 seats 이상");
  expect(panel.getByText(`감시 중 1 · 대기 중 1 · 다음 실행 ${dateClock(due)}`)).toBeTruthy();
  const [waiting, sent] = within(panel.getByRole("list", { name: "후속 확인" })).getAllByRole("listitem");
  expect(waiting.textContent).not.toContain("2026-12-25T");
  expect(sent.textContent).toBe(`Sent실행됨${dateClock(due)}`);
});

test("tastes come back with the next change after a read that failed", async () => {
  const source = new SyntheticSource();
  const read = vi.spyOn(source, "agentSettings").mockResolvedValueOnce({ kind: "failed", offline: true, at: 1 }).mockResolvedValue(settings({ taste_summary: "Quiet jazz." }));
  const view = await openApp("#/talk/ag-1/me", { source });
  const panel = within(await view.findByTestId("side-panel"));
  await waitFor(() => expect(read).toHaveBeenCalled());
  await act(async () => { await view.store.invalidate([["automations", "ag-1"]]); });
  expect((await panel.findByRole("list", { name: "취향" })).textContent).toBe("Quiet jazz.");
});

test("a read that failed is made again once, also when the change came while it was open, and never twice at a time", async () => {
  const source = new SyntheticSource(), held = openGate(), failed = { kind: "failed", offline: true, at: 1 } as const;
  const read = vi.spyOn(source, "agentSettings").mockResolvedValueOnce(failed)
    .mockImplementationOnce(async () => { await held.promise; return failed; }).mockResolvedValue(settings({ taste_summary: "Quiet jazz." }));
  const view = await openApp("#/talk/ag-1/me", { source });
  const panel = within(await view.findByTestId("side-panel")), change = () => act(async () => view.store.notify());
  await change();
  expect(read).toHaveBeenCalledTimes(2);
  await change();
  await change();
  expect(read).toHaveBeenCalledTimes(2);
  held.open();
  expect((await panel.findByRole("list", { name: "취향" })).textContent).toBe("Quiet jazz.");
  expect(read).toHaveBeenCalledTimes(3);
});

test("a chat opened again says nothing of the agent's turn until its history is read again", async () => {
  const source = new SyntheticSource(), again = openGate(), history = source.agentTalkHistory.bind(source);
  for (const row of source.scene.rows) if (row.agent === "ag-2" && row.kind === "goal" && row.state === "running") row.state = "waiting";
  let working = false;
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
    if (agent !== "ag-2") return history(agent);
    if (working) await again.promise;
    return { kind: "data", at: 1, data: { agent, session_id: "s", messages: working ? [{ id: "m1", role: "user", content: "정리해 줘", timestamp: 1, state: "running" }] : [] } as AgentTalkHistory };
  });
  const view = await openApp("#/talk/ag-2/me", { source, wide: false });
  const now = async () => within(await view.findByTestId("agent-person"));
  expect((await (await now()).findByRole("group", { name: "지금 하는 일" })).textContent).toBe("쉬는 중");
  await act(async () => navigate({ name: "talk", id: "ag-1" }));
  working = true;
  await act(async () => navigate(parse("#/talk/ag-2/me")));
  await waitFor(async () => expect((await now()).queryByRole("group", { name: "지금 하는 일" })).toBeNull());
  again.open();
  expect((await (await now()).findByRole("group", { name: "지금 하는 일" })).textContent).toBe("답하는 중");
});

test("a refused pause is no longer said once the routine has changed", async () => {
  const source = new SyntheticSource(), change = source.changeAutomation.bind(source);
  vi.spyOn(source, "changeAutomation").mockResolvedValueOnce({ ok: false, status: 503, detail: null });
  const view = await openApp("#/talk/ag-1/automations", { source });
  const panel = within(await view.findByTestId("side-panel")), pause = await panel.findByRole("switch", { name: "아침 요약 사용 중" });
  fireEvent.click(pause);
  await panel.findByRole("alert");
  const { automations } = view.store.get("automations", "ag-1")!;
  await act(async () => { await change("ag-1", automations[0].id, "pause"); await view.store.invalidate([["automations", "ag-1"]]); });
  await waitFor(() => expect(pause.getAttribute("aria-checked")).toBe("false"));
  expect(panel.queryByRole("alert")).toBeNull();
});
