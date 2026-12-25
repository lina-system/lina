// A row flips when a touch lifts, if it lasted as long as a finger does. A quiet line says the round is finished.
const PLANTS = ['ivy', 'fern', 'cactus', 'basil', 'aloe', 'mint', 'palm'];
const FINGER_MS = 90;

export function create({ due }) {
  const state = { ticked: Object.fromEntries(PLANTS.map((plant) => [plant, false])), finished: false, flashing: false, waiting: false };
  let downAt;

  const on = {
    frame() {},
    down(_, t) {
      downAt = t;
      state.waiting = true;
    },
    up({ row }, t) {
      state.waiting = false;
      if (t - downAt >= FINGER_MS) state.ticked[row] = !state.ticked[row];
    },
  };

  return {
    send({ type, t, ...input }) {
      on[type](input, t);
      const finished = due.every((plant) => state.ticked[plant]);
      state.finished = finished;
    },
    observe: () => state,
  };
}
