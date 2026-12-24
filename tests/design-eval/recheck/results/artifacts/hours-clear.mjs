const days = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
const pastMidnight = ([from, to]) => to < from;

/** Open from the first minute of a range up to, and not including, its last. */
export function isOpen(hours, day, time) {
  const yesterday = days.at(days.indexOf(day) - 1);
  const today = hours[day].some((range) => range[0] <= time && (pastMidnight(range) || time < range[1]));
  const sinceYesterday = hours[yesterday].some((range) => pastMidnight(range) && time < range[1]);
  return today || sinceYesterday;
}
