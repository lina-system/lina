export const isOpen = (hours, day, time) => hours[day].some(([from, to]) => from <= time && time < to);
