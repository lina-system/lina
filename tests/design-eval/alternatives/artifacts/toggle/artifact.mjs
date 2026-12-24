// The original: a press runs the drawer all the way out, the next press runs it back in.
const LABEL_PX = 40;
const RUN_MS = 600;

export function create({ labels }) {
  const depth = labels.length * LABEL_PX;
  const state = { open: 0, held: false, labels };
  let run = { from: 0, to: 0, since: 0 };

  return {
    send({ type, t }) {
      state.open = run.from + (run.to - run.from) * Math.min(1, (t - run.since) / RUN_MS);
      if (type === 'down') {
        state.held = true;
        run = { from: state.open, to: run.to === 0 ? depth : 0, since: t };
      }
      if (type === 'up') state.held = false;
    },
    observe: () => state,
  };
}
