import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { GoalItem } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#428. A secret write as a goal's decision (lina#1669): the core sends data, the words are the app's.

afterEach(() => {
  vi.unstubAllGlobals();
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
