import { AUTOMATION } from "../words";

const DAY_NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
const dayOf = (text: string) => (/^[0-7]$/.test(text) ? Number(text) : DAY_NAMES.indexOf(text));

/** The days a cron weekday field names, Monday first, or null for a form with no plain words. */
function weekdays(field: string): number[] | null {
  const days = new Set<number>();
  for (const part of field.toUpperCase().split(",")) {
    const range = /^(\w+)(?:-(\w+))?$/.exec(part);
    if (!range) return null;
    const from = dayOf(range[1]), to = range[2] ? dayOf(range[2]) : from;
    if (from < 0 || to < from) return null;
    for (let day = from; day <= to; day += 1) days.add(day % 7);
  }
  return [...days].sort((a, b) => ((a + 6) % 7) - ((b + 6) % 7));
}

function daysWord(days: readonly number[]): string {
  const key = days.join("");
  if (key === "1234560") return AUTOMATION.daily;
  if (key === "12345") return AUTOMATION.weekdays;
  if (key === "60") return AUTOMATION.weekend;
  return AUTOMATION.weekly(days.map((day) => AUTOMATION.dayNames[day]).join("·"));
}

/** A routine's `when` (five cron fields and a time zone) in plain words, or null when it has none. */
export function plainSchedule(when: string): string | null {
  const [minute, hour, date, month, weekday, zone, ...rest] = when.trim().split(/\s+/);
  if (!zone || rest.length || month !== "*") return null;
  if (date === "*" && weekday === "*") {
    const minutes = /^\*\/(\d+)$/.exec(minute), hours = /^\*\/(\d+)$/.exec(hour);
    if (minutes && hour === "*" && 60 % Number(minutes[1]) === 0) return AUTOMATION.everyMinutes(Number(minutes[1]));
    if (minute === "0" && hour === "*") return AUTOMATION.everyHours(1);
    if (minute === "0" && hours && 24 % Number(hours[1]) === 0) return AUTOMATION.everyHours(Number(hours[1]));
  }
  if (!/^\d{1,2}$/.test(minute) || !/^\d{1,2}$/.test(hour)) return null;
  const at = `${hour.padStart(2, "0")}:${minute.padStart(2, "0")} ${zone}`;
  if (weekday === "*") return date === "*" ? `${AUTOMATION.daily} ${at}` : /^\d{1,2}$/.test(date) ? `${AUTOMATION.monthly(Number(date))} ${at}` : null;
  const days = date === "*" ? weekdays(weekday) : null;
  return days && `${daysWord(days)} ${at}`;
}
