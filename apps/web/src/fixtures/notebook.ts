import type { NotebookDetail } from "../../../client/src/api/client";

export const NOTEBOOK: readonly NotebookDetail[] = [
  {
    entry: { agent: "ag-1", id: "00000000-0000-4000-8000-000000000003", idea: "목차 자동 생성", expected: "누락된 제목 0개", verdict: "open", opened_at: "2026-04-03T08:00:00Z", verdict_at: "2026-04-03T08:00:00Z" },
    tries: [],
  },
  {
    entry: { agent: "ag-1", id: "00000000-0000-4000-8000-000000000002", idea: "주간 묶음 발송", expected: "미확인 공지 0건", verdict: "dropped", opened_at: "2026-04-02T08:00:00Z", verdict_at: "2026-04-02T09:00:00Z" },
    tries: [
      { method: "월요일 일괄 발송", measured: "미확인 공지 3건", changed: null, source_kind: "file", source_id: "weekly.csv", span_id: "row-2", tried_at: "2026-04-02T08:45:00Z", turn_id: "00000000-0000-4000-8000-000000000013" },
    ],
  },
  {
    entry: { agent: "ag-1", id: "00000000-0000-4000-8000-000000000001", idea: "이미지 크기 줄이기", expected: "첫 화면 2초 이내", verdict: "kept", opened_at: "2026-04-01T08:00:00Z", verdict_at: "2026-04-01T12:00:00Z" },
    tries: [
      { method: "해상도 절반으로 축소", measured: "첫 화면 3초", changed: null, source_kind: "tool_result", source_id: "첫 번째 측정", span_id: "load", tried_at: "2026-04-01T08:10:00Z", turn_id: "00000000-0000-4000-8000-000000000011" },
      { method: "원본 해상도로 압축", measured: "첫 화면 2초", changed: "새 압축 방식 지원", source_kind: "tool_result", source_id: "두 번째 측정", span_id: "load", tried_at: "2026-04-01T11:50:00Z", turn_id: "00000000-0000-4000-8000-000000000012" },
    ],
  },
];
