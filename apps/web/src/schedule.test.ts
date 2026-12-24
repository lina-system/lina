// @vitest-environment node
import { expect, test } from "vitest";
import { plainSchedule } from "../../client/src/model/schedule";

test.each([
  ["0 8 * * * Asia/Seoul", "매일 08:00 Asia/Seoul"],
  ["30 9 * * MON-FRI UTC", "평일 09:30 UTC"],
  ["0 10 * * 6,0 UTC", "주말 10:00 UTC"],
  ["0 10 * * 5-7 UTC", "매주 금·토·일 10:00 UTC"],
  ["0 7 1 * * UTC", "매월 1일 07:00 UTC"],
  ["*/30 * * * * UTC", "30분마다"],
  ["0 * * * * UTC", "1시간마다"],
  ["0 */6 * * * UTC", "6시간마다"],
])("%s reads as %s", (when, words) => {
  expect(plainSchedule(when)).toBe(words);
});

test.each(["*/45 * * * * UTC", "0 9 * 1 * UTC", "0 9 1 * 1 UTC", "0 9-17 * * * UTC", "0 9 * * 1#2 UTC", "0 9 * * * "])("%s has no plain words", (when) => {
  expect(plainSchedule(when)).toBeNull();
});
