import { render, waitFor } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { StatusChecks } from "../api/client";
import { App } from "../app";
import { SyntheticSource } from "../data/synthetic-source";
import { Store } from "../data/store";

// lina-app#144: the status tab on the hub's real shapes (/api/lina/devices and /api/lina/status/checks, 11-14).
// Names are invented; the fields, their nulls and the check's line are the hub's own.

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

async function open(source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/status");
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

const fresh = () => new SyntheticSource({ now: Math.floor(Date.now() / 1000) });






const RUNNER_SYNC =
  'hold: dsh on hub 0.2.2-rc.1 (trial): trial: ACP error: Internal error: turn failed: llm-deepseek: no API key for provider route "deepseek-official"; store DEEPSEEK_API_KEY through the credentials service (the web Mo';

/** Product names and short abbreviations a Korean line may keep (lina-app#178). */
const KEPT = /DeepSeek|OCX|API|PR|QA/g;

/** A check row shows its Korean line, state word and age only: no 자세히, and none of the engine's English (lina-app#178). */
function expectKoreanOnly(row: HTMLElement) {
  expect(row.querySelector("details")).toBeNull();
  expect(row.textContent).not.toContain("자세히");
  expect((row.textContent ?? "").replace(KEPT, "")).not.toMatch(/[A-Za-z]/);
}
/** One Korean line for it: the check, the tool it names and why, all from the glossary (lina-app#160). */
const RUNNER_SYNC_TITLE = "실행기 업데이트 보류 · DeepSeek · API 키 없음";

describe("status tab on the hub's real shapes (lina-app#144)", () => {
  test("a check whose line is not Korean reads one Korean line, with no 자세히 and none of the line (lina-app#178)", async () => {
    const now = Math.floor(Date.now() / 1000);
    const at = now - 20 * 60;
    const checks: StatusChecks = {
      version: 1,
      at,
      checks: [
        { name: "runner-sync", ok: false, line: RUNNER_SYNC, at, staleAfter: 172800, stale: false, state: "failing", file: "runner-sync.json" },
        { name: "night-probe", ok: false, line: "fail: probe timed out", at, staleAfter: 3600, stale: false, state: "failing", file: "night-probe.json" },
      ],
    };
    const view = await open(new SyntheticSource({ now, scene: { ...fresh().scene, checks } }));
    const rows = [...view.getByRole("list", { name: "점검" }).querySelectorAll(".status-check-row")] as HTMLElement[];
    expect(rows).toHaveLength(2);
    expect(rows.map((row) => row.querySelector(".title")?.textContent)).toEqual([RUNNER_SYNC_TITLE, "점검 실패 · 시간 초과"]);
    for (const row of rows) expectKoreanOnly(row);
  });
});

// lina-app#150: QA round 4 on the hub's /api/lina/devices and /api/lina/status/checks (11-14). Invented names; the
// values, the runners with every field null and metricsWhy are the hub's own shapes.
describe("status tab, QA round 4 (lina-app#150)", () => {

  test("a check cut by the hub mid-word reads a neutral summary, and none of the cut line shows", async () => {
    const now = Math.floor(Date.now() / 1000);
    const at = now - 2 * 60 * 60;
    const checks: StatusChecks = { version: 1, at, checks: [{ name: "runner-sync", ok: false, line: RUNNER_SYNC, at, staleAfter: 172800, stale: false, state: "failing", file: "runner-sync.json" }] };
    const view = await open(new SyntheticSource({ now, scene: { ...fresh().scene, checks } }));
    const row = view.getByRole("list", { name: "점검" }).querySelector(".status-check-row") as HTMLElement;
    expect(row.querySelector(".title")?.textContent).toBe(RUNNER_SYNC_TITLE);
    expect(row.querySelector(".check-state")?.textContent).toBe("실패");
    expectKoreanOnly(row);
  });
});

// lina-app#152: QA round 5 on the hub's real responses (11-14). Invented names and text; the length and the cut are the hub's.
describe("status tab, QA round 5 (lina-app#152)", () => {
  test("an English check line the hub cut at 200 characters mid-word reads one Korean line, and none of the line shows", async () => {
    const now = Math.floor(Date.now() / 1000);
    const full = "fail: night probe could not reach the backup line within the window and gave up after several attempts; ".repeat(4);
    const line = full.slice(0, 200);
    // The hub's cut ends inside a word, with no bracket or quote left open.
    expect(/[A-Za-z]$/.test(line) && /[A-Za-z]/.test(full[200])).toBe(true);
    const checks: StatusChecks = { version: 1, at: now, checks: [{ name: "night-probe", ok: false, line, at: now - 60, staleAfter: 3600, stale: false, state: "failing", file: "night-probe.json" }] };
    const view = await open(new SyntheticSource({ now, scene: { ...fresh().scene, checks } }));
    const row = view.getByRole("list", { name: "점검" }).querySelector(".status-check-row") as HTMLElement;
    expect(row.querySelector(".title")?.textContent).toBe("점검 실패");
    expectKoreanOnly(row);
  });
});

// lina-app#156: QA round 6 on the hub's /api/lina/devices and /api/lina/status/checks (11-15). Invented device names;
// the runner keys, their types and the check line's length and cut are the hub's own shapes.
describe("status tab, QA round 6 (lina-app#156)", () => {

  test("an English check line reads one Korean line with its age, and none of the raw text", async () => {
    const now = Math.floor(Date.now() / 1000);
    const line = `hold: tool on node 0.2.2-rc.1 (trial): trial: ACP error: Internal error: turn failed: fake-route: no API key for provider route "fake-official"; store FAKE_API_KEY through the credentials service (the web Mo`;
    const checks: StatusChecks = { version: 1, at: now, checks: [{ name: "runner-sync", ok: false, line, at: now - 3 * 60 * 60, staleAfter: 172800, stale: false, state: "failing", file: "runner-sync.json" }] };
    const view = await open(new SyntheticSource({ now, scene: { ...fresh().scene, checks } }));
    const row = view.getByRole("list", { name: "점검" }).querySelector(".status-check-row") as HTMLElement;
    const body = row.querySelector(".row-body") as HTMLElement;
    // A tool the glossary does not know is not named in the Korean line (lina-app#160).
    expect(body.textContent).toMatch(/^실행기 업데이트 보류 · API 키 없음실패3시간 전$/);
    expect(body.getAttribute("aria-label")).toBe("실행기 업데이트 보류 · API 키 없음 · 실패 · 3시간 전");
    expectKoreanOnly(row);
  });
});

describe("status tab, QA round 8 (lina-app#167)", () => {
  test("a long check line wraps at a word instead of ending in an ellipsis", async () => {
    const now = Math.floor(Date.now() / 1000);
    const at = now - 20 * 60;
    const checks: StatusChecks = {
      version: 1,
      at,
      checks: [{ name: "runner-sync", ok: false, line: RUNNER_SYNC, at, staleAfter: 172800, stale: false, state: "failing", file: "runner-sync.json" }],
    };
    const view = await open(new SyntheticSource({ now, scene: { ...fresh().scene, checks } }));
    const title = view.getByRole("list", { name: "점검" }).querySelector(".status-check-row .title") as HTMLElement;
    expect(title.textContent).toBe(RUNNER_SYNC_TITLE);
    expect(title.classList.contains("one-line")).toBe(false);
  });
});

// lina-app#200 item 3: at 1280 the sidebar's head over the machines line read 기기·쿼터 while the tab and the phone's
// head read 상태. The screen has one name at every width. lina-app#206: at 1280 that name is the pressed tab alone; a
// sidebar head reading 상태 beside it drew the name twice, so the sidebar's list keeps the name and draws no head.
describe("the status head (lina-app#200, #206)", () => {
  test("reads 상태 at every width, once at 1280, and 기기·쿼터 nowhere", async () => {
    for (const wide of [true, false]) {
      vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
      window.history.replaceState(null, "", "/app/#/status");
      const view = render(<App store={new Store(fresh())} />);
      await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
      if (wide) {
        expect(view.getByTestId("sidebar").querySelector(".nav-head")).toBeNull();
        expect(view.getByRole("list", { name: "상태" })).toBeTruthy();
        expect(view.getByTestId("tab-status").textContent).toBe("상태");
      } else expect(view.getAllByText("상태").length).toBeGreaterThan(0);
      expect(document.body.textContent, wide ? "1280" : "390").not.toContain("기기·쿼터");
      view.unmount();
    }
  });
});


describe("a runner's sign-in on the core's machines (lina-app#284)", () => {
  test("a runner whose last sign-in did not end signed_in offers 로그인, and it signs that runner in", async () => {
    const source = fresh();
    const signIn = vi.spyOn(source, "signInDevice");
    const view = await open(source);
    await waitFor(() => expect(view.getAllByTestId("runner-cell").length).toBeGreaterThan(0));
    const offered = view.getAllByTestId("runner-cell").filter((cell) => cell.querySelector("button"));
    expect(offered.map((cell) => cell.querySelector("button")?.textContent)).toEqual(["로그인"]);
    const group = offered[0].closest("[role=group]")?.getAttribute("aria-label") ?? "";
    offered[0].querySelector("button")?.click();
    await waitFor(() => expect(signIn).toHaveBeenCalledTimes(1));
    expect(group.startsWith(`${signIn.mock.calls[0][0]} `)).toBe(true);
    expect(signIn.mock.calls[0][1]).toBe("탐색");
  });
});
