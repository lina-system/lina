import { SEP, W } from "./words";

export const usageWords = {
  page: "사용량",
  title: "토큰 사용량",
  connections: "연결",
  total: "합계",
  today: W.today,
  week: W.dueWeek,
  month: "이번 달",
  calls: (unmeasured: number, failed: number) => [
    unmeasured && `미집계 ${unmeasured.toLocaleString("ko-KR")}건`,
    failed && `실패 ${failed.toLocaleString("ko-KR")}건`,
  ].filter(Boolean).join(SEP),
};
