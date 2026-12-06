import { act, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { Approval, GoalItem } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#428. The two secret approvals (lina#1670) and a secret write as a goal's decision (lina#1669): the core
// sends codes and data, the words are the app's, and no field's value is drawn.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const VALUE = "pw-7Hq2-never-drawn";
const DELETE: Approval = { agent: "ag-1", request_id: "ap-del", target: "Staging DB", action_summary: "secret_delete", code: "secret_delete", data: { title: "Staging DB", vault: "Team Ops" }, content_version: "v1", expires_at: 4_000_000_000, state: "pending" };
const SHARE: Approval = {
  ...DELETE,
  request_id: "ap-share",
  action_summary: "secret_share",
  code: "secret_share",
  data: { title: "Staging DB", vault: "Team Ops", addresses: ["mira.ops", "ops-desk"], expires_in: 604_800, once: true },
};

async function openTalk(approval: Approval) {
  vi.useFakeTimers(TIMERS);
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  const source = new SyntheticSource();
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) => (name === "approvals" ? { kind: "data", data: { approvals: [approval], biometric: false }, at: 1 } : read(name as "items", id))) as typeof source.read);
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  for (let step = 0; step < 6; step += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });
  }
  return within(view.getByTestId("agent-talk")).getByTestId("approval-card");
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("a secret delete's card reads its label, the item's title and the vault beside the agent", async () => {
  const card = await openTalk(DELETE);
  expect(card.querySelector(".item-card-title")?.textContent).toBe("비밀 정보 삭제");
  expect(card.querySelector(".item-card-command")?.textContent).toBe("Staging DB");
  expect(card.querySelector(".item-card-status")?.textContent).toMatch(/ · Team Ops$/);
  expect(card.textContent).not.toContain("secret_delete");
  expect(within(card).getAllByRole("button").map((button) => button.textContent)).toEqual(["거절", "승인"]);
});

test("a secret share's card adds the addresses, how long the link opens and that it opens once", async () => {
  const card = await openTalk(SHARE);
  expect(card.querySelector(".item-card-title")?.textContent).toBe("비밀 정보 공유");
  expect(card.querySelector(".item-card-command")?.textContent).toBe("Staging DB");
  expect(card.querySelector(".item-card-status")?.textContent).toMatch(/ · Team Ops · mira\.ops, ops-desk · 7일 유효 · 한 번만 열림$/);
  expect(card.textContent).not.toContain("secret_share");
});

test("no field's value is drawn, even when the data carries one", async () => {
  const card = await openTalk({ ...SHARE, data: { ...SHARE.data, value: VALUE, password: VALUE, field: "password", fields: { password: VALUE } } });
  expect(card.textContent).toContain("Staging DB");
  expect(card.textContent).not.toContain(VALUE);
  expect(card.textContent).not.toContain("password");
});

test("a goal's decision row reads a secret write by the app's labels, beside the goal's sentences", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const goal = source.scene.rows.find((row): row is GoalItem => row.id === "G1" && row.kind === "goal")!;
  goal.goal.decisions = [
    { sentence: "스테이징 키를 새로 만든다", data: null, origin: "person", tier: 1 },
    { sentence: null, data: { action: "add", title: "Staging DB", fields: ["username", "password"], vault: "Team Ops" }, origin: "agent", tier: 2 },
    { sentence: null, data: { action: "change", title: "Staging DB", fields: ["password"], vault: "Team Ops" }, origin: "agent", tier: 2 },
    { sentence: null, data: { action: "archive", title: "Old DB", vault: "Team Ops", restorable: true }, origin: "agent", tier: 2 },
  ];
  window.history.replaceState(null, "", "/app/#/items/G1");
  const view = render(<App store={new Store(source)} />);
  const box = await waitFor(() => view.getByTestId("item-decided"));
  expect(within(box).getAllByTestId("decision-row").map((row) => row.querySelector(".decision-text")?.textContent)).toEqual([
    "스테이징 키를 새로 만든다",
    "비밀 정보 추가 · Staging DB · username, password · Team Ops",
    "비밀 정보 변경 · Staging DB · password · Team Ops",
    "비밀 정보 보관 · Old DB · Team Ops · 복원 가능",
  ]);
});
