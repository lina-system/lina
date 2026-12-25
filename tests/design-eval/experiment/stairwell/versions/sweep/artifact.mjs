// Touching a plant ticks every plant above it too.
const PLANTS = ['ivy', 'fern', 'cactus', 'basil', 'aloe', 'mint', 'palm'];
const FLASH_MS = 800;

export function create({ due }) {
  const state = { ticked: Object.fromEntries(PLANTS.map((plant) => [plant, false])), finished: false, flashing: false, waiting: false };
  let finishedAt;

  const on = {
    frame() {},
    down({ row }) {
      for (const plant of PLANTS.slice(0, PLANTS.indexOf(row) + 1)) state.ticked[plant] = true;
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
