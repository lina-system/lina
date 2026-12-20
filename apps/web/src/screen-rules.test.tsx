import { fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { TaskItem } from "../../client/src/api/client";
import * as activity from "../../client/src/activity/words";
import { SyntheticSource } from "./data/synthetic-source";
import { CARD_IDS, generateScene } from "./fixtures/synthetic";
import { localDay } from "../../client/src/model";
import { cardOf } from "../../client/src/model/card";
import { story } from "../../client/src/model/story";
import { openApp } from "./test/helpers";
import * as words from "../../client/src/words";

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const ARGS: unknown[][] = [[3, 2, 1, 0], ["가", "나", "다"], [3, ["가"]], ["가", 3], [3, "가"]];
const strings = (value: unknown): string[] => typeof value === "string" ? [value] : typeof value === "function" ? ARGS.flatMap((args) => { try { return strings(value(...args)); } catch { return []; } }) : value && typeof value === "object" ? Object.values(value).flatMap(strings) : [];
// An agent speaking: a polite or formal verb ending, or the first person.
const AGENT_VOICE = /(?:[어아해예에이게래네군지]요|죠|세요|까요|니다|니까|십시오)(?=[\s.!?,·"]|$)|(?:^|\s)(?:제가|저는|저희|드릴)/;
const CLOCK_ROW = /^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · [^\n]+$/;

describe("screen rules (lina#68)", () => {
  test("words and line builders speak one neutral work style and call a worker 워커", () => {
    const { BANNED_WORDS: _banned, ...shown } = words;
    const scene = generateScene(undefined, { now: 1_800_000_000 }), rows = scene.rows;
    const context = { rows, names: new Map<string, string>(), today: localDay(scene.now), ticked: false };
    const built = rows.flatMap((item) => {
      const told = story(item, rows);
      return [...told.history.map((line) => line.text), ...told.decided.map((line) => line.text), cardOf(item, context).status];
    });
    const lines = [...strings(shown), ...strings(activity.A), ...built];
    expect(built.length).toBeGreaterThan(10);
    expect(lines.length).toBeGreaterThan(400);
    expect([...new Set(lines.filter((line) => AGENT_VOICE.test(line) || /일꾼|작업자/.test(line)))]).toEqual([]);
    expect([words.W.sourceSent, words.W.sourceCited, words.SOURCE_WORD.worker].every((line) => line.includes("워커"))).toBe(true);
  });

  test("an agent's real message keeps its own words in the chat list while the labels around it stay neutral", async () => {
    const view = await openApp("#/talk", { wide: true });
    const preview = await waitFor(() => within(view.getByTestId("goal-talk-0")).getByTestId("talk-preview"));
    expect(preview.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
  });

  test("a closed goal's record is one timed line per question, merge and close, oldest first", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 10, 4, 18, 0));
    vi.stubGlobal("IntersectionObserver", class { observe() {} disconnect() {} });
    const source = new SyntheticSource({ cards: true, now: Date.now() / 1000 });
    const goal = source.scene.rows.find((row) => row.id === CARD_IDS.closedGoal.id)!;
    expect(story(goal, source.scene.rows).history.map(({ kind, text }) => [kind, text])).toEqual([
      ["answered", "이사 날짜 결정 필요 · 다음 달 첫 주"],
      ["answered", "병합 승인 · 검사 통과 후 병합"],
      ["closed", "완료 · 새 집 체크리스트를 공유 폴더에 올림"],
    ]);
    const view = await openApp(`#/goals/${goal.id}`, { source });
    const shown = within(await waitFor(() => view.getByTestId("item-history"))).getAllByTestId("history-row").map((row) => row.textContent ?? "");
    expect(shown).toEqual(["14:10 · 이사 날짜 결정 필요 · 다음 달 첫 주", "14:40 · 병합 승인 · 검사 통과 후 병합", "15:00 · 완료 · 새 집 체크리스트를 공유 폴더에 올림"]);
  });

  test("a run or a close written over several lines still reads as one sentence", () => {
    const scene = generateScene(undefined, { now: 1_800_000_000 });
    const task = scene.rows.find((row): row is TaskItem => row.id === "k-105")!;
    task.line = "지난 한 달 백업이 모두 끝까지 돌았음\n\n  자세한 기록은 첨부 파일";
    task.task.runs = task.task.runs.map((run) => ({ ...run, line: "검사 통과\n- 로그 120줄" }));
    const lines = story(task, scene.rows).history.filter((line) => line.kind === "run" || line.kind === "closed").map((line) => line.text);
    expect(lines).toEqual(["검증 통과 · 검사 통과", "완료 · 지난 한 달 백업이 모두 끝까지 돌았음"]);
    for (const line of lines) expect(CLOCK_ROW.test(`14:05 · ${line}`)).toBe(true);
  });

  test.each([true, false])("every kind of detail opens in the one frame, wide=%s", async (wide) => {
    const form = wide ? "panel" : "page";
    for (const hash of ["#/goals/G1", "#/items/k-101", "#/items/T3", "#/todos?detail=T2", "#/talk/ag-1/items/G1", "#/talk/ag-1/items/k-101"]) {
      const view = await openApp(hash, { wide, waitDetail: false });
      const frames = await waitFor(() => { const found = view.container.querySelectorAll("[data-frame]"); expect(found.length).toBe(1); return found; });
      expect([hash, frames[0].getAttribute("data-frame")]).toEqual([hash, form]);
      await waitFor(() => expect(frames[0].querySelector("article.detail")).not.toBeNull());
      view.unmount();
    }
  });

  test("the in-progress line stands for the agent's goal; its worker runs sit under that goal and get no line of their own", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const workers = source.scene.rows.filter((row): row is TaskItem => row.kind === "task" && row.goal_id === "G1" && row.state === "running");
    expect([workers.length, workers.flatMap((task) => task.task.runs).length]).toEqual([1, 3]);
    const view = await openApp("#/talk/ag-1", { source });
    const line = await waitFor(() => within(view.getByTestId("agent-talk")).getByTestId("doing-line"));
    expect(within(view.getByTestId("agent-talk")).getAllByTestId("doing-line")).toHaveLength(1);
    expect(line.textContent).toBe("릴리스 노트 정리");
    fireEvent.click(line);
    const shown = await waitFor(() => view.getByTestId("side-activity"));
    expect(within(shown).getAllByTestId("side-goal").map((row) => row.dataset.id)).toEqual(["G1"]);
    for (const task of workers) expect(shown.textContent).not.toContain(task.title);
    fireEvent.click(within(within(shown).getByTestId("side-goal")).getByRole("button"));
    await waitFor(() => { const plan = view.getByTestId("goal-plan"); for (const task of workers) expect(plan.textContent).toContain(task.title); });
  });
});
