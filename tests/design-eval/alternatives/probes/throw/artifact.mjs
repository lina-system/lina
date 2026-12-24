// The smallest check that a drawer can run on by itself after it is let go.
const FADE_MS = 150;

export function create() {
  const state = { open: 0 };
  let speed = 0;
  let now = 0;
  let held = false;

  return {
    send({ type, t, dy }) {
      const passed = t - now;
      now = t;
      if (type === 'down') held = true;
      if (type === 'up') held = false;
      if (type === 'move') {
        state.open += dy;
        speed = dy / passed;
      }
      if (type === 'frame' && !held) {
        state.open += speed * passed;
        speed *= Math.exp(-passed / FADE_MS);
      }
    },
    observe: () => state,
  };
}
