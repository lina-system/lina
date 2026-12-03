import { expect, test } from "vitest";
import type { ItemList } from "../api/client";
import { W } from "../words";
import type { RecordView } from "./items";
import { buildModel, cardCount, type CardSummary } from "./index";

// lina-app#231, #394: a finished title is drawn exactly as the core stored it. The rows have the hub's finished row shape
// field by field; every title is made up.

const NOW = 1_794_800_000;
const HOUR = 3_600;

type HubRow = CardSummary & { readonly readOnly: boolean; readonly detail?: boolean };

/** A finished card as the hub's cards list serves it: no checked lines, read-only, its history not kept. */
function finished(id: string, title: string, endedAt: number, extra: Partial<HubRow> = {}): HubRow {
  return {
    id,
    title,
    goalTitle: null,
    agent: "ag-a",
    state: "done",
    reason: null,
    waitingOn: null,
    retry: null,
    ask: null,
    elapsedSeconds: 5_400,
    todoProgress: { done: 0, total: 0 },
    now: null,
    endedAt,
    lastHeartbeatAt: null,
    plain: { title: null, now: null, result: null },
    readOnly: true,
    detail: false,
    ...extra,
  };
}

const items = { version: 1, at: NOW, errors: [], owner: { id: "owner", name: "가상주인" }, agents: [{ id: "ag-a", name: "가온" }], items: [] } as unknown as ItemList;

const model = (rows: readonly HubRow[]) =>
  buildModel({ record: { items, goals: { goals: [] }, cards: { cards: [...rows] }, inbox: { blocked: [], questions: [] }, mine: [], dueRows: [] } as unknown as RecordView, cardsAt: NOW, cardDetails: {}, failed: [] }, NOW);

/** The shape, the card's own title, the title drawn, and any other row fields. */
const WHOLE: readonly [string, string, string, Partial<HubRow>?][] = [
  ["as written", "가상 목록 다듬기", "가상 목록 다듬기"],
  ["a ref-only bracket kept", "가상 회차 정리 (lina#12·#13)", "가상 회차 정리 (lina#12·#13)"],
  ["a hash in the middle", "가상 앱 반영: 묶음을 a1b2c3d4e5로 (가상 22회차 앞)", "가상 앱 반영: 묶음을 a1b2c3d4e5로 (가상 22회차 앞)"],
  ["a ref in the middle", "가상 기억 층 lina#49 정리 마치기", "가상 기억 층 lina#49 정리 마치기"],
  ["a bracket of words kept", "가상 앱 반영 (가상 22회차 앞)", "가상 앱 반영 (가상 22회차 앞)"],
  ["a bracket after a Latin word", "가상 허브를 FakeBoard (추가)", "가상 허브를 FakeBoard (추가)"],
  ["a bracket glued to a particle after a version", "가상 허브 앱을 v2.4 (포함)로 올리기", "가상 허브 앱을 v2.4 (포함)로 올리기"],
  ["a Latin word at the start", "fakeproxy 용 호출자 키 발급·배포", "fakeproxy 용 호출자 키 발급·배포"],
  ["a Latin word in a · list", "가상 서버 끊김에도 fakegate·보조 살아 있게", "가상 서버 끊김에도 fakegate·보조 살아 있게"],
  ["an @ token", "가상 서버 fakeuser@1000 재시작 정리", "가상 서버 fakeuser@1000 재시작 정리"],
  ["a number in a bracket", "가상 검사 대기 결함 고치기 (PR 667)", "가상 검사 대기 결함 고치기 (PR 667)"],
  ["a goal title with a Latin word over an own title with one", "fakeproxy 묶음 정리 마치기", "가상 FakeHub 옮기기", { goalTitle: "가상 FakeHub 옮기기" }],
];

test("a finished title is drawn exactly as stored, refs and hashes with it (lina-app#231, #394)", () => {
  const rows = WHOLE.map(([, title, , extra], index) => finished(`w${index}`, title, NOW - (index + 1) * HOUR, extra));
  const built = model(rows);
  WHOLE.forEach(([shape, , drawn], index) => expect(built.cards.get(`w${index}`)?.title, shape).toBe(drawn));
  // The head counts the cards (lina-app#221: one unit, cards).
  const lines = built.home.finished.rows;
  expect(built.home.finished.count).toBe(rows.length);
  expect(cardCount(lines)).toBe(rows.length);
  expect(lines.some((line) => line.name === W.untitled)).toBe(false);
});

test("a finished title with a product name, internal text, an English phrase or no Hangul is drawn as stored (lina-app#394)", () => {
  const titles = ["가짜 Docker 이미지 정리", "가상 iPad 화면 다듬기 (lina#12)", "가짜 Figma 시안을 PR 앞에 옮기기", "가짜 t_ab12cd34 정리 마치기", "가짜 판을 a1b2c3d로 올리기", "가짜 src/model.ts 고치기", "가짜 OT-SIO12 넘기기", "가짜 #12 마치기", "가짜 fake runner label split 정리", "fake cleanup pass"];
  const rows = titles.map((title, index) => finished(`n${index}`, title, NOW - (index + 1) * HOUR));
  const built = model(rows);
  titles.forEach((title, index) => expect(built.cards.get(`n${index}`)?.title).toBe(title));
  const lines = built.home.finished.rows;
  expect(lines.map((line) => line.name)).toEqual(titles);
  expect(cardCount(lines)).toBe(rows.length);
  expect(built.counts.done).toBe(rows.length);
});
