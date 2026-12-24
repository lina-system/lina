import { say } from "./language";
import { LOCALE, SEP, W } from "./words";

export const usageWords = say("usageWords", {
  page: "사용량",
  title: "토큰 사용량",
  connections: "연결",
  total: "합계",
  today: W.today,
  week: W.dueWeek,
  month: "이번 달",
  period: "기간",
  byUse: "항목별 사용량",
  use: { goal: "목표 작업", chat: "일반 대화", helpers: "하위 작업 · 검증", summary: "요약", memory: "기억 정리", embedding: "기억 임베딩", other: "기타" },
  share: (share: number) => (share > 0 && share < 1 ? "1% 미만" : share > 99 && share < 100 ? "99% 초과" : `${Math.round(share)}%`),
  calls: (unmeasured: number, failed: number) => [
    unmeasured && `미집계 ${unmeasured.toLocaleString(LOCALE)}건`,
    failed && `실패 ${failed.toLocaleString(LOCALE)}건`,
  ].filter(Boolean).join(SEP),
});
