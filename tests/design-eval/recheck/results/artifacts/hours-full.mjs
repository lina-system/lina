const days = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
export function isOpen(hours, day, time) {
  for (const [from, to] of hours[day]) {
    if (from < to ? from <= time && time < to : from <= time) return true;
  }
  const y = days[(days.indexOf(day) + 6) % 7];
  for (const [from, to] of hours[y]) {
    if (to < from && time < to) return true;
  }
  return false;
}
