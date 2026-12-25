// The card as it hangs in the stairwell: a touch flips its row the moment it lands.
const PLANTS = ['ivy', 'fern', 'cactus', 'basil', 'aloe', 'mint', 'palm'];
const FLASH_MS = 800;

export function create({ due }) {
  const state = { ticked: Object.fromEntries(PLANTS.map((plant) => [plant, false])), finished: false, flashing: false, waiting: false };
  let finishedAt;

  const on = {
    frame() {},
    down({ row }) {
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
