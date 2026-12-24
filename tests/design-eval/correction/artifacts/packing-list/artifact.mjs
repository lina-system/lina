// An invented packing list that slides from one bag to the next.
const SLIDE_MS = 600;

export function create({ reducedMotion = false } = {}) {
  const state = { bag: 0, completed: [], sliding: false, reducedMotion };
  let slideStart;

  const on = {
    frame() {},
    pack({ item }) {
      if (!state.completed.includes(item)) state.completed.push(item);
    },
    next(_, t) {
      state.bag += 1;
      if (!state.reducedMotion) slideStart = t;
    },
    motion({ reduced }) {
      state.reducedMotion = reduced;
    },
  };

  return {
    send({ type, t, ...input }) {
      on[type](input, t);
      state.sliding = slideStart !== undefined && t - slideStart < SLIDE_MS;
    },
    observe: () => state,
  };
}
