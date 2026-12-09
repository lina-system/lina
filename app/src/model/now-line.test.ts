import { expect, test } from "vitest";
import { restatesReason } from "./index";
import { nowMayShow } from "./fold";

test("the core's now line stands only as one sentence of 40 letters or fewer with no id, ref, path or English word", () => {
  for (const line of ["변경마다 한 줄 요약을 붙이는 중", "가짜 목록 셋을 차례로 맞추는 중", "가".repeat(40)]) expect(nowMayShow(line), line).toBe(true);
  for (const line of ["가".repeat(41), "목록을 맞췄다. 이제 표를 그리는 중", "목록을 맞추는 중\n표를 그리는 중", "t_ab12cd34 결과를 기다리는 중", "w-4603 결과를 기다리는 중", "lina#12를 고치는 중", "#12 뒤 정리를 하는 중", "문서/목록을 고치는 중", "src/a.ts를 고치는 중", "npm 시험을 돌리는 중", "Running npm test", ""])
    expect(nowMayShow(line), line).toBe(false);
});

test("a now or history line with a change number, an address or the hub machine's old name is refused, as the core's check_now (G138)", () => {
  for (const line of ["34·36·37·39번 변경을 메인에 합침", "주문 기능을 마지막 44번 변경까지 메인에 합침", "허브맥 접속이 끊겨 일을 쉬고 재로그인을 기다림", "허브 맥 재부팅 시험 승인을 기다리는 중", "변경 12를 되돌림", "커밋 3을 다시 읽음", "가짜 기기 10.0.0.1에 다시 접속함"])
    expect(nowMayShow(line), line).toBe(false);
  for (const line of ["리나맥 관리자 실행과 권한 허용을 기다리는 중", "리나허브 오씨엑스 홈을 한 번 재시작하고 준비 상태 확인함", "옛 허브 맥 폐기 확정을 반영함", "11-10·11-11·11-17 계획 수치를 정정했다", "5개 항목을 확인함"])
    expect(nowMayShow(line), line).toBe(true);
});

test("a wait line made from the reason the state already reads is a restatement", () => {
  expect(restatesReason("review", "검증 중")).toBe(true);
  expect(restatesReason("blocked_by_item", "다른 일을 기다리는 중")).toBe(true);
  expect(restatesReason("decision", "결정 필요")).toBe(true);
  expect(restatesReason("review", "실패 화면 세 곳 문구 비교 중")).toBe(false);
  expect(restatesReason("hold", "정한 시각을 기다리는 중")).toBe(false);
  expect(restatesReason("gate", "검사를 기다리는 중")).toBe(false);
  expect(restatesReason(null, "검증 중")).toBe(false);
});
