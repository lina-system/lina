import { W } from "./words";

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;

/** How long something has been running, from its start: n분 전 시작 (under a minute, 1분 전 시작), then hours and days. */
export function duration(seconds: number): string {
  return `${seconds < MIN ? `1분 전` : ago(seconds)} 시작`;
}

/** How long ago: 방금 under a minute, then minutes, hours and days. */
export function ago(seconds: number): string {
  if (seconds < MIN) return W.justNow;
  if (seconds < HOUR) return `${Math.floor(seconds / MIN)}분 전`;
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)}시간 전`;
  return `${Math.floor(seconds / DAY)}일 전`;
}

/** A length of time: whole days, else hours, else minutes. */
export function span(seconds: number): string {
  if (seconds >= DAY && seconds % DAY === 0) return `${seconds / DAY}일`;
  if (seconds >= HOUR) return `${Math.round(seconds / HOUR)}시간`;
  return `${Math.max(1, Math.round(seconds / MIN))}분`;
}

/** A reset time: hours (rounded up) under a day, whole days at or over a day. */
export function until(seconds: number): string {
  if (seconds < DAY) return `${Math.max(1, Math.ceil(seconds / HOUR))}시간 후`;
  return `${Math.max(1, Math.round(seconds / DAY))}일 후`;
}

/** A time of day, 24-hour: 14:05. */
export function clock(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

/** A date and its time of day: 11월 2일 09:10. */
export function dateClock(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return `${date.getMonth() + 1}월 ${date.getDate()}일 ${clock(epochSeconds)}`;
}

/** A time of day with its day when that is not `now`'s: 14:05 today, 어제 23:41, then 11월 2일 09:10. */
export function clockAt(epochSeconds: number, now: number): string {
  const key = (seconds: number) => new Date(seconds * 1000).toDateString();
  if (key(epochSeconds) === key(now)) return clock(epochSeconds);
  if (key(epochSeconds) === key(now - 86_400)) return `${W.yesterday} ${clock(epochSeconds)}`;
  return dateClock(epochSeconds);
}

export function dayLabel(day: string): string {
  const [, month, date] = day.split("-").map(Number);
  return `${month}월 ${date}일`;
}
