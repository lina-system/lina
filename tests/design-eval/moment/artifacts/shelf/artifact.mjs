// An invented plant shelf: drag a pot along it, scroll it, let go to set the pot down.
const POT_HEIGHT = 60;

export function create({ pots = { fern: 20, reed: 300, moss: 480 }, labels = {}, scroll = 0 } = {}) {
  // Pots are placed on the shelf; the pointer is placed on the screen, which shows the shelf from `scroll` down.
  const state = { scroll, pointer: null, over: null, held: null, pots: { ...pots }, labels };
  let grab = 0;

  const potAt = (y) => Object.keys(state.pots).find((pot) => {
    const from = state.pots[pot] - state.scroll;
    return y >= from && y < from + POT_HEIGHT;
  }) ?? null;

  const on = {
    point({ y }) {
      state.pointer = y;
      if (state.held) state.pots[state.held] = y + state.scroll - grab;
    },
    down({ y }) {
      state.pointer = y;
      state.held = potAt(y);
      if (state.held) grab = y + state.scroll - state.pots[state.held];
    },
    up({ y }) {
      state.pointer = y;
      if (state.held) state.pots[state.held] = y - grab;
      state.held = null;
    },
    scroll({ by }) {
      state.scroll += by;
    },
    leave() {
      state.pointer = null;
    },
  };

  return {
    send({ type, t, ...input }) {
      on[type](input);
      state.over = state.pointer === null ? null : potAt(state.pointer);
    },
    observe: () => state,
  };
}
