import { expect, test } from "vitest";
import { stopReasonText } from ".";

// lina-app#241: one rule for every text a bot writes. A text is a unit: it is drawn as its own line whole, or it folds
// and the fold holds it, whole, to be opened. Never a part of it. Invented texts of the shapes the hub's long card holds
// (one to twelve sentences, lists on every mark style, numbers going down, quoted and bracketed passages, cut-off ends,
// English words, refs), made by a seeded generator so every run reads the same texts.

const WHOLE = ["가짜 화면을 다시 확인했다.", "가짜 목록의 줄 간격을 처음 시안대로 되돌렸다.", "남은 일은 내일 아침에 다시 본다.", "결정할 것은 둘째 갈래를 먼저 할지이다.", "가짜 시험이 모두 통과했다."];
const LIST = ["(1) 가짜 문구를 고쳤다.", "1) 가짜 버튼을 옮겼다.", "1. 가짜 칸을 넓혔다.", "① 가짜 줄을 붙였다.", "3. 가짜 표를 고쳤다. 2. 가짜 칸을 비웠다."];
const QUOTED = ['담당자가 "가짜 검사가 실패했다. 다시 하자."라고 말했다.', "가짜 화면(좁은 폭과 넓은 폭)을 다시 읽었다."];
const CUT = ["그리고 그 뒤에 세부를", "가짜 문구를 아직 고치는 중이", "가짜 줄은 '…'로", ".5초 뒤 첫 줄이 선다.", "~26초 걸리던 가짜 화면이 빨라졌다."];
const LATIN = ["가짜 deploy를 다시 돌렸다.", "가짜 고침은 fake#124에 묶었다.", "가짜 카드 t_ab12cd34가 기다린다.", "가짜 커밋 a1b2c3d를 올렸다.", "9 · 가짜 시작 / 22:08 · 가짜 검토"];

/** A seeded generator (mulberry32): the same texts on every run. */
function seeded(seed: number) {
  let value = seed >>> 0;
  return () => {
    value = (value + 0x6d2b79f5) >>> 0;
    let t = value;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function texts(count: number): string[] {
  const random = seeded(241);
  const pick = <T,>(list: readonly T[]) => list[Math.floor(random() * list.length)];
  return Array.from({ length: count }, () => {
    const sentences = 1 + Math.floor(random() * 12);
    const parts = Array.from({ length: sentences }, () => pick([WHOLE, WHOLE, LIST, QUOTED, CUT, LATIN]));
    return parts.map((kind) => pick(kind)).join(random() < 0.3 ? "\n" : " ");
  });
}

const TEXTS = [...texts(400), ...WHOLE, ...LIST, ...QUOTED, ...CUT, ...LATIN];

/** What no drawn line holds, read off the line itself: a Latin letter, a slash, the hub's cut, an opening inside a sentence or an end before its verb. */
function drawable(line: string): boolean {
  return !/[A-Za-z/…]/.test(line) && !/^[.,:;~)\]]/.test(line) && !/(?:을|를|에서|으로)$/.test(line.trim());
}

test("a stop reason is never cut: whole, or one folded line that opens to all of it", () => {
  for (const text of TEXTS) {
    const reason = stopReasonText(text);
    expect(reason?.text).toBe(text.trim());
    if (reason && !reason.folded) expect(drawable(reason.text.replace(/\n/g, " "))).toBe(true);
  }
  // A reason that is one of the core's internal start words is no sentence a bot wrote for the owner.
  expect(stopReasonText("initial_status")).toBeNull();
  expect(stopReasonText("가짜 시안 두 장을 올렸어요. 어느 쪽이 더 읽기 쉬운지 알려 주세요.")).toEqual({ text: "가짜 시안 두 장을 올렸어요. 어느 쪽이 더 읽기 쉬운지 알려 주세요.", folded: false });
  expect(stopReasonText("가짜 판 · fake-mac 상태 확인\n결정할 것: 오늘 바꿀지 정해 주세요.")).toEqual({ text: "가짜 판 · fake-mac 상태 확인\n결정할 것: 오늘 바꿀지 정해 주세요.", folded: true });
});
