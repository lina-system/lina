import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { FINAL_LIMIT, finalItems, type GoalItem, type Items } from "../../client/src/api/client";
import type { ReadResult } from "../../client/src/data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

// A Tuesday: the fixture's goal finished on Monday, and its question was asked on the Saturday before.
beforeEach(() => { vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(new Date(2026, 3, 7, 12)); });
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); localStorage.clear(); });

async function activity(source = new SyntheticSource({ now: Date.now() / 1000 }), agent = "ag-1") {
  const app = await openApp(`#/talk/${agent}/activity`, { source });
  const panel = within(await app.findByTestId("side-activity"));
  return { app, panel, records: () => panel.queryAllByTestId("side-record").map((row) => row.dataset.id) };
}

test("the week holds what the agent finished or asked in it, and all adds the older ones", async () => {
  const { panel, records } = await activity();
  expect(records()).toEqual(["G4"]);
  const [finished] = panel.getAllByTestId("side-record");
  expect(finished.textContent).toContain("4월 6일 · 완료 · 처음 온 사람이 혼자 시작할 수 있게 정리함");
  fireEvent.click(panel.getByRole("button", { name: "전체" }));
  expect(records()).toEqual(["G4", "T2"]);
  expect(panel.getAllByTestId("side-record")[1].textContent).toContain("4월 4일 · 결정 필요");
  fireEvent.click(within(panel.getAllByTestId("side-record")[1]).getByRole("button"));
  await waitFor(() => expect(location.hash).toBe("#/talk/ag-1/items/T2"));
});

test("a week that the finished list has not reached the start of offers the rest", async () => {
  const source = new SyntheticSource({ now: Date.now() / 1000 }), read = source.read.bind(source);
  const mine = source.scene.rows.find((row): row is GoalItem => row.id === "G4")!;
  const others = Array.from({ length: FINAL_LIMIT }, (_, n) => ({ ...mine, id: `other-${n}`, agent: "ag-2", since: mine.since + 1 }));
  vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) => {
    if (name !== "items" || !id?.startsWith("final:")) return read(name as "items", id);
    return { kind: "data", at: Date.now() / 1000, data: { items: [...others, mine].slice(0, Number(id.split(":")[1])) } } satisfies ReadResult<Items>;
  }) as typeof source.read);
  const { panel, records } = await activity(source);
  expect(records()).toEqual([]);
  expect(panel.queryByText("없음")).toBeNull();
  fireEvent.click(panel.getByRole("button", { name: "더 보기" }));
  await waitFor(() => expect(records()).toEqual(["G4"]));
  expect(panel.queryByRole("button", { name: "더 보기" })).toBeNull();
});

test("a failed read of the finished list is not an empty week", async () => {
  const source = new SyntheticSource({ now: Date.now() / 1000 }), read = source.read.bind(source);
  let fail = true;
  vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) =>
    fail && id === finalItems() ? { kind: "failed", offline: false, at: Date.now() / 1000 } : read(name as "items", id)) as typeof source.read);
  const { panel, records } = await activity(source);
  expect((await panel.findByRole("alert")).textContent).toContain("읽기 실패");
  expect(panel.getAllByTestId("side-goal")).toHaveLength(1);
  expect(panel.queryByTestId("side-records")).toBeNull();
  fail = false;
  fireEvent.click(panel.getByRole("button", { name: "다시 시도" }));
  await waitFor(() => expect(records()).toEqual(["G4"]));
  expect(panel.queryByRole("alert")).toBeNull();
});

test("an agent with no goal and no record has an empty activity", async () => {
  const { panel } = await activity(undefined, "ag-4");
  expect(panel.getByText("없음")).toBeTruthy();
  expect(panel.queryByRole("group", { name: "기간" })).toBeNull();
});

test("the activity has no heading until its agent has a name", async () => {
  const known = await activity();
  expect(known.panel.getByRole("heading", { name: "Pesk의 활동" })).toBeTruthy();
  cleanup();
  const unknown = await activity(undefined, "ag-4");
  expect(unknown.panel.queryAllByRole("heading")).toEqual([]);
});
