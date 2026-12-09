export type CardKind = "code" | "docs" | "research" | "device";

const DEVICE_WORDS = /백업|복구|기기|서버|디스크|저장소/;
const DOCS_WORDS = /노트|문서|가이드|공지|안내/;

export function cardKind(title: string): CardKind {
  if (DEVICE_WORDS.test(title)) return "device";
  if (DOCS_WORDS.test(title)) return "docs";
  return "code";
}
