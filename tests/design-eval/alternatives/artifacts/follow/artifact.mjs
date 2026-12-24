// Position: the drawer is wherever the hand has pulled it.
import controls from './controls.json' with { type: 'json' };

export { controls };
const LABEL_PX = 40;

export function create({ labels }, { reach } = { reach: controls.reach.value }) {
  const depth = labels.length * LABEL_PX;
  const state = { open: 0, held: false, labels };

  return {
    send({ type, dy }) {
      if (type === 'down') state.held = true;
      if (type === 'up') state.held = false;
      if (type === 'move' && state.held) state.open = Math.min(depth, Math.max(0, state.open + dy * reach));
    },
    observe: () => state,
  };
}
