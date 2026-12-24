import { W } from "./words";

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;

export function duration(seconds: number): string {
  return `${seconds < MIN ? `1분 전` : ago(seconds)} 시작`;
}

export function ago(seconds: number): string {
  if (seconds < MIN) return W.justNow;
  if (seconds < HOUR) return `${Math.floor(seconds / MIN)}분 전`;
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)}시간 전`;
  return `${Math.floor(seconds / DAY)}일 전`;
}

export function span(seconds: number): string {
  if (seconds >= DAY && seconds % DAY === 0) return `${seconds / DAY}일`;
  if (seconds >= HOUR) return `${Math.round(seconds / HOUR)}시간`;
  return `${Math.max(1, Math.round(seconds / MIN))}분`;
}

export function until(seconds: number): string {
  if (seconds < DAY) return `${Math.max(1, Math.ceil(seconds / HOUR))}시간 후`;
  return `${Math.max(1, Math.round(seconds / DAY))}일 후`;
}

export function clock(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

export function dateLabel(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return `${date.getMonth() + 1}월 ${date.getDate()}일`;
}

export const dateClock = (epochSeconds: number): string => `${dateLabel(epochSeconds)} ${clock(epochSeconds)}`;

export function clockAt(epochSeconds: number, now: number): string {
  const key = (seconds: number) => new Date(seconds * 1000).toDateString();
  if (key(epochSeconds) === key(now)) return clock(epochSeconds);
  if (key(epochSeconds) === key(now - 86_400)) return `${W.yesterday} ${clock(epochSeconds)}`;
  return dateClock(epochSeconds);
}

/** A due day as the days left within a week, the days past, and else its date. */
export function dueLabel(day: string, today: string): string {
  const left = Math.round((Date.parse(day) - Date.parse(today)) / (DAY * 1000));
  if (left < 0) return W.duePast(-left);
  return left === 0 ? W.dueToday : left === 1 ? W.dueTomorrow : left < 7 ? W.dueIn(left) : dayLabel(day);
}

export function dayLabel(day: string): string {
  const [, month, date] = day.split("-").map(Number);
  return `${month}월 ${date}일`;
}
