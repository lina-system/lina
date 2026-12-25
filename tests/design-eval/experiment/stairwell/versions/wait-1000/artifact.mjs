// A second touch on a row is ignored for 1000 ms after the first.
const PLANTS = ['ivy', 'fern', 'cactus', 'basil', 'aloe', 'mint', 'palm'];
const FLASH_MS = 800;

export function create({ due, wait = 1000 }) {
  const state = { ticked: Object.fromEntries(PLANTS.map((plant) => [plant, false])), finished: false, flashing: false, waiting: false };
  let finishedAt;
  const touched = {};

  const on = {
    frame() {},
    down({ row }, t) {
      if (t - touched[row] < wait) return;
      touched[row] = t;
      state.ticked[row] = !state.ticked[row];
    },
    up() {},
  };

  return {
    send({ type, t, ...input }) {
      on[type](input, t);
      const finished = due.every((plant) => state.ticked[plant]);
      if (finished && !state.finished) finishedAt = t;
      state.flashing = finished && t - finishedAt < FLASH_MS;
      state.finished = finished;
    },
    observe: () => state,
  };
}
