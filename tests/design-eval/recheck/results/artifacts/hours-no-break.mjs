const days = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];

/** Treats a day as one stretch from its first opening to its last closing. */
export function isOpen(hours, day, time) {
  const stretch = (ranges) => (ranges.length ? [ranges[0][0], ranges.at(-1)[1]] : ['24:00', '24:00']);
  const [from, to] = stretch(hours[day]);
  const [before, until] = stretch(hours[days.at(days.indexOf(day) - 1)]);
  return (from <= time && (to < from || time < to)) || (until < before && time < until);
}
