import { describe, expect, test } from "vitest";
import type { AgentCard, AgentTalkHistory, GoalItem, Item, Run, TaskItem, TodoItem } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { storedCopy } from "../../client/src/data/stored";
import { TOKEN_KEY } from "../../client/src/data/token";
import { SyntheticSource } from "./data/synthetic-source";
import { buildModel, cardTitle, goalCards, goalState, itemChoices, itemContext, restatesReason, stopReasonText, storedTitle, unseenAgents, wholeTitle } from "../../client/src/model";
import { cardOf, resultFile, runLink } from "../../client/src/model/card";
import { approvalOf } from "./fixtures/approvals";
import { deskNodes, kindLabel } from "../../client/src/model/desk";
import { foldReason, nowMayShow, sentenceMayShow, unitMayShow, unitOf, withoutRefs } from "../../client/src/model/fold";
import { buildRecordLists, readingOf, runningAgents, todoList, type AgentGoals } from "../../client/src/model/items";
import { plainText } from "../../client/src/model/plain";
import { story } from "../../client/src/model/story";
import { answerOf } from "../../client/src/model/timeline";
import { keptLines, lapsedInPlace, threadOf } from "./screens/talk";
import { makeGoal, makeRun, makeTask, makeTodo } from "./test/helpers";
import { stateLabel, W } from "../../client/src/words";

const ctx = (rows: readonly Item[], today = "2026-12-04") => ({ rows, names: new Map([["ag", "리나"]]), today, ticked: false });

describe("fold", () => {
  test("comment folds only on path, command, hash, issue, address, fragment or latin", () => {
    for (const plain of ["오류 문구 초안을 공유했어요.", "카드 번호는 앞 여섯 자리까지 보여 줄까요?", "1.5배 빨라졌어요.", "LINA 코어 정리", "CI 기다림"]) expect(foldReason(plain)).toBeNull();
    expect(foldReason("src/payment/card-form 정리")).toBe("path");
    expect(foldReason("CHANGES.md 반영")).toBe("path");
    expect(foldReason("~/notes 보세요")).toBe("path");
    expect(foldReason("npm test --run 돌림")).toBe("command");
    expect(foldReason("`work next` 실행")).toBe("command");
    expect(foldReason("$ make dev 로 확인")).toBe("command");
    expect(foldReason("커밋 3f2a1c9 에 들어감")).toBe("hash");
    expect(foldReason("#36 끝나면 시작")).toBe("issue");
    expect(foldReason("lina-system/lina#201 기다림")).toBe("issue");
    expect(foldReason("https://example.org 참고")).toBe("address");
    expect(foldReason("카드사별로 바꾸는 중인데…")).toBe("fragment");
    expect(foldReason("   ")).toBe("fragment");
    expect(foldReason("위키: people 정리")).toBe("latin");
    expect(foldReason("Running npm test in packages")).toBe("latin");
  });

  test.each([
    ["가상 빌드에 새 판(dev ed0972f8ce) 고정: 기기가 돌아오면 (lina#456·#454 뒷일)", "가상 빌드에 새 판 고정: 기기가 돌아오면"],
    ["가짜 정리 #12 · a1b2c3d", "가짜 정리"],
    ["(lina#9) a1b2c3d4e5", ""],
    ["1.5배 빨라진 정리", "1.5배 빨라진 정리"],
    ["가짜 허브 앱 빌드를 a6687ba로 올리기", "가짜 허브 앱 빌드를 올리기"],
    ["가짜 코어를 dev 0aa65fe53a로 올리기 (lina#575 게이트 반영)", "가짜 코어를 올리기 (게이트 반영)"],
    ["가짜 정리 (lina#49·#50 뒷일)", "가짜 정리"],
    ["t_ab12cd34 가짜 1주 측정", "가짜 1주 측정"],
    ["[모래 16:52] 가짜 점검 정리", "가짜 점검 정리"],
    ["#12를 먼저 닫고 가짜 정리", "먼저 닫고 가짜 정리"],
    ["가짜 작업 (lina-app #131 뒤 정리)", "가짜 작업 (뒤 정리)"],
    ["G106 가짜 제안 순서 정리", "가짜 제안 순서 정리"],
    ["가짜 검토 (OT-SIO123, 바로 끝내기)", "가짜 검토 (바로 끝내기)"],
    ["가짜 묶음 반영 (#631·#663·앱 #120·#130)", "가짜 묶음 반영"],
    ["lina#434: 가짜 문구 없애기", "가짜 문구 없애기"],
    ["가짜 판(dev ed0972f8ce) 고정", "가짜 판 고정"],
    ["T587 가짜  두 칸 () 정리", "가짜 두 칸 정리"],
    ["가짜 대기 (표지 카드, t_50f7c3ed)", "가짜 대기 (표지 카드)"],
    ["가짜 PR #8 검사 대기", "가짜 PR 검사 대기"],
    ["가짜 코어를 dev 1a2b3c4d5e로, 앱 빌드를 6f7e8d9c로 올리기", "가짜 코어를, 앱 빌드를 올리기"],
    ["가짜 전환 뒷정리: 착지 a1b2c3d,, 전환 문서 한 줄", "가짜 전환 뒷정리: 착지, 전환 문서 한 줄"],
    ["가짜 착지,, 전환 문서", "가짜 착지, 전환 문서"],
    ["가짜 코어 올리기 (가짜 프록시 · #12 · a1b2c3d · #13 · 반영)", "가짜 코어 올리기 (가짜 프록시 · 반영)"],
    ["가짜 코어 올리기 (가짜 프록시 · · · 반영)", "가짜 코어 올리기 (가짜 프록시 · 반영)"],
    ['가짜 코어 올리기 (가짜값 "" 반영)', "가짜 코어 올리기 (가짜값 반영)"],
    ["가짜 정리 '' 마무리", "가짜 정리 마무리"],
    ["가짜 판을 main 0aa65fe53a로 고정", "가짜 판을 고정"],
    ["가짜 판 고정 dev 0aa65fe53a,", "가짜 판 고정"],
    ["· 가짜 문서 다듬기 ·", "가짜 문서 다듬기"],
    [", 가짜 문서 다듬기,", "가짜 문서 다듬기"],
    ["가짜 설정 한 줄 (#9) —", "가짜 설정 한 줄"],
    ["가짜 정리 [#4] 마무리", "가짜 정리 마무리"],
    ["가짜 정리 ( · ) 마무리", "가짜 정리 마무리"],
    ["가짜 정리 [ , ] 마무리", "가짜 정리 마무리"],
    ["가짜 묶음: #3, #4, 가짜 반영", "가짜 묶음: 가짜 반영"],
    ["가짜 정리 · #5 · · 마무리", "가짜 정리 · 마무리"],
    ["가짜 정리 (#5, 마무리)", "가짜 정리 (마무리)"],
    ['가짜 착지 ,, 전환 · · 문서 () [] "" 끝 ,', "가짜 착지, 전환 · 문서 끝"],
    ["( · 가짜 · )", "(가짜)"],
    ["1.5배 빨라진 정리 - 가짜", "1.5배 빨라진 정리 - 가짜"],
    ["", ""],
    ["가짜 fake_lines 요약 모델 바꾸기", "가짜 요약 모델 바꾸기"],
    ["가짜 요약 설정 넣기 (fake.board_lines) + 노출된 FAKE_GATEWAY_KEY 확인", "가짜 요약 설정 넣기 + 노출된 확인"],
    ["가짜 코어 올리기 (FakeRecord.cardId 서버 반영)", "가짜 코어 올리기 (서버 반영)"],
    ["가짜 설정 한 줄 (fakeKeyHelper) —", "가짜 설정 한 줄"],
    ["가짜 가드 고치기 (active_fake)", "가짜 가드 고치기"],
    ["가짜 예외 정리: 깬 카드의 active_fake를 풀기", "가짜 예외 정리: 깬 카드의 풀기"],
    ["가짜 반영 (FAKE_TIMEZONE·skip_fakes) + 재시작", "가짜 반영 + 재시작"],
    ["가짜 잠재 결함 (fake_tether.tether_dev 시리얼 없이 호출)", "가짜 잠재 결함 (시리얼 없이 호출)"],
    ["가짜 대기 보완: 구형 _open_fakes 경로", "가짜 대기 보완: 구형 경로"],
    ["가짜 착지 대기 (표지 카드 8)", "가짜 착지 대기"],
    ["가짜 표지 카드 3 정리", "가짜 정리"],
    ["가짜 card 12 정리", "가짜 정리"],
    ["가짜 카드 3장 정리", "가짜 카드 3장 정리"],
    ["가짜 대기 (표지 카드)", "가짜 대기 (표지 카드)"],
    ["macOS 가짜 정리와 iPhone 가짜 확인", "macOS 가짜 정리와 iPhone 가짜 확인"],
    ["가짜 omo-task 정리, GitHub 확인", "가짜 omo-task 정리, GitHub 확인"],
    ["허브 가짜 .env 배포", "허브 가짜 .env 배포"],
    ["가짜 정산 표 손보기: lina-app#12(지난 판 되돌림) 이후 마무리", ""],
    ["가짜 정산 표 손보기: lina#12 (지난 판 되돌림) 이후 마무리", ""],
    ["가짜 정리 · a1b2c3d(앞 판) 뒤 마무리", ""],
    ["lina#12(지난 판 되돌림) 이후 마무리", ""],
    ["가짜 요약: (초안) 문서 정리", "가짜 요약: (초안) 문서 정리"],
    ["가짜 반영: lina#12 (앞 판)", "가짜 반영 (앞 판)"],
    ["가짜 관문(lina#12)을 옮기기", "가짜 관문을 옮기기"],
    ["가짜 카드(t_ab12cd34)를 열 때 확인", "가짜 카드를 열 때 확인"],
    ["가짜 워크트리(a1b2c3d4e5)에서 확인", "가짜 워크트리에서 확인"],
    ["가짜 설정(fake_lines)의 값 정리", "가짜 설정의 값 정리"],
    ["가짜 묶음 (표지 카드 8)은 닫기", "가짜 묶음은 닫기"],
    ["가짜 파일에서 fake_owner()를 저장된 값으로 바꾼다", "가짜 파일에서 저장된 값으로 바꾼다"],
    ["가짜 저장소(가짜 사본 t_ab12cd34 따로)에서 돌린다", "가짜 저장소(가짜 사본 따로)에서 돌린다"],
    ["가짜 앱 반영: (가짜 17회차 앞)", "가짜 앱 반영 (가짜 17회차 앞)"],
    ["가짜 앱 반영: (lina#9 가짜 17회차 앞)", "가짜 앱 반영 (가짜 17회차 앞)"],
    ["가짜 묶음: (가짜 앞) 뒤 정리", "가짜 묶음: (가짜 앞) 뒤 정리"],
    ["가짜 설정 고침 + t_ab12cd34 목록 정리", "가짜 설정 고침 + 목록 정리"],
    ["가짜 조건 (가짜 값 = a1b2c3d4e5).", "가짜 조건."],
    ["가짜 정리 (lina#49 뒷일)", "가짜 정리"],
    ["가짜 정리 (lina#49·#50 후속)", "가짜 정리"],
    ["가짜 정리 (#12, 관련 건) 마무리", "가짜 정리 마무리"],
    ["가짜 판 고정: 기기가 돌아오면 (lina#456·#454 뒷일)", "가짜 판 고정: 기기가 돌아오면"],
    ["가짜 관문(lina#12 건)을 옮기기", "가짜 관문을 옮기기"],
    ["가짜 정리 (lina#49 끝나면 바로 시작)", "가짜 정리 (끝나면 바로 시작)"],
    ["가짜 정리 (#12 사건 정리)", "가짜 정리 (사건 정리)"],
    ["가짜 정리 (뒷일)", "가짜 정리 (뒷일)"],
    ["새 a1b2c3d4e5로 충족됨.", ""],
    ["더 새 dev 0aa65fe53a로 충족됨.", ""],
    ["모든 lina#12를 닫았다.", ""],
    ["새 t_ab12cd34로 옮겼다.", ""],
    ["노출된 FAKE_KEY를 지웠다.", ""],
    ["새 판은 a1b2c3d4e5.", ""],
    ["대신 lina#12·lina#13과 파일이 겹치면 먼저 둔다.", ""],
    ["가짜 범위 lina#12~lina#14는 본문에 있다.", ""],
    ["가짜 짝 lina#12 ↔ t_ab12cd34 정리.", ""],
    ["가짜 두 묶음+fake_config 정리.", ""],
  ])("withoutRefs(%j) -> %j", (title, cut) => {
    expect(withoutRefs(title)).toBe(cut);
  });

  test.each([
    ["가짜 빌드를 마쳤다.", true], ["가짜 지연이 0.5초 늘었다.", true], ["가짜 판 1.2.3을 깔았다.", true],
    ["이 가짜 카드는 멈췄다.", true], ["그 일은 오늘 가 볼 예정.", true], ["가짜 결과: 배포 성공.", true],
    ["가짜 화면 (두 번째 판) 정리를 마침.", true], ["가짜 요청은 '실제'로 바꿈.", true],
    [".5초 무렵 다시 봤다.", false], [": 가짜 빌드 통과.", false], ["을 먼저 고쳤다.", false], ["5초.", false],
    ["2.", false], ["2) → 가짜 대기로 고침.", false], ["1) 가짜 설정이 돌았다.", true],
    ["가짜 묶음(항목 각 6) 기준을 확인했다.", true], ["가짜 묶음 (항목 6) 기준을 확인했다.", true],
    ["가짜 묶음 (겉 칸 (속 칸 2) 끝 칸 3) 정리함.", true], ["가짜 순서: 1) 빌드를 마친다. 2) 배포를 한다.", true],
    ["가짜 묶음 (항목 6) 다음은 2) 배포를 한다.", true], ["가짜 묶음 (겉 칸 (속 칸 2) 끝을 정리함.", false],
    ["가짜 순서:", false], ["가짜 표 칸 |", false], ["가짜 묶음 (", false], ["가짜 묶음 (가짜 앞 정리.", false],
    ['가짜 댓글의 세 번 끊겼다"는 틀렸다.', false], ["가짜 파일 를 고쳤다.", false], ["가짜 묶음은 이.", false],
    ["가짜 설정은 노출된.", false], ["가짜 수정이 merged 되었다.", false], ["가짜 PR 검사 대기", false],
    ["Codex 가짜 검토를 받음.", false], ["가짜 S2는 뒤에 얹는다.", false], ["가짜 묶음 N1·N2를 닫았다.", false],
    ["가짜 결함 D1~D7을 모았다.", false], ["가짜 검사가 rc 0으로 끝남.", false], ["가짜 정리 #12 끝.", false],
    ["", false], ["12:30", false],
  ])("sentenceMayShow(%j) is %s", (s, shows) => { expect(sentenceMayShow(s)).toBe(shows); });

  test.each([
    ["가짜 순서:\n1. 가짜 빌드 통과.\n2. `fake run`\n3. 가짜 화면 확인.", false],
    ["가짜 할 일 1. fake build 정리. 가짜 시험을 마침.", false],
    ["가짜 지연이 0.5초 늘었다. 가짜 판 1.2.3을 깔았다.", true],
    ['가짜 담당자가 "검사가 실패했다. 다시 시도하자."라고 말했다.', true],
    ["가짜 설정 notes.md를 고쳤다. 가짜 시험을 마침.", false],
    ["copy/fake.json 키 12개를 바꿈 (3f2a1c9)", false],
    ["가짜 수정이 merged 되었다. 가짜 시험을 마침.", false],
    ['가짜 댓글의 세 번 끊겼다"는 틀렸다. 가짜 시험을 마침.', false],
    ["가짜 S2는 뒤에 얹는다. 가짜 결함 D1~D7을 모았다.", false],
    ["백업 대체는 t_e6e0f90a 가 맡는다.", false],
    ["남은 범위 lina#718 라 카드 완료 금지.", false],
    ["주소: http://hub.example.com:8080/ 되돌릴 커밋: e37e43f", false],
    ["그 일은 오늘 가 볼 예정.", true], ["주소: 아직 정하지 않음.", true], ["(…)", false], ["결과: ✅", true],
    ["결과: 배포 성공, 커밋: a1b2c3d. 정리함.", false],
    ["fake_option' 값은 꺼져 있다. 다음 판에서 다시 확인함.", false],
    ["그 뒤 디스패처가 152번 `fake_field` 로 막았다.", false],
    ["안전망 =2026-11-16T03:30+09:00", false], ["확인할 가짜 결과:", false],
    ["확인할 가짜 결과:\n1. 가짜 빌드 통과.\n2. 가짜 시험 통과.\n3. 가짜 화면 확인.", true],
    ["남은 일: 1. 설정을 고친다. 2. 서버를 켠다. 고치는 중이", false],
    ["남은 일: 1) 목록을 연다. 3) 금액 칸을 누른다.", true],
    ["가짜 묶음(항목 각 6) 기준을 확인했다.", true], ["가짜 금액 줄을 다시 붙였고 그 뒤에 세부를", false],
    ["가짜 항목을 하나 추가.", true],
  ])("unitMayShow(unitOf(%j)) is %s", (text, shows) => { expect(unitMayShow(unitOf(text))).toBe(shows); });

  test("unitOf and digit-run rules", () => {
    expect(unitOf("[가짜 기록 11-16 09:41 · 목표] **가짜 줄을 붙였다** (lina#12).\n둘째 줄  그대로.")).toBe("가짜 줄을 붙였다.\n둘째 줄 그대로.");
    for (const [text, ok] of [["가짜 가격은 12345678원으로 정했다.", true], ["가짜 누적 건수가 1234567건을 넘었다.", true], ["가짜 매출은 1234567,890원이다.", true], ["가짜 판은 아직 1234567 그대로다.", false], ["가짜 해시 1234567을 지웠다.", false], ["가짜 판을 4815162342로 올렸다.", false], ["가짜 판은 4815162342.", false]] as const) {
      expect(foldReason(text)).toBe(ok ? null : "hash");
    }
    expect(wholeTitle("가상 화면 정리 (가짜를 a1b2c3d로)")).toBeNull();
    expect(wholeTitle("가상 화면 정리 (a1b2c3d)")).toBe("가상 화면 정리");
    expect(wholeTitle("가상 화면 정리 (lina#12·#13)")).toBe("가상 화면 정리");
    expect(wholeTitle("가짜 가격은 12345678원으로 정했다.")).toBe("가짜 가격은 12345678원으로 정했다.");
    expect(withoutRefs("가짜 가격은 12345678원으로 정했다.")).toBe("가짜 가격은 12345678원으로 정했다.");
    expect(withoutRefs("가짜 매출은 1234567,890원이다.")).toBe("가짜 매출은 1234567,890원이다.");
    expect(wholeTitle("가짜 판은 아직 4815162342 그대로다.")).toBeNull();
    expect(withoutRefs("가짜 빌드 4815162342 올리기")).toBe("가짜 빌드 올리기");
  });

  test("stop reason is never cut: whole or folded", () => {
    const WHOLE = ["가짜 화면을 다시 확인했다.", "가짜 목록의 줄 간격을 처음 시안대로 되돌렸다.", "남은 일은 내일 아침에 다시 본다.", "결정할 것은 둘째 갈래를 먼저 할지이다.", "가짜 시험이 모두 통과했다."];
    const LIST = ["(1) 가짜 문구를 고쳤다.", "1) 가짜 버튼을 옮겼다.", "1. 가짜 칸을 넓혔다.", "① 가짜 줄을 붙였다.", "3. 가짜 표를 고쳤다. 2. 가짜 칸을 비웠다."];
    const QUOTED = ['담당자가 "가짜 검사가 실패했다. 다시 하자."라고 말했다.', "가짜 화면(좁은 폭과 넓은 폭)을 다시 읽었다."];
    const CUT = ["그리고 그 뒤에 세부를", "가짜 문구를 아직 고치는 중이", "가짜 줄은 '…'로", ".5초 뒤 첫 줄이 선다.", "~26초 걸리던 가짜 화면이 빨라졌다."];
    const LATIN = ["가짜 deploy를 다시 돌렸다.", "가짜 고침은 fake#124에 묶었다.", "가짜 카드 t_ab12cd34가 기다린다.", "가짜 커밋 a1b2c3d를 올렸다.", "9 · 가짜 시작 / 22:08 · 가짜 검토"];
    let seed = 241 >>> 0;
    const rnd = () => {
      seed = (seed + 0x6d2b79f5) >>> 0;
      let t = Math.imul(seed ^ (seed >>> 15), seed | 1);
      t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
    const pick = <T,>(list: readonly T[]) => list[Math.floor(rnd() * list.length)];
    const generated = Array.from({ length: 400 }, () => Array.from({ length: 1 + Math.floor(rnd() * 12) }, () => pick([WHOLE, WHOLE, LIST, QUOTED, CUT, LATIN])).map(pick).join(rnd() < 0.3 ? "\n" : " "));
    const drawable = (line: string) => !/[A-Za-z/…]/.test(line) && !/^[.,:;~)\]]/.test(line) && !/(?:을|를|에서|으로)$/.test(line.trim());
    for (const text of [...generated, ...WHOLE, ...LIST, ...QUOTED, ...CUT, ...LATIN]) {
      const reason = stopReasonText(text);
      expect(reason?.text).toBe(text.trim());
      if (reason && !reason.folded) expect(drawable(reason.text.replace(/\n/g, " "))).toBe(true);
    }
    expect(stopReasonText("initial_status")).toBeNull();
    expect(stopReasonText("가짜 시안 두 장을 올렸어요. 어느 쪽이 더 읽기 쉬운지 알려 주세요.")).toEqual({ text: "가짜 시안 두 장을 올렸어요. 어느 쪽이 더 읽기 쉬운지 알려 주세요.", folded: false });
    expect(stopReasonText("가짜 판 · fake-mac 상태 확인\n결정할 것: 오늘 바꿀지 정해 주세요.")).toEqual({ text: "가짜 판 · fake-mac 상태 확인\n결정할 것: 오늘 바꿀지 정해 주세요.", folded: true });
  });
});

describe("plainText, nowMayShow, deskNodes", () => {
  test("plainText strips markers and keeps lines intact", () => {
    expect(plainText("검토 통과 · **설정 파일 옮기기 (메모 이전 건너뜀)**")).toBe("검토 통과 · 설정 파일 옮기기 (메모 이전 건너뜀)");
    expect(plainText("**배포 순서**를 정해 주세요. *짧게* 부탁해요.")).toBe("배포 순서를 정해 주세요. 짧게 부탁해요.");
    expect(plainText("__굵게__ 쓴 말과 ~~지운 말~~")).toBe("굵게 쓴 말과 지운 말");
    expect(plainText("* 첫 항목\n- 둘째 항목")).toBe("첫 항목\n- 둘째 항목");
    for (const text of ["** **", "**", "  ", "****\n  \n__ __", "~~"]) expect(plainText(text)).toBe("");
    expect(plainText("t_27363156 확인함")).toBe("t_27363156 확인함");
    expect(plainText("첫 화면 문구를 짧게 고쳤어요.")).toBe("첫 화면 문구를 짧게 고쳤어요.");
    for (const [text, shown] of [["가짜 결과:", "가짜 결과:"], ["가짜 결과:\n\n- 가짜 빌드 통과.", "가짜 결과:\n- 가짜 빌드 통과."], ["가짜 결과:\n- 가짜 빌드 통과.\n- 가짜 시험 통과.\n- 가짜 화면 확인.", "가짜 결과:\n- 가짜 빌드 통과.\n- 가짜 시험 통과.\n- 가짜 화면 확인."], ["가짜 순서:\n가짜 바닥:\n1) 가짜 스키마.", "가짜 순서:\n가짜 바닥:\n1) 가짜 스키마."], ["가짜 주소는 http://fake.example.test 이다", "가짜 주소는 http://fake.example.test 이다"]] as const) {
      expect(plainText(text)).toBe(shown);
    }
  });

  test("nowMayShow and restatesReason", () => {
    for (const line of ["변경마다 한 줄 요약을 붙이는 중", "가짜 목록 셋을 차례로 맞추는 중", "가".repeat(40), "리나맥 관리자 실행과 권한 허용을 기다리는 중", "리나허브 오씨엑스 홈을 한 번 재시작하고 준비 상태 확인함", "옛 허브 맥 폐기 확정을 반영함", "11-10·11-11·11-17 계획 수치를 정정했다", "5개 항목을 확인함"]) expect(nowMayShow(line), line).toBe(true);
    for (const line of ["가".repeat(41), "목록을 맞췄다. 이제 표를 그리는 중", "목록을 맞추는 중\n표를 그리는 중", "t_ab12cd34 결과를 기다리는 중", "w-4603 결과를 기다리는 중", "lina#12를 고치는 중", "#12 뒤 정리를 하는 중", "문서/목록을 고치는 중", "src/a.ts를 고치는 중", "npm 시험을 돌리는 중", "Running npm test", "", "34·36·37·39번 변경을 메인에 합침", "주문 기능을 마지막 44번 변경까지 메인에 합침", "허브맥 접속이 끊겨 일을 쉬고 재로그인을 기다림", "허브 맥 재부팅 시험 승인을 기다리는 중", "변경 12를 되돌림", "커밋 3을 다시 읽음", "가짜 기기 10.0.0.1에 다시 접속함"]) expect(nowMayShow(line), line).toBe(false);
    expect(restatesReason("review", "검증 중")).toBe(true);
    expect(restatesReason("blocked_by_item", "다른 일을 기다리는 중")).toBe(true);
    expect(restatesReason("decision", "결정 필요")).toBe(true);
    expect(restatesReason("review", "실패 화면 세 곳 문구 비교 중")).toBe(false);
    expect(restatesReason("hold", "정한 시각을 기다리는 중")).toBe(false);
    expect(restatesReason("gate", "검사를 기다리는 중")).toBe(false);
    expect(restatesReason(null, "검증 중")).toBe(false);
  });

  test("a file's kind is a short extension of its own name, never a sentence after a dot", () => {
    const names = ["quote.pdf", "backup.tar.gz", "G1/page.code-workspace", "회의록.최종 수정본 2026년 12월 24일", "회의록.최종본", "v1.2/README", "G1/.gitignore", "notes."];
    expect(names.map(kindLabel)).toEqual(["PDF", "GZ", "CODE-WORKSPACE", null, null, null, null, null]);
  });

  test("deskNodes names goal folders by title", () => {
    const id = "0f8e2c4a-6b1d-4e3f-9a7c-2d5b8e1f4c60";
    const nodes = deskNodes({
      repo: "inbox",
      entries: [
        { path: id, kind: "folder", changed_at: 1_796_000_000, goal: { id, title: "싱글 발매 준비", started_at: 1_796_000_000, state: "open" } },
        { path: `${id}/result.md`, kind: "file", size: 10, changed_at: 1_796_000_000, changed_by: { kind: "agent", name: "LINA" } },
        { path: "scans", kind: "folder", changed_at: 1_796_000_000 },
        { path: "quote.pdf", kind: "file", size: 10, changed_at: 1_796_000_000, changed_by: { kind: "agent", name: "LINA" } },
      ],
    });
    expect(nodes.map(({ name, path }) => [name, path])).toEqual([["싱글 발매 준비", id], ["scans", "scans"], ["quote.pdf", "quote.pdf"]]);
    expect(nodes[0].children.map((node) => node.name)).toEqual(["result.md"]);
  });

  // Numbers count too, so the old order, which followed the machine's language, fails this in every language.
  test("deskNodes puts folders and files in one order, whatever language the machine has", () => {
    const names = ["scans", "10차 녹음", "싱글", "2차 녹음"], sorted = ["2차 녹음", "10차 녹음", "싱글", "scans"], changed_at = 1_796_000_000;
    const order = (direction: 1 | -1) => deskNodes({ repo: "inbox", entries: names.flatMap((name) => [
      { path: `${name}.md`, kind: "file" as const, size: 1, changed_at }, { path: name, kind: "folder" as const, changed_at },
    ]) }, { column: "name", direction }).map((node) => node.name);
    expect(order(1)).toEqual([...sorted, ...sorted.map((name) => `${name}.md`)]);
    const back = [...sorted].reverse();
    expect(order(-1)).toEqual([...back, ...back.map((name) => `${name}.md`)]);
  });
});

describe("todos, cards, goals, and agents", () => {
  const own = makeTodo({ id: "own", title: "우유 사기", todo: { opened_by: "person", endable: true } });
  const agents = makeTodo({ id: "agent", title: "서명한 신청서 보내기", todo: { reason: "은행이 기다립니다", recommend: "오늘 보내기", endable: true } });
  const lapsed = makeTodo({ id: "lapsed", title: "어느 색으로 할까요?", todo: { options: ["빨강", "초록"] } });
  const answeredTodo = makeTodo({ id: "answered", title: lapsed.title, state: "done", on_person: false, todo: { options: ["빨강", "초록"], answer: "빨강", answered_by: "person" } });
  const bare = makeTodo({ id: "bare", title: "서류 확인" });
  type M = AgentTalkHistory["messages"][number];
  const q = (state: string, answer: string | null = null) => ({ options: ["빨강", "초록"], recommend: null, state, answer, answered_by: answer ? "person" : null, answered_at: null });
  const parts = (messages: readonly unknown[], items: readonly Item[]) => {
    const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => items.find((item) => item.id === id));
    return threadOf([...lines], 300).flatMap((p) => (p.kind === "card" ? [`card:${p.line.ref.id}`] : p.kind === "asked" ? [`asked:${p.asked.answer ?? p.asked.state}`] : p.kind === "group" ? p.lines.map((l) => l.text) : []));
  };

  test("an open question's card says above its title that it is a question, whose and for which goal; an approval offers approving first", () => {
    const goal = makeGoal({ id: "g1", title: "가계부 자동 정리" });
    const inGoal = makeTodo({ id: "q1", title: "어느 카드로 할까요?", goal_id: goal.id, todo: { options: ["신한", "국민"] } });
    expect(cardOf(inGoal, ctx([goal, inGoal]))).toMatchObject({ above: "질문 · 리나 · 가계부 자동 정리", status: "" });
    expect(cardOf(lapsed, ctx([lapsed]))).toMatchObject({ above: "질문 · 리나", status: "" });
    // A judgement says so, gives its reason and recommends nothing, even when a recommendation is recorded.
    const judged = makeTodo({ id: "q2", title: "원안으로 낼까요?", todo: { options: ["원안", "수정본"], recommend: "수정본", reason: "원작자의 동의가 아직 없어요.", judgement: true } });
    expect(cardOf(judged, ctx([judged]))).toMatchObject({ above: "판단 · 리나", reason: "원작자의 동의가 아직 없어요.", options: [{ value: "원안", recommended: false }, { value: "수정본", recommended: false }] });
    // The person's own to-do is a row with its mark: nothing stands above its title.
    expect(cardOf(own, ctx([own])).above).toBeNull();
    const approval = makeTodo({ id: "ap", title: "secret_share", todo: { options: ["reject", "approve"], approval: approvalOf("secret-share") } });
    expect(cardOf(approval, ctx([approval]))).toMatchObject({ above: null, options: [{ value: "approve" }, { value: "reject" }] });
  });

  test("an answered question keeps its reason once its goal has ended; a ticked to-do and an approval have none (lina#1670)", () => {
    const reason = "계약서에 주소가 필요해요.", done = { state: "done", on_person: false } as const;
    const asked = makeTodo({ ...done, id: "asked", title: "새 주소가 어디예요?", todo: { reason, answer: "서울", answered_by: "person" } });
    // The core makes a question without options endable once its goal is done or stopped.
    const ended = makeTodo({ ...asked, todo: { ...asked.todo, endable: true } });
    const byAgent = makeTodo({ ...done, id: "by-agent", todo: { reason, answer: "서울", answered_by: "agent", answer_source: "evidence" } });
    const ticked = makeTodo({ ...done, id: "ticked", title: "서명한 신청서 보내기", todo: { reason, answer: "", answered_by: "person", endable: true } });
    const approved = makeTodo({ ...done, id: "approved", todo: { reason, options: ["approve", "reject"], answer: "approve", answered_by: "person", approval: approvalOf("find-delete") } });
    expect([asked, ended, byAgent, ticked, approved].map((item) => cardOf(item, ctx([item])).reason)).toEqual([reason, reason, reason, null, null]);
  });

  test("of two questions with one title and answer, an entry names no item until both cards are read (lina#1670)", () => {
    const first = makeTodo({ ...answeredTodo, id: "first" }), second = makeTodo({ ...answeredTodo, id: "second" });
    const messages = [first, second].flatMap(({ id }, i) => [
      { id: `call-${id}`, role: "clarify", content: lapsed.title, timestamp: 100 + i * 10, question: q("answered", "빨강") },
      { id: `card-${id}`, role: "assistant", content: "", timestamp: 101 + i * 10, ref: { kind: "item", id } },
    ]);
    const named = (items: readonly Item[]) => lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => items.find((item) => item.id === id)).flatMap((line) => line.asked ? [line.asked.item] : []);
    expect(named([second])).toEqual([undefined, undefined]);
    expect(named([first, second])).toEqual(["first", "second"]);
    // The history may lack the first one's card; the second's still may not stand for it.
    messages.splice(1, 1);
    expect(named([first, second])).toEqual([undefined, undefined]);
  });

  test("agent-opened vs person to-dos: marks, groups, and inline lapsed card placement", () => {
    const rows = [own, agents, lapsed, bare];
    expect(cardOf(own, ctx(rows)).mark).toEqual({ kind: "checkbox", ticked: false });
    expect(cardOf(agents, ctx(rows)).mark).toEqual({ kind: "checkbox", ticked: false });
    expect(cardOf(lapsed, ctx(rows)).mark).toEqual({ kind: "question" });
    expect(cardOf(bare, ctx(rows)).mark).toEqual({ kind: "question" });

    const lists = buildRecordLists(rows, []);
    const list = todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, "2026-12-04", false);
    expect(Object.fromEntries(list.groups.map((g) => [g.id, g.rows.map((r) => [r.id, r.kind])]))).toEqual({
      today: [["agent", "question"], ["lapsed", "question"], ["bare", "question"]],
      later: [["own", "todo"]],
    });

    const m1 = [
      { role: "user", content: "색 정해줘", timestamp: 100, id: "u1", state: "complete" },
      { role: "clarify", content: lapsed.title, timestamp: 101, id: "q1", question: q("unanswered") },
      { role: "assistant", content: "다른 것도 볼게요.", timestamp: 102, id: "a1" },
      { role: "assistant", content: "", timestamp: 103, id: "c1", ref: { kind: "item", id: lapsed.id } },
    ] as M[];
    expect(parts(m1, [lapsed])).toEqual(["색 정해줘", `card:${lapsed.id}`, "다른 것도 볼게요."]);
    expect(parts([m1[0], { role: "clarify", content: lapsed.title, timestamp: 101, id: "q1", question: q("answered", "빨강") }, { role: "assistant", content: "", timestamp: 103, id: "c1", ref: { kind: "item", id: answeredTodo.id } }], [answeredTodo])).toEqual(["색 정해줘", "asked:빨강"]);

    const ask = (n: number, state: string) => ({ role: "clarify", content: lapsed.title, timestamp: 100 + n, id: `call_${n}`, question: q(state, state === "answered" ? "빨강" : null) });
    const card = (n: number, id: string) => ({ role: "assistant", content: "", timestamp: 100 + n, id: `m_c${n}`, ref: { kind: "item", id } });
    expect(parts([ask(1, "answered"), card(2, answeredTodo.id), ask(3, "answered"), ask(4, "unanswered"), card(5, lapsed.id)], [lapsed, answeredTodo])).toEqual(["asked:빨강", "asked:빨강", `card:${lapsed.id}`]);
    expect(parts([{ role: "clarify", content: lapsed.title, timestamp: 101, id: "c1", question: q("answered", "빨강") }, card(3, lapsed.id)], [lapsed])).toEqual(["asked:빨강", `card:${lapsed.id}`]);

    const second = { ...lapsed, id: "lapsed-2" };
    expect(parts([ask(1, "unanswered"), card(2, lapsed.id), { role: "assistant", content: "하나", timestamp: 102, id: "a1" }, ask(4, "unanswered"), { role: "assistant", content: "둘", timestamp: 104, id: "a2" }, card(6, second.id)], [lapsed, second])).toEqual([`card:${lapsed.id}`, "하나", `card:${second.id}`, "둘"]);
    expect(parts([ask(1, "unanswered"), card(2, lapsed.id), { role: "assistant", content: "하나", timestamp: 102, id: "a1" }, ask(4, "unanswered")], [lapsed])).toEqual([`card:${lapsed.id}`, "하나", "asked:unanswered"]);
  });

  // The history lists an approval's card before the call's entry (lina#312), an approval kept before that the other way
  // round, and a question's entry before its card.
  test("a to-do's card and the entry of the call that asked it draw as one, in each order the history lists them (lina#551)", () => {
    const approval = makeTodo({ id: "ap", title: "find -delete", todo: { options: ["approve", "reject"], judgement: true, approval: approvalOf("find-delete") } });
    const ended = (open: TodoItem, answer: string) => makeTodo({ ...open, state: "done", on_person: false, todo: { ...open.todo, answer, answered_by: "person" } });
    const card = (n: number, id: string) => ({ role: "assistant", content: "", timestamp: 100 + n, id: `m_c${n}`, ref: { kind: "item", id } });
    const entry = (n: number, role: string, of: TodoItem, answer: string | null) => ({ role, content: of.title, timestamp: 100 + n, id: `call_${n}`, question: q(answer === null ? "unanswered" : "answered", answer), ...(of.todo.approval ? { target: of.todo.approval.target, words: of.todo.approval.words } : {}) });
    const once = (role: string, open: TodoItem, answer: string, listed: (asked: unknown) => unknown[]) => {
      expect(parts(listed(entry(2, role, open, null)), [open])).toEqual([`card:${open.id}`]);
      expect(parts(listed(entry(2, role, open, answer)), [ended(open, answer)])).toEqual([`asked:${answer}`]);
    };
    once("approval", approval, "approve", (asked) => [card(1, approval.id), asked]);
    once("approval", approval, "approve", (asked) => [asked, card(1, approval.id)]);
    once("clarify", lapsed, "빨강", (asked) => [asked, card(1, lapsed.id)]);
    // Two approvals under one rule's name: each card takes the entry that follows it, so the settled one stays settled.
    const again = makeTodo({ ...approval, id: "ap-2" });
    const twice = [card(1, approval.id), entry(2, "approval", approval, "reject"), { role: "assistant", content: "하지 않았어요.", timestamp: 103, id: "a1" }, card(4, again.id), entry(5, "approval", again, null)] as M[];
    expect(parts(twice, [ended(approval, "reject"), again])).toEqual(["asked:reject", "하지 않았어요.", `card:${again.id}`]);
    // The history is read after the answer and the item list before it: the approval's own entry settles its card.
    expect(parts([card(1, approval.id), entry(2, "approval", approval, "approve")], [approval])).toEqual(["asked:approve"]);
    // A to-do no call asked, open or done, keeps its card when a question of the same words is answered after it.
    for (const told of [makeTodo({ id: "told", title: lapsed.title }), makeTodo({ id: "told", title: lapsed.title, state: "done", on_person: false, todo: { answer: "", answered_by: "person" } })]) {
      expect(parts([card(1, told.id), entry(2, "clarify", lapsed, "빨강"), card(3, answeredTodo.id)], [told, answeredTodo])).toEqual([`card:${told.id}`, "asked:빨강"]);
    }
  });

  test("goal-ask codes map to app labels everywhere", () => {
    const SENT = [{ state: "stopped", options: ["continue", "stop"], recommend: "continue", reason: "runs" }, { state: "stuck", options: ["change", "stop"], recommend: "change", reason: "no_progress" }] as const;
    const g = makeGoal({ id: "g1", title: "가계부 자동 정리", state: "waiting", goal: { tasks_verified: 1, tasks_planned: 3 } });
    const codes = new Set<string>(SENT.flatMap((s) => [s.state, s.reason, ...s.options]));
    const ask = (s: (typeof SENT)[number], extra: Partial<TodoItem> = {}, answer: string | null = null) => makeTodo({ id: `t-${s.state}`, title: s.state, state: answer === null ? "waiting" : "done", on_person: answer === null, goal_id: g.id, ...extra, todo: { answer, answered_by: answer === null ? null : "person", options: [...s.options], reason: s.reason, recommend: s.recommend } });
    for (const s of SENT) {
      const card = cardOf(ask(s), ctx([g]));
      expect(card.title).not.toBe(s.state);
      expect(card.title.startsWith(`${g.title} · `)).toBe(true);
      for (const opt of card.options) { expect(s.options).toContain(opt.value); expect(codes.has(opt.label)).toBe(false); }
      const open = ask(s), done = ask(s, {}, s.recommend);
      const lists = buildRecordLists([g, open], []);
      const row = todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, "2026-12-04", false).groups.flatMap((gr) => gr.rows)[0];
      expect(codes.has(row.title)).toBe(false);
      expect(row.note === null || !codes.has(row.note)).toBe(true);
      expect(codes.has(answerOf(done)?.text ?? "")).toBe(false);
      expect(buildRecordLists([g, done], []).finished.every((each) => !codes.has(each.title))).toBe(true);
      for (const item of [open, done]) {
        for (const told of [story(item, [g, item]), story(g, [g, item])]) {
          expect(told.history.length).toBeGreaterThan(0);
          for (const line of told.history) for (const part of line.text.split(" · ")) expect(codes.has(part)).toBe(false);
          expect(told.why === null || !codes.has(told.why)).toBe(true);
        }
      }
    }
    const c = cardOf(ask(SENT[0], { line: "실행 횟수를 다 써서 멈췄어요. 계속할까요?" }), ctx([g]));
    expect(c.title).toBe("실행 횟수를 다 써서 멈췄어요. 계속할까요?");
    expect(c.options.map((o) => o.value)).toEqual(["continue", "stop"]);
    for (const line of ["", "계속할까요?"]) {
      const folded = cardOf(ask(SENT[0], { line }, "continue"), ctx([g]));
      expect(folded.folded).toBe(true);
      expect(folded.title).toBe(line || cardOf(ask(SENT[0]), ctx([g])).title);
      expect(codes.has(folded.status)).toBe(false);
    }
  });

  test("decision choices: keep, change, unknown codes, and custom text", () => {
    const g = makeGoal({ id: "g1", title: "가계부 자동 정리", state: "done", goal: { tasks_verified: 3, tasks_planned: 3 } });
    const decided = (o: { options?: string[]; answer?: string } = {}) => makeTodo({ id: "t-dec", title: "카드사 두 곳만 연결함", state: o.answer ? "done" : "waiting", on_person: !o.answer, goal_id: g.id, todo: { answer: o.answer ?? null, answered_by: o.answer ? "person" : null, judgement: true, options: o.options ?? ["keep", "change"], reason: "카드사 두 곳만 연결했어요.", recommend: "keep", decision: 7 } });
    const labels = (item: TodoItem) => cardOf(item, ctx([g, item], "2026-12-05")).options.map((o) => o.label);
    const open = decided();
    expect(cardOf(open, ctx([g, open], "2026-12-05")).options.map((o) => [o.value, o.label])).toEqual([["keep", "그대로 두기"], ["change", "바꾸기"]]);
    expect(itemChoices(open)).toEqual(["keep", "change"]);
    for (const [answer, word] of [["keep", "그대로 두기"], ["change", "바꾸기"]]) {
      const d = decided({ answer });
      expect(cardOf(d, ctx([g, d], "2026-12-05")).status).toBe(word);
      expect(answerOf(d)?.text).toBe(word);
      expect(story(d, [g, d]).history.map((l) => l.text)).toContain(`카드사 두 곳만 연결함 · ${word}`);
    }
    expect(labels(makeTodo({ title: "stuck", goal_id: g.id, todo: { options: ["change", "pause"] } }))).toEqual(["방향 바꾸기"]);
    const unk = decided({ options: ["keep", "change", "undo"], answer: "undo" });
    expect(labels(decided({ options: ["keep", "change", "undo"] }))).toEqual(["그대로 두기", "바꾸기"]);
    expect(itemChoices(decided({ options: ["keep", "change", "undo"] }))).toEqual(["keep", "change"]);
    expect(cardOf(unk, ctx([g, unk], "2026-12-05")).status).toBe("답함");
    expect(answerOf(unk)?.text).toBe("답함");
    expect(story(unk, [g, unk]).history.map((l) => l.text)).toContain("카드사 두 곳만 연결함 · 답함");
    expect(cardOf(decided({ answer: "세 곳 다 연결해 줘" }), ctx([g])).status).toBe("세 곳 다 연결해 줘");
    expect(labels(makeTodo({ title: "어느 카드로 할까요?", goal_id: g.id, todo: { options: ["신한", "keep"] } }))).toEqual(["신한", "keep"]);
  });

  test("dropped tasks, stored titles, stuck goals, chat answer fold, running & unseen agents, resultFile", () => {
    const NOW = 1_796_353_000;
    const g1 = makeGoal({ id: "g1", title: "싱글 발매 준비", since: NOW - 3600, goal: { direction: "금요일에 싱글을 낸다", tasks_verified: 1, tasks_planned: 2 } });
    const t = (id: string, n: number, title: string, state: TaskItem["state"], runs: Run[]) => makeTask({ id, title, state, since: NOW - 600, task: { n, runs } });
    const items: Item[] = [g1, t("t4", 4, "유통사에 올리기", "not_started", []), t("t1", 1, "발매 일정 확정", "done", [makeRun({ state: "proven", at: NOW - 600 })]), t("t2", 2, "표지 고르기", "dropped", [makeRun({ state: "cancelled", at: NOW - 600 })]), t("t3", 3, "소개 글", "dropped", [])];
    const m = buildModel({ items, agents: [{ id: "ag", name: "리나" } as never], cardsAt: NOW, failed: [] }, NOW);
    expect(goalCards(m, g1).rows.map((c) => [c.id, c.state])).toEqual([["t4", "planned"], ["t1", "done"], ["t2", "stopped"]]);
    expect(m.unlisted.has("t2")).toBe(true);
    expect(goalState(m, g1).state).toBe("in_progress");

    const bag = new Map([[TOKEN_KEY, "token-a"]]);
    const kept = storedCopy(new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), { storage: () => ({ getItem: (k) => bag.get(k) ?? null, setItem: (k, v) => void bag.set(k, v), removeItem: (k) => void bag.delete(k) }), origin: "https://hub.test", app: "test-1" });
    const { waits: _, ...old } = g1.goal;
    kept?.save({ cursor: "1", owner: null, routes: { items: { data: { items: [{ ...g1, state: "waiting", goal: old }] }, receivedAt: NOW } } });
    expect(new Store(new SyntheticSource({ now: NOW }), { stored: kept }).item("g1")).toMatchObject({ id: "g1", state: "waiting" });

    const ag: AgentCard = { id: "ag", name: "리나", color: null, model: null, reasoning_effort: null, specialty: "" };
    const title = "메타데이터·ISRC/UPC·음원", line = "ISRC 코드를 적는 중";
    const task1 = makeTask({ id: "t1", title, since: NOW - 600, line, doer: "ag" });
    const m2 = buildModel({ items: [g1, task1], agents: [ag], cardsAt: NOW, failed: [] }, NOW);
    expect([m2.cards.get("t1")?.name, m2.cards.get("t1")?.sub, m2.cards.get("t1")?.title, m2.cards.get("t1")?.ownName].filter(Boolean)).toContain(title);
    expect(m2.cards.get("t1")?.now).toBe(line);
    expect(cardOf(task1, ctx([g1, task1])).title).toBe(title);
    expect(cardOf(task1, ctx([g1, task1])).status).toBe(line);
    expect(storedTitle(title)).toBe(title);
    expect(cardTitle(title, title)).toBe(title);
    expect(itemContext(m2.items, task1)).toContain(title);
    expect(storedTitle("  ")).toBeNull();
    expect(storedTitle(null)).toBeNull();
    expect(storedTitle(" API  문서 정리 ")).toBe("API 문서 정리");
    for (const stored of ["ISRC/UPC 발급 방법 조사", "API 문서 정리", "Release notes draft"]) {
      const named = makeGoal({ id: "g1", title: stored }), ownT = makeTask({ id: "t1", title: stored }), d1 = makeTodo({ id: "d1", title: "stuck", goal_id: "g1", todo: { options: ["change", "stop"], reason: "no_progress", recommend: "change" } });
      const rows = [named, ownT, d1];
      expect(cardOf(named, ctx(rows)).title).toBe(stored);
      expect(cardOf(ownT, ctx(rows)).title).toBe(stored);
      expect(cardOf(d1, ctx(rows)).title.startsWith(stored)).toBe(true);
      const lists = buildRecordLists(rows, [ag]);
      const tRow = todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, "2026-12-03", false).groups.flatMap((gr) => gr.rows).find((r) => r.id === "d1");
      expect(tRow?.goal?.title).toBe(stored);
      expect(tRow?.title.startsWith(stored)).toBe(true);
      const m3 = buildModel({ items: rows, agents: [ag], cardsAt: NOW, failed: [] }, NOW);
      const cRow = m3.cards.get("t1");
      expect([cRow?.name, cRow?.sub, cRow?.ownName]).toContain(stored);
      expect(cRow?.name).not.toBe(W.untitled);
      expect(itemContext(m3.items, d1).startsWith(stored)).toBe(true);
    }

    expect(cardOf(makeGoal({ state: "stuck", line: "은행 파일이 안 열려 다른 내보내기를 찾는 중" }), ctx([])).status).toBe("문제 생김 · 은행 파일이 안 열려 다른 내보내기를 찾는 중");
    expect(cardOf(makeGoal({ state: "stuck" }), ctx([])).status).toBe("문제 생김");
    expect(cardOf(makeGoal({ state: "stuck", detail: ["decide what is next"] }), ctx([])).status).toBe("문제 생김");
    expect(readingOf(makeGoal({ state: "waiting", goal: { waits: [{ kind: "todo", todo: "두 시간 확인" }] } }))).toEqual({ state: "waiting", reason: "decision" });
    expect(readingOf(makeGoal({ state: "waiting", detail: ["person: 두 시간 확인"], goal: { waits: [{ kind: "running", task: "t2" }] } })).reason).toBeNull();
    const both = [{ kind: "queued" as const, task: "t1" }, { kind: "todo" as const, todo: "두 시간 확인" }];
    expect(readingOf(makeGoal({ state: "waiting", goal: { waits: both } }))).toEqual({ state: "waiting", reason: "decision" });
    expect(readingOf(makeGoal({ state: "waiting", goal: { waits: [...both].reverse() } }))).toEqual({ state: "waiting", reason: "decision" });
    expect(readingOf(makeGoal({ state: "waiting", goal: { waits: [both[0]] } }))).toEqual({ state: "waiting", reason: "queued" });
    expect(readingOf(makeGoal({ state: "waiting", goal: { waits: [{ kind: "queued", until: 1_800_000_000 }] } }))).toEqual({ state: "waiting", reason: "account_limit" });

    const ans = makeTodo({ id: "t1", title: "점심은 어디로 할까요?", state: "done", line: "정원 쪽으로 정하셨어요.", todo: { answer: "정원으로 해 주세요.", note: "정원 쪽으로 정하셨어요.", answered_by: "agent", answer_source: "this_turn" } });
    const earlier = makeTodo({ id: "t2", title: ans.title, state: "done", line: "지난번에 정원으로 하자고 하셨어요.", todo: { answer: null, note: "지난번에 정원으로 하자고 하셨어요.", answered_by: "agent", answer_source: "earlier" } });
    expect(cardOf(earlier, ctx([ans, earlier]))).toMatchObject({ folded: true, struck: false, mark: { kind: "agent" }, agent: "ag", title: "점심은 어디로 할까요?", status: "지난번에 정원으로 하자고 하셨어요." });
    expect(cardOf(ans, ctx([ans, earlier]))).toMatchObject({ folded: true, struck: false, mark: { kind: "done" }, title: "점심은 어디로 할까요?", status: "정원으로 해 주세요." });

    const keeps = (id: string, ...states: GoalItem["state"][]): AgentGoals[number] => ({ agent: { id, name: id }, goals: states.map((state, i) => ({ id: `${id}-${i}`, title: `${id}-${i}`, agent: id, item: makeGoal({ id: `${id}-${i}`, state }) })) });
    expect([...runningAgents([keeps("a", "waiting", "running"), keeps("b", "waiting"), keeps("c", "running")])].sort()).toEqual(["a", "c"]);
    expect(runningAgents([keeps("a", "waiting", "not_started", "stopped", "stuck")]).size).toBe(0);
    expect(runningAgents([]).size).toBe(0);

    expect([...unseenAgents([{ id: "a", lastMessageAt: 101 }, { id: "b", lastMessageAt: 100 }, { id: "c", lastMessageAt: 50 }], new Map([["a", 100], ["b", 100], ["c", 100]]))]).toEqual(["a"]);
    expect([...unseenAgents([{ id: "a", lastMessageAt: 0 }, { id: "b", lastMessageAt: null }], new Map())]).toEqual(["a"]);

    const rf = (runs: Run[]) => makeTask({ id: "t1", task: { runs } });
    const doneNoArt = rf([makeRun({ run: "r1", attempt: 1, state: "rejected", artifacts: ["RESULT.md"], at: NOW + 1 }), makeRun({ run: "r2", attempt: 2, state: "proven", artifacts: [], at: NOW + 2 })]);
    expect(resultFile(doneNoArt, [doneNoArt])).toBeNull();
    expect(resultFile(g1, [g1, doneNoArt])).toBeNull();
    const doneArt = rf([makeRun({ run: "r1", attempt: 1, state: "rejected", artifacts: ["RESULT.md"], at: NOW + 1 }), makeRun({ run: "r2", attempt: 2, state: "proven", artifacts: ["notes.md"], at: NOW + 2 })]);
    expect(resultFile(doneArt, [doneArt])).toEqual({ run: "r2", name: "notes.md" });
    const context = { rows: [doneArt], names: new Map<string, string>(), today: "", ticked: false };
    expect(cardOf({ ...doneArt, state: "done" }, context).file).toEqual({ run: "r2", name: "notes.md" });
    expect(cardOf({ ...doneArt, state: "running" }, context).file).toBeNull();
    expect(cardOf(makeTodo({ task_id: doneArt.id, state: "done" }), context).file).toEqual({ run: "r2", name: "notes.md" });
  });

  test("a run's pull request is another site by its host or the core's own by its branch, and nothing else", () => {
    const branch = { repository: null, name: "lina/k-1", head: null, open_command: null };
    const pull = "/forge/pulls/0b9c1f4e-8f3a-4c2e-9d1b-7a6e5f4d3c2b";
    expect(runLink({ pull_request: pull, branch })).toEqual({ kind: "pull", branch: "lina/k-1" });
    expect(runLink({ pull_request: pull, branch: null })).toEqual({ kind: "pull", branch: null });
    expect(runLink({ pull_request: "https://example.test/pull/7", branch })).toEqual({ kind: "site", href: "https://example.test/pull/7", site: "example.test" });
    expect(runLink({ pull_request: "http://example.test/p", branch: null })?.kind).toBe("site");
    for (const address of [null, "", "javascript:alert(1)", Object.assign(new URL("https://example.test/p"), { username: "u" }).href, "/forge/pulls/0B9C1F4E-8F3A-4C2E-9D1B-7A6E5F4D3C2B", "/forge/pulls/x", "/goals/items"]) {
      expect(runLink({ pull_request: address, branch })).toBeNull();
    }
  });

  test("a stored title names the card, a stopped child stops the goal, and a retry keeps the goal's start", () => {
    const NOW = 1_796_353_000, goalSince = NOW - 21 * 60;
    const goal = makeGoal({ id: "g", title: "가상 FakeHub 옮기기", state: "running", since: goalSince });
    const own = makeTask({ id: "own", title: "위키: 배포 문서 정리", goal_id: "g", state: "running", since: NOW - 3 * 60 });
    const stopped = makeTask({ id: "stopped", title: "멈춘 일", goal_id: "g", state: "stopped", since: NOW - 100 });
    const refOnly = makeTask({ id: "ref", title: "(lina#9) a1b2c3d4e5", goal_id: null, state: "stopped", since: NOW - 50 });
    const stored = [
      "가상 허브 앱 반영 (QA 18회차 앞)",
      "가상 회차 정리 (lina#12·#13)",
      "가상 앱 반영: 묶음을 a1b2c3d4e5로 (가상 22회차 앞)",
      "가짜 Docker 이미지 정리",
      "가짜 src/model.ts 고치기",
      "fake cleanup pass",
      "LINA-41 release notes / CHANGES.md",
    ];
    const done = stored.map((title, i) => makeTask({ id: `d${i}`, title, goal_id: null, state: "done", since: NOW - (i + 1) * 60 }));
    const waiting = makeGoal({ id: "calm", title: "조용한 목표", state: "waiting", since: NOW - 3 * 86_400 });
    const folded = buildModel({ items: [goal, own, stopped, refOnly, waiting, ...done], agents: [], failed: [] }, NOW);
    expect(folded.cards.get("own")).toMatchObject({ name: goal.title, title: goal.title, ownName: own.title, work: "docs" });
    expect(folded.cards.get("stopped")).toMatchObject({ name: goal.title, title: goal.title, ownName: stopped.title });
    expect(folded.cards.get("ref")).toMatchObject({ name: refOnly.title, title: refOnly.title });
    stored.forEach((title, i) => expect(folded.cards.get(`d${i}`)).toMatchObject({ name: title, title }));
    for (const card of folded.cards.values()) expect(card.name).not.toBe(W.untitled);
    const stoppedGoal = goalState(folded, goal);
    expect(stoppedGoal).toEqual({ state: "stopped", reason: null, stateSince: NOW - 100 });
    expect(stateLabel(stoppedGoal.state, stoppedGoal.reason)).toBe("중단됨");
    expect(goalState(folded, waiting)).toEqual({ state: "waiting", reason: null, stateSince: waiting.since });
    const retried = buildModel({ items: [goal, own], agents: [], failed: [] }, NOW);
    expect(goalState(retried, goal)).toEqual({ state: "in_progress", reason: null, stateSince: goalSince });
  });
});

describe("what a run and a goal's count say", () => {
  test("a checked run reads 검증 중 and a delivered run that nothing checked reads 검증 안 됨, in the reading and the history", () => {
    const task = (state: Run["state"], fields: Partial<Omit<TaskItem, "task">> = {}) => makeTask({ ...fields, task: { runs: [makeRun({ state: "rejected" }), makeRun({ attempt: 2, state })] } });
    expect(readingOf(task("checking"))).toEqual({ state: "in_progress", reason: "verifying" });
    expect(readingOf(task("unverified"))).toEqual({ state: "in_progress", reason: "unchecked" });
    // With no active run the record reads the task waiting; an open to-do on it, a stop and a retry keep their own reading.
    expect(readingOf(task("unverified", { state: "waiting" }))).toEqual({ state: "waiting", reason: "unchecked" });
    expect(readingOf(task("unverified", { state: "waiting", detail: ["보낼까요?"] })).reason).not.toBe("unchecked");
    expect(readingOf(task("unverified", { state: "stopped" }))).toEqual({ state: "stopped", reason: null });
    expect(readingOf(task("queued"))).toEqual({ state: "planned", reason: "queued" });
    expect(stateLabel("in_progress", "verifying")).toBe("검증 중");
    expect(stateLabel("in_progress", "unchecked")).toBe("검증 안 됨");
    const runs = (state: Run["state"]) => story(task(state), []).history.filter((l) => l.kind === "run").map((l) => l.text);
    expect(runs("checking").at(-1)).toBe("검증 중");
    expect(runs("unverified").at(-1)).toBe("검증 안 됨");
  });

  test("what holds a run reads in the task's state and in its history in place of 진행 중", () => {
    const task = (state: Run["state"], mid_state: Run["mid_state"], fields: Partial<Omit<TaskItem, "task">> = {}) => makeTask({ ...fields, task: { runs: [makeRun({ state, mid_state })] } });
    for (const [item, state, word] of [
      [task("running", "awaiting_input", { state: "waiting", detail: ["보낼까요?"] }), "waiting", "결정 필요"],
      [task("running", "progress_stalled"), "in_progress", "응답 없음"],
      [task("queued", "account_limit"), "waiting", "한도 도달"],
    ] as const) {
      const reading = readingOf(item);
      expect([reading.state, stateLabel(reading.state, reading.reason)]).toEqual([state, word]);
      expect(story(item, []).history.filter((l) => l.kind === "run").map((l) => l.text)).toEqual([word]);
    }
    expect(readingOf(task("running", null))).toEqual({ state: "in_progress", reason: null });
  });

  test("a goal with no count shows no part, and a counted 0 shows an empty ring", () => {
    const ring = (tasks_verified: number | null, tasks_planned: number | null) => cardOf(makeGoal({ goal: { tasks_verified, tasks_planned } }), ctx([])).mark;
    expect(ring(null, null)).toEqual({ kind: "ring", part: null });
    expect(ring(0, 3)).toEqual({ kind: "ring", part: 0 });
    expect(ring(3, 3)).toEqual({ kind: "ring", part: 1 });
    // Read aloud: no count is 진행률 미상, a counted 0 is 0%, and a share never rounds to 0% or 100% unless it is one.
    expect(W.progressUnknown).toBe("진행률 미상");
    expect([0, 1 / 3, 1 / 300, 299 / 300, 1].map(W.progressPercent)).toEqual(["0%", "33%", "1%", "99%", "100%"]);
  });
});
