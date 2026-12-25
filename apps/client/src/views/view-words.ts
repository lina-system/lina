import { say } from "../language";

export const PLAYER_WORD = say("PLAYER_WORD", { play: "재생", back: "15초 뒤로", rate: (n: number) => `재생 속도 ${n}배` });
export const HEAD_WORD = say("HEAD_WORD", { kind: "보기", records: (n: number) => `항목 ${n}개`, files: (n: number) => `파일 ${n}개` });
export const LIST_WORD = say("LIST_WORD", {
  /** What a list lacks, by its name, with the particle the name's last letter takes. */
  lacking: (name = "항목") => {
    const last = name.charCodeAt(name.length - 1) - 0xac00;
    return `${name}${last >= 0 && last < 11172 && last % 28 ? "이" : "가"} 없어요`;
  },
  matching: (value: string) => `${value} 항목`,
});
