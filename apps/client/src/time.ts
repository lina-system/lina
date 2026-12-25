import { TIME_WORD as T, W } from "./words";

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;

export function duration(seconds: number): string {
  return T.started(seconds < MIN ? T.minutesAgo(1) : ago(seconds));
}

export function ago(seconds: number): string {
  if (seconds < MIN) return W.justNow;
  if (seconds < HOUR) return T.minutesAgo(Math.floor(seconds / MIN));
  if (seconds < DAY) return T.hoursAgo(Math.floor(seconds / HOUR));
  return T.daysAgo(Math.floor(seconds / DAY));
}

export function span(seconds: number): string {
  if (seconds >= DAY && seconds % DAY === 0) return T.days(seconds / DAY);
  if (seconds >= HOUR) return T.hours(Math.round(seconds / HOUR));
  return T.minutes(Math.max(1, Math.round(seconds / MIN)));
}

export function until(seconds: number): string {
  if (seconds < DAY) return T.inHours(Math.max(1, Math.ceil(seconds / HOUR)));
  return T.inDays(Math.max(1, Math.round(seconds / DAY)));
}

export function clock(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

export function dateLabel(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  return T.monthDay(date.getMonth() + 1, date.getDate());
}

export const dateClock = (epochSeconds: number): string => T.dayClock(dateLabel(epochSeconds), clock(epochSeconds));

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
  return T.monthDay(month, date);
}
