// Stops: the hand moves freely and the drawer jumps to the nearest stop.
import controls from './controls.json' with { type: 'json' };

export { controls };
const LABEL_PX = 40;

export function create({ labels }, { notch, reach } = { notch: controls.notch.value, reach: controls.reach.value }) {
  const depth = labels.length * LABEL_PX;
  const state = { open: 0, held: false, labels };
  let pulled = 0;

  return {
    send({ type, dy }) {
      if (type === 'down') state.held = true;
      if (type === 'up') state.held = false;
      if (type !== 'move' || !state.held) return;
      pulled = Math.min(depth, Math.max(0, pulled + dy * reach));
      // The far end is a stop too, whatever the distance between the others.
      state.open = pulled === depth ? depth : Math.min(depth, Math.round(pulled / notch) * notch);
    },
    observe: () => state,
  };
}
