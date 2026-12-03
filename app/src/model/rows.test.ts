import { expect, test } from "vitest";
import type { ItemDetail, ItemList, WorkGoal } from "../api/client";
import type { RecordView } from "./items";
import { KIND_TITLE, STATE_WORD, W } from "../words";
import { agentView, buildModel, cardCount, doneFor, storedTitle, goalCards, goalState, type CardRow, type CardSummary, type Section } from "./index";

/**
 * A scene in the shape of the hub's real `/work/cards` rows (lina-app#148): every row carries `goalTitle`, `ask`,
 * `waitingOn`, `readOnly` and `plain` (its checked title never written), some have no detail, one goal holds many
 * cards, a stopped card's title holds an issue reference and a commit hash, and some cards are planned. All names
 * are made up.
 */
const NOW = 1_794_600_000;
const DAY = 86_400;

type RealRow = CardSummary & { readonly readOnly: boolean; readonly detail?: boolean };

function row(id: string, title: string, state: CardSummary["state"], extra: Partial<RealRow> = {}): RealRow {
  return {
    id,
    title,
    goalTitle: null,
    agent: "ag-a",
    state,
    reason: state === "stopped" ? "decision" : null,
    waitingOn: state === "stopped" ? "owner" : null,
    retry: null,
    ask: null,
    elapsedSeconds: 600,
    todoProgress: { done: 0, total: 0 },
    now: null,
    endedAt: state === "done" ? NOW - DAY : null,
    lastHeartbeatAt: null,
    plain: { title: null, now: null, result: null },
    readOnly: true,
    detail: false,
    ...extra,
  };
}

const MEMORY = "가상 기억 저장소 하나";
const ORDER = "가상 주문 관문";
const PUSH = "가상 웹 푸시 열기";

const cards: RealRow[] = [
  // One goal, many finished cards: their own titles carry references, English words or the same words twice.
  row("d1", "가짜 이행 1단계: 노드 계약 정리 (lina#227·#228)", "done", { goalTitle: MEMORY, endedAt: NOW - 3 * DAY }),
  row("d2", "가짜 이행 2단계: 허브 노드 전환 (lina#235)", "done", { goalTitle: MEMORY, endedAt: NOW - 2 * DAY }),
  row("d3", "fake worker run 받기 정리", "done", { goalTitle: MEMORY, endedAt: NOW - 4 * DAY }),
  row("d4", "fake runner label split", "done", { goalTitle: MEMORY, endedAt: NOW - 5 * DAY }),
  row("d5", "가짜 이행 1단계: 노드 계약 정리", "done", { goalTitle: MEMORY, endedAt: NOW - 6 * DAY }),
  row("d6", "가짜 혼자 끝난 정리", "done", { goalTitle: "가상 혼자인 목표", endedAt: NOW - 3600 }),
  // Stopped cards: three under one goal with their own asks, one whose title is a reference and a hash, one with
  // nothing left once those go, and asks with raw text in them.
  row("s1", "가짜 관문: 주문 여러 건 묶기", "stopped", { goalTitle: ORDER, ask: "가짜 묶음 주문서 폰 시험", lastHeartbeatAt: NOW - 100 }),
  row("s2", "가짜 관문: 장 밖 주문 채우기", "stopped", { goalTitle: ORDER, ask: "가짜 실주문 시험", lastHeartbeatAt: NOW - 200 }),
  row("s3", "가짜 매매 관문(fake-gate·fake-board)을 허브로", "stopped", { goalTitle: ORDER, ask: "가짜 QR 로그인 승인", lastHeartbeatAt: NOW - 300 }),
  row("s4", "가상 빌드에 새 판(dev ed0972f8ce) 고정: 빌드 기기가 돌아오면 (lina#456·#454 뒷일)", "stopped", { agent: "ag-b", reason: "feedback", lastHeartbeatAt: NOW - 400 }),
  row("s5", "(lina#9) a1b2c3d4e5", "stopped", { agent: "ag-b", lastHeartbeatAt: NOW - 500 }),
  row("s6", "가짜 웹 푸시 키 배포", "stopped", { goalTitle: PUSH, ask: "가짜 봇이 lina 235 실사에서 알릴 때까지 기다림", lastHeartbeatAt: NOW - 600 }),
  row("s7", "가짜 보고 페이지 조판", "stopped", { goalTitle: "가상 보고서 다듬기", ask: "가상 지시: 쿼터 아끼려고 개발은 멈춤.", lastHeartbeatAt: NOW - 700 }),
  row("s8", "가짜 캐시 다시 쓰기 원인 찾기", "stopped", { ask: "원인은 가짜 fakeproxy의 구독 경로(이력이 안 이어지면…", lastHeartbeatAt: NOW - 800 }),
  // Planned cards (예정): two under one goal, one alone.
  row("p1", "가짜 푸시 구독 저장", "planned", { goalTitle: PUSH }),
  row("p2", "가짜 푸시 알림 보내기", "planned", { goalTitle: PUSH }),
  row("p3", "가짜 혼자 예정된 일", "planned"),
];

const items: ItemList = {
  version: 1,
  at: NOW,
  errors: [],
  owner: { id: "owner", name: "가상주인" },
  agents: [
    { id: "ag-a", name: "가온" },
    { id: "ag-b", name: "나래" },
  ],
  items: [
    { ...item("G1", "goal", "가상 견적 목표", null), state: "waiting" },
    item("T1", "todo", "fakecorp·가상 회신 대기", "G1"),
    item("T2", "todo", "가상 회신 #3 대기", null),
    item("T3", "todo", "가상 배경 견적 회신", "G1"),
  ],
};

function item(id: string, kind: "goal" | "todo", title: string, parent: string | null): ItemList["items"][number] {
  return {
    id,
    kind,
    title,
    parent,
    agent: "ag-a",
    addedBy: "ag-a",
    area: null,
    closedAt: null,
    commentCount: 0,
    createdAt: NOW - 10 * DAY,
    doneCondition: null,
    due: null,
    lastActivityAt: null,
    mine: false,
    projects: [],
    reason: null,
    runCount: 0,
    state: "in_progress",
    stateSince: NOW - 3 * DAY,
    todos: kind === "goal" ? { done: 0, total: 2 } : null,
  };
}



function realModel(rows: readonly RealRow[] = cards) {
  const record = { items, goals: { goals: [] }, cards: { cards: [...rows] }, inbox: { blocked: [], questions: [] }, mine: [], dueRows: [] } as unknown as RecordView;
  return buildModel({ record, cardsAt: NOW, cardDetails: {}, failed: [] }, NOW);
}

/** Rows of one group a person cannot tell apart: the same title, second line, ask and time slot. */
function duplicates(rows: readonly CardRow[]): number {
  const seen = new Map<string, number>();
  for (const card of rows) {
    const key = [card.name, card.sub ?? "", card.ask ?? "", card.when ?? ""].join("\n");
    seen.set(key, (seen.get(key) ?? 0) + 1);
  }
  return [...seen.values()].filter((count) => count > 1).reduce((sum, count) => sum + count, 0);
}

test("no two rows of a group read the same: line 1 is the goal's title, line 2 the card's own name, then when it moved; rows sharing a goal lead with their own names (lina-app#148, #152, #242)", () => {
  const model = realModel();
  const groups: Section<CardRow>[] = [model.home.stopped, model.home.active, model.home.planned, model.home.waiting, model.home.finished];
  for (const group of groups) expect(duplicates(group.rows), group.id).toBe(0);
  expect(duplicates(model.done)).toBe(0);
  const agent = agentView(model, "ag-a");
  for (const group of [agent?.running, agent?.planned]) expect(duplicates(group?.rows ?? [])).toBe(0);

  const card = (id: string) => model.done.find((each) => each.id === id);
  // The goal's title stays the row's title; the card's own name, as stored (lina-app#394), is the second line.
  expect(card("d2")).toMatchObject({ name: MEMORY, sub: "가짜 이행 2단계: 허브 노드 전환 (lina#235)" });
  // An own name with Latin words is the second line too (lina-app#394), never the kind word (lina-app#152).
  expect(card("d3")?.sub).toBe("fake worker run 받기 정리");
  expect(model.done.some((each) => each.sub?.includes(KIND_TITLE.code))).toBe(false);
  // A row whose goal title does not repeat still names its own card under it (lina-app#152).
  expect(card("d6")).toMatchObject({ name: "가상 혼자인 목표", sub: "가짜 혼자 끝난 정리" });
  // The planned group's two rows of one goal read apart by their first line: each its own name, the goal's under it (lina-app#242).
  expect(model.home.planned.rows.find((each) => each.id === "p1")).toMatchObject({ name: "가짜 푸시 구독 저장", sub: PUSH });
  // The stopped rows of one goal name their own cards too, whatever their asks (lina-app#152), each as stored (lina-app#394).
  expect(model.home.stopped.rows.filter((each) => each.sub === ORDER).map((each) => each.name)).toEqual(["가짜 관문: 주문 여러 건 묶기", "가짜 관문: 장 밖 주문 채우기", "가짜 매매 관문(fake-gate·fake-board)을 허브로"]);
});

// lina-app#168: the hub's finished cards that share one title.
const DEPLOY = "가짜 코어와 앱 빌드를 올리기";
const deploy = (id: string, endedAt: number) => row(id, DEPLOY, "done", { endedAt });

test("finished cards whose visible lines are equal collapse to one line with their count and the newest time; the head counts the cards (lina-app#168, #186, #225)", () => {
  const older = [1, 2, 3, 4, 5].map((n) => deploy(`h${n}`, NOW - 2 * DAY - (n - 1) * 600));
  const recent = [deploy("r1", NOW - 1800), deploy("r2", NOW - 600), row("r3", "가짜 다른 정리", "done", { endedAt: NOW - 900 })];
  const model = realModel([...older, ...recent]);
  // 완료: the seven deploys, recent and older, are one line ×7 named as each of them reads, opening the newest.
  expect(model.home.finished.rows.map((each) => [each.id, each.repeat ?? 1])).toEqual([
    ["r2", 7],
    ["r3", 1],
  ]);
  expect(model.home.finished.rows[0]).toMatchObject({ name: DEPLOY, endedAt: NOW - 600, when: null });
  // The head, the sidebar's 완료 and the 완료 screen count the cards these lines stand for (lina-app#179, #225).
  expect(model.home.finished.count).toBe(8);
  expect(model.counts.done).toBe(8);
  expect(cardCount(doneFor(model))).toBe(8);
  expect(doneFor(model).map((each) => [each.id, each.repeat ?? 1])).toEqual([
    ["r2", 7],
    ["r3", 1],
  ]);
  expect(model.done).toHaveLength(8);
});

// lina-app#222, #225: the round 18 titles, words made up: a goal title, a checked title, an own title and an ask with a
// Latin word, a product name or a round label in it. Every title is drawn as stored (lina-app#394).
test("a card's title keeps an abbreviation and Latin words in every state, as stored (lina-app#222, #394)", () => {
  const plain = (title: string) => ({ title, now: null, result: null });
  const model = realModel([
    row("g1", "가짜 배경 견적 회신", "in_progress", { goalTitle: "가짜 MV 네 곡 납품" }),
    row("c1", "가짜 허브 앱 반영", "in_progress", { plain: plain("가짜 허브 앱 반영 (QA 18회차 앞)") }),
    row("f1", "가짜 PR 검사 정리 마치기", "done", { endedAt: NOW - 600 }),
    row("k1", "fake gate S2 정리", "stopped", { ask: "가짜 PR 검사 대기", lastHeartbeatAt: NOW - 100 }),
  ]);
  expect(model.home.active.rows.find((each) => each.id === "g1")).toMatchObject({ title: "가짜 MV 네 곡 납품", sub: "가짜 배경 견적 회신" });
  expect(model.cards.get("c1")?.title).toBe("가짜 허브 앱 반영 (QA 18회차 앞)");
  expect(model.cards.get("f1")?.title).toBe("가짜 PR 검사 정리 마치기");
  // Its own title names it, never its ask, though it holds Latin words (lina-app#394).
  expect(model.cards.get("k1")).toMatchObject({ title: "fake gate S2 정리", name: "fake gate S2 정리" });
  // A record goal's title is the one the core stored, its Latin word included (lina-app#338).
  expect(storedTitle("가짜 MV 네 곡 납품")).toBe("가짜 MV 네 곡 납품");
  for (const card of model.cards.values()) expect(card.name, card.id).not.toBe(W.untitled);
});

test("running, stopped and planned cards never collapse, whatever their titles (lina-app#168)", () => {
  const same = (id: string, state: CardSummary["state"]) => row(id, "가짜 같은 제목 dev 1a2b3c4d로 올리기", state, { lastHeartbeatAt: NOW - 100 });
  const model = realModel([same("a1", "in_progress"), same("a2", "in_progress"), same("b1", "stopped"), same("b2", "stopped"), same("c1", "planned"), same("c2", "planned")]);
  for (const group of [model.home.active, model.home.stopped, model.home.planned]) {
    expect(group.rows, group.id).toHaveLength(2);
    expect(group.rows.every((each) => each.repeat === undefined)).toBe(true);
  }
});

// lina-app#168 item 2: the hub's running card names its goal by `goalTitle` only; the link is its runs' to-do, a to-do
// of the record goal, while the record still says both are planned.


// lina-app#170 item 2: the hub links a waiting goal's stopped cards by nothing but their `goalTitle`, the goal's title; no
// run takes on its to-dos and its detail links no card.

test("every stopped card is a row named by its title as stored, and the head counts the rows (lina-app#148, #394)", () => {
  const model = realModel();
  const stoppedCards = cards.filter((each) => each.state === "stopped");
  expect(model.home.stopped.rows).toHaveLength(stoppedCards.length);
  expect(model.home.stopped.stopped).toBe(model.home.stopped.rows.length);
  expect(model.counts.stopped).toBe(stoppedCards.length);
  // References and hashes stay in the title, even one that is nothing else (lina-app#394).
  expect(model.cards.get("s4")?.name).toBe("가상 빌드에 새 판(dev ed0972f8ce) 고정: 빌드 기기가 돌아오면 (lina#456·#454 뒷일)");
  expect(model.cards.get("s5")?.name).toBe("(lina#9) a1b2c3d4e5");
});

test("planned cards are their own 예정 group on the work tab, under 진행 중 (lina-app#148)", () => {
  const model = realModel();
  expect(model.home.planned.title).toBe(STATE_WORD.planned);
  expect(model.home.planned.rows.map((each) => each.id).sort()).toEqual(["p1", "p2", "p3"]);
  expect(model.home.planned.count).toBe(3);
  expect(model.home.active.rows).toHaveLength(0);
});

test("a goal with a stopped card reads 중단됨, the same fold the work tab shows (lina-app#148)", () => {
  const model = realModel();
  const goals: WorkGoal[] = [{ id: "kg-order", title: ORDER, agent: "ag-a", state: "in_progress", reason: null, elapsedSeconds: 60, evidence: [], artifacts: [], workCards: cards.filter((each) => each.goalTitle === ORDER) }];
  const detail = { id: "G9", kind: "goal", state: "waiting", reason: null, stateSince: NOW - 3 * DAY, workCards: ["kg-order"] } as unknown as ItemDetail;
  expect(goalState(model, detail, { goals })).toEqual({ state: "stopped", reason: null, stateSince: NOW - 100 });
  // A goal with no stopped card keeps its own state.
  const calm = { ...detail, workCards: [] } as unknown as ItemDetail;
  expect(goalState(model, calm, { goals })).toEqual({ state: "waiting", reason: null, stateSince: NOW - 3 * DAY });
  // The goal's own card list names each card apart too.
  const listed = goalCards(model, { ...detail, workCards: ["d1", "d2", "d3"] } as unknown as ItemDetail, { goals });
  expect(duplicates(listed.cards.rows)).toBe(0);
});

// The same title in two groups of the work tab (a goal's title over a stopped or planned card and over its finished
// ones) is drawn as one line 1: the open row leads with its own name, the goal's title its line 2, as rows of one group
// sharing a line 1 do (lina-app#242). No card leaves its group, so every head, the sidebar and the lines agree.
test("a title one group draws is no other group's line 1: the open row leads with its own name, and every count stays its lines'", () => {
  const model = realModel([
    row("x1", "가짜 키 다시 받기", "stopped", { goalTitle: ORDER, lastHeartbeatAt: NOW - 100 }),
    row("x2", "가짜 예약 화면 그리기", "planned", { goalTitle: PUSH }),
    row("y1", "가짜 관문 문서 정리", "done", { goalTitle: ORDER, endedAt: NOW - 600 }),
    row("y2", "가짜 관문 표 정리", "done", { goalTitle: ORDER, endedAt: NOW - 1200 }),
    row("y3", "가짜 구독 정리", "done", { goalTitle: PUSH, endedAt: NOW - 1800 }),
    // A finished card under a goal named as an open card is: it leads with its own name, or with none is counted grey.
    row("y4", "가짜 키 문서 마무리", "done", { goalTitle: "가짜 키 다시 받기", endedAt: NOW - 2400 }),
    row("y5", "가짜 예약 화면 그리기", "done", { endedAt: NOW - 3000 }),
  ]);
  const groups: Section<CardRow>[] = [model.home.active, model.home.stopped, model.home.planned, model.home.waiting, model.home.finished];
  const where = new Map<string, string[]>();
  for (const group of groups) for (const each of group.rows) where.set(each.name, [...(where.get(each.name) ?? []), group.id]);
  expect([...where].filter(([, ids]) => new Set(ids).size > 1)).toEqual([]);
  expect(model.home.stopped.rows.find((each) => each.id === "x1")).toMatchObject({ name: "가짜 키 다시 받기", sub: ORDER });
  expect(model.home.planned.rows.find((each) => each.id === "x2")).toMatchObject({ name: "가짜 예약 화면 그리기", sub: PUSH });
  expect(model.home.finished.rows.map((each) => [each.name, each.sub ?? null, each.repeat ?? 1])).toEqual([
    [ORDER, null, 2],
    [PUSH, "가짜 구독 정리", 1],
    ["가짜 키 문서 마무리", "가짜 키 다시 받기", 1],
    [W.untitledCount(1), null, 1],
  ]);
  expect(model.home.stopped.rows).toHaveLength(model.counts.stopped);
  expect(model.home.finished.count).toBe(cardCount(model.home.finished.rows));
  expect(model.counts.done).toBe(cardCount(model.home.finished.rows));
  expect(cardCount(doneFor(model))).toBe(5);
});

// PR #260 review: an open row that leads with its own name checks it against what the other groups finally draw, so
// promoting it never makes a new line 1 two groups share. A stopped card under a goal its finished card shares, whose
// own name is a running card's goal, keeps the goal's title; the finished card then leads with its own name.
test("an open row's own name is not promoted onto a line 1 another group draws", () => {
  const model = realModel([
    row("x1", "가상 저장소 정리", "stopped", { goalTitle: "가상 관문 정리", lastHeartbeatAt: NOW - 100 }),
    row("x2", "가상 목록 고치기", "in_progress", { goalTitle: "가상 저장소 정리" }),
    row("y1", "가상 관문 문서 마무리", "done", { goalTitle: "가상 관문 정리", endedAt: NOW - 600 }),
  ]);
  const groups: Section<CardRow>[] = [model.home.active, model.home.stopped, model.home.planned, model.home.waiting, model.home.finished];
  const where = new Map<string, string[]>();
  for (const group of groups) for (const each of group.rows) where.set(each.name, [...(where.get(each.name) ?? []), group.id]);
  expect([...where].filter(([, ids]) => new Set(ids).size > 1)).toEqual([]);
  expect(model.home.stopped.rows.find((each) => each.id === "x1")).toMatchObject({ name: "가상 관문 정리", sub: "가상 저장소 정리" });
  expect(model.home.active.rows.find((each) => each.id === "x2")).toMatchObject({ name: "가상 저장소 정리", sub: "가상 목록 고치기" });
  expect(model.home.finished.rows.map((each) => [each.name, each.sub ?? null])).toEqual([["가상 관문 문서 마무리", "가상 관문 정리"]]);
});
