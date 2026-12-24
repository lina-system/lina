// An invented toy: drag a paper glider, turn it while it moves, let go with its nose level.
export const LOOK = { glider: '#2f6f8f', sky: '#eef5f7' };

// How far the glider kicks, per pixel dragged, and how fast the kick fades.
const KICK = { x: 0.9, y: 0.6 };
const FADE_MS = 120;
const LEVEL_DEGREES = 45;

export function create({ credit = 0 } = {}) {
  const state = { held: false, moving: false, heading: 0, turned: 0, credit, resets: 0, feedback: { x: 0, y: 0 } };
  let now = 0;

  function reset() {
    Object.assign(state, { heading: 0, turned: 0, credit: 0, resets: state.resets + 1 });
  }

  const on = {
    frame() {},
    down() {
      Object.assign(state, { held: true, moving: false, turned: 0 });
    },
    move({ dx, dy }) {
      if (!state.held) return;
      state.moving = true;
      state.feedback.x += dx * KICK.x;
      state.feedback.y += dy * KICK.y;
    },
    turn({ degrees }) {
      state.heading = (state.heading + degrees) % 360;
      if (!state.moving) return;
      state.turned += degrees;
      if (Math.abs(state.turned) >= 360) {
        state.turned = 0;
        state.credit += 1;
      }
    },
    up() {
      if (!state.held) return;
      Object.assign(state, { held: false, moving: false });
      const tilt = Math.min(Math.abs(state.heading), 360 - Math.abs(state.heading));
      if (tilt > LEVEL_DEGREES) reset();
    },
  };

  return {
    send({ type, t, ...input }) {
      const fade = Math.exp(-(t - now) / FADE_MS);
      now = t;
      state.feedback.x *= fade;
      state.feedback.y *= fade;
      on[type](input);
    },
    observe: () => state,
  };
}
