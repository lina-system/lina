// Speed: the distance from where the hand took hold sets how fast the drawer runs.
import controls from './controls.json' with { type: 'json' };

export { controls };
const LABEL_PX = 40;

export function create({ labels }, { speed } = { speed: controls.speed.value }) {
  const depth = labels.length * LABEL_PX;
  const state = { open: 0, held: false, labels };
  let offset = 0;
  let now = 0;

  return {
    send({ type, t, dy }) {
      if (state.held) state.open = Math.min(depth, Math.max(0, state.open + (offset * speed * (t - now)) / 1000));
      now = t;
      if (type === 'down') {
        state.held = true;
        offset = 0;
      }
      if (type === 'up') state.held = false;
      if (type === 'move' && state.held) offset += dy;
    },
    observe: () => state,
  };
}
