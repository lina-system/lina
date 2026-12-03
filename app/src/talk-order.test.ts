import { expect, test } from "vitest";
import { mergeItemTurns, withTurns, type Sent, type ThreadLine } from "./screens/talk";

// lina-app#210: a turn the gateway did not keep stays where it was sent, matched to the history by the core's message
// ids (lina#753), when a later turn of the same window comes back in the history.

const line = (key: string, mine: boolean, text: string, id?: string): ThreadLine => ({ key, mine, text, at: null, state: "kept", ...(id ? { id } : {}) });

function turn(key: string, message: string, over: Partial<Sent> & { reply?: string }): Sent {
  const { reply = "", ...rest } = over;
  return { key, message, bubbles: [{ id: null, text: reply, open: false }], state: "done", id: null, after: null, prior: null, base: null, from: null, at: 100, replyAt: 101, told: false, ...rest };
}

const earlier = [line("a", true, "어디까지 왔어요?", "m_u1"), line("b", false, "변경 목록을 모으는 중이에요.", "m_a1")];
// The first turn broke off before the gateway kept it; the second came back whole, under the id its send gave.
const broken = turn("t1", "배포는 언제예요?", { state: "failed", reply: "배포는", id: "m_u2", after: "m_a1", base: 2, from: 1 });
const answered = turn("t2", "다시 알려 주세요", { reply: "금요일 오후예요.", id: "m_u3", after: "m_a1", base: 2, from: 2 });
const kept = [...earlier, line("c", true, "다시 알려 주세요", "m_u3"), line("d", false, "금요일 오후예요.", "m_a3")];

const said = (lines: readonly ThreadLine[]) => lines.map((each) => `${each.mine ? "me" : "agent"}:${each.text}`);

test("a failed turn the history does not hold is drawn where it was sent, before the later turn the history holds", () => {
  const first = withTurns(kept, 3, [broken, answered]);
  expect(first.confirmed).toEqual([answered]);
  const order = ["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:배포는 언제예요?", "agent:배포는", "me:다시 알려 주세요", "agent:금요일 오후예요."];
  expect(said(first.lines)).toEqual(order);
  // The next read, once the answered turn left the outbox: the failed one keeps its place.
  const next = withTurns(kept, 4, [broken]);
  expect(next.confirmed).toEqual([]);
  expect(said(next.lines)).toEqual(order);
});

test("a failed turn whose message the gateway kept, without its reply, is drawn at that message", () => {
  const held = [...earlier, line("x", true, "배포는 언제예요?", "m_u2"), ...kept.slice(2)];
  const shown = withTurns(held, 3, [broken, answered]);
  expect(shown.confirmed).toEqual([answered]);
  expect(said(shown.lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:배포는 언제예요?", "agent:배포는", "me:다시 알려 주세요", "agent:금요일 오후예요."]);
  expect(shown.lines.map((each) => each.key)).toEqual(["a", "b", "t1-mine", "t1", "c", "d"]);
});

test("an older core's history and send with no ids: the turns it does not hold stay after it, as before", () => {
  const plain = kept.map(({ key, mine, text }) => line(key, mine, text));
  const old = [{ ...broken, id: null, after: null }, { ...answered, id: null, after: null }];
  const shown = withTurns(plain, 3, old);
  expect(shown.confirmed).toEqual([old[1]]);
  expect(said(shown.lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:배포는 언제예요?", "agent:배포는"]);
});

test("every sent message is drawn once: the history's turn leaves the outbox, the one it does not hold stays", () => {
  // Same words twice: the ids, not the words, say which turn the history holds.
  const again = turn("t2", "배포는 언제예요?", { reply: "금요일 오후예요.", id: "m_u3", after: "m_a1", base: 2, from: 2 });
  const history = [...earlier, line("c", true, "배포는 언제예요?", "m_u3"), line("d", false, "금요일 오후예요.", "m_a3")];
  const shown = withTurns(history, 3, [broken, again]);
  expect(shown.confirmed).toEqual([again]);
  expect(shown.lines.map((each) => each.key)).toEqual(["a", "b", "t1-mine", "t1", "c", "d"]);
  expect(new Set(shown.lines.map((each) => each.key)).size).toBe(shown.lines.length);
});

test("a turn that failed right after one whose read had not landed is drawn after that turn, not before it", () => {
  // A came back whole; B went out before the read holding A landed, so the anchor of B is the line before A. By the time B
  // is drawn the history holds A (confirmed, gone from the outbox) and not B.
  const failed = turn("t2", "그럼 롤백은요?", { state: "failed", reply: "롤백은", id: "m_u4", after: "m_a1", prior: "m_u3", base: 2, from: 3 });
  const shown = withTurns(kept, 4, [failed]);
  expect(said(shown.lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:그럼 롤백은요?", "agent:롤백은"]);
});

test("a turn that opened a card and then a reply draws the card above the reply, and a history that holds both drops the turn from the outbox", () => {
  // The core streams the card message first and stores it first (lina-app#352). While the reply is still
  // streaming the history holds the person's message and the card; once the turn is done it holds the reply too.
  const ref = { kind: "item" as const, id: "item-1" };
  const person = line("me", true, "할 일 하나 만들어 줘", "m_u");
  const card = { ...line("card", false, "", "m_card"), ref };
  const reply = line("reply", false, "만들었어요.", "m_a");
  const bubbles = [
    { id: "m_card", text: "", open: false, ref },
    { id: "m_a", text: "만들었어요.", open: false },
  ];
  const live = withTurns([person, card], 1, [turn("t1", "할 일 하나 만들어 줘", { state: "streaming", id: "m_u", after: null, base: 0, from: 1, bubbles })]);
  expect(live.confirmed).toEqual([]);
  const cardAt = live.lines.findIndex((each) => each.ref?.id === "item-1");
  const replyAt = live.lines.findIndex((each) => each.text === "만들었어요.");
  expect(cardAt).toBeGreaterThanOrEqual(0);
  expect(cardAt).toBeLessThan(replyAt);

  const settled = turn("t1", "할 일 하나 만들어 줘", { id: "m_u", after: null, base: 0, from: 1, bubbles });
  const done = withTurns([person, card, reply], 1, [settled]);
  expect(done.confirmed).toEqual([settled]);
  expect(done.lines.map((each) => each.key)).toEqual(["me", "card", "reply"]);
});

test("a read that began before a finished turn was sent draws that turn once, where the history holds it, and a later message after it", () => {
  // The read left before the second send (read 3, from 5) and came back holding that turn by id, then another tab's message.
  const history = [
    line("a", true, "첫 메시지", "m_u1"),
    line("b", false, "첫 답", "m_a1"),
    line("c", true, "둘째 메시지", "m_u2"),
    line("d", false, "둘째 답", "m_a2"),
    line("e", true, "다른 탭", "m_u3"),
    line("f", false, "다른 답", "m_a3"),
  ];
  const second = turn("t2", "둘째 메시지", { reply: "둘째 답", id: "m_u2", after: "m_a1", base: 2, from: 5 });
  const shown = withTurns(history, 3, [second]);
  expect(said(shown.lines)).toEqual(["me:첫 메시지", "agent:첫 답", "me:둘째 메시지", "agent:둘째 답", "me:다른 탭", "agent:다른 답"]);
  expect(shown.confirmed).toEqual([second]);
  expect(new Set(shown.lines.map((each) => each.key)).size).toBe(shown.lines.length);
});

test("two turns in a row that failed after one whose read had not landed stay in the order they were sent", () => {
  // A came back whole (the history holds it); B and C went out before the read holding A landed, so both anchors are
  // the line before A, and C names B, which the history does not hold, as the turn before it.
  const second = turn("t2", "그럼 롤백은요?", { state: "failed", reply: "롤백은", id: "m_u4", after: "m_a1", prior: "m_u3", base: 2, from: 3 });
  const third = turn("t3", "대답이 없네요", { state: "failed", reply: "", id: "m_u5", after: "m_a1", prior: "m_u4", base: 2, from: 4 });
  const shown = withTurns(kept, 5, [second, third]);
  expect(said(shown.lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:그럼 롤백은요?", "agent:롤백은", "me:대답이 없네요", "agent:"]);
});

// lina-app#353: an item page keeps its own turns and used to draw them after every history line, so a refresh put a
// later turn above the one just sent, and a steer below the reply that followed it.
const row = (key: string, mine: boolean, text: string, id: string, at: number): ThreadLine => ({ key, mine, text, at, state: "kept", id });
const own = (key: string, text: string, at: number): ThreadLine => ({ key, mine: true, text, at, state: "done" });

test("an item history keeps this page's turn below a later one and a steer above the reply it prompted", () => {
  const later = mergeItemTurns(
    [row("h0", true, "이전", "m0", 1), row("h1", true, "내가 보냄", "m1", 2), row("h2", false, "내 답", "m2", 3), row("h3", true, "다른 기기", "m3", 4), row("h4", false, "다른 답", "m4", 5)],
    [{ id: "m1", at: 2, bubbleIds: ["m2"], lines: [own("t1", "내가 보냄", 2), { key: "t1-reply", mine: false, text: "내 답", at: 3, state: "done" }] }],
  );
  expect(said(later)).toEqual(["me:이전", "me:내가 보냄", "agent:내 답", "me:다른 기기", "agent:다른 답"]);

  const pending = mergeItemTurns(
    [row("h0", true, "이전", "m0", 1), row("h3", true, "다른 기기", "m3", 5)],
    [{ at: 3, bubbleIds: [], lines: [own("t1", "내가 보냄", 3)] }],
  );
  expect(said(pending)).toEqual(["me:이전", "me:내가 보냄", "me:다른 기기"]);

  const steer = mergeItemTurns(
    [row("h0", true, "진행", "m0", 1), row("h1", true, "방향", "m1", 2), row("h2", false, "그렇게 할게요", "m2", 3)],
    [{ id: "m1", at: 2, bubbleIds: [], lines: [own("s1", "방향", 2)] }],
  );
  expect(said(steer)).toEqual(["me:진행", "me:방향", "agent:그렇게 할게요"]);
});
